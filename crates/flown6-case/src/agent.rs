//! Agent search in the sidecar (ADR 0045): conversations with the language model and the consent to send case data
//! to a cloud endpoint. The case file stays untouched. The model's answers
//! are enriched values (canonical-data-layer §4.7) and live only here, never with the
//! records.

use crate::Result;
use crate::notes::{Notes, now_ms};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_conversations (
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  turns INTEGER NOT NULL DEFAULT 0,
  body TEXT NOT NULL              -- JSON: messages and steps, shape determined by the viewer
);
CREATE TABLE IF NOT EXISTS agent_consent (
  host TEXT PRIMARY KEY,          -- host[:port] of the endpoint
  author TEXT NOT NULL,
  granted_at INTEGER NOT NULL
);
-- One row per model call the server made (ADR 0045 addendum 2026-11-26): ties a stored answer
-- to a response that really came from the endpoint. Written by the server only.
CREATE TABLE IF NOT EXISTS agent_attestations (
  id INTEGER PRIMARY KEY,
  conversation TEXT,              -- conversation id, if the call belonged to one
  at INTEGER NOT NULL,            -- ms since 1970-01-01 UTC
  model TEXT,                     -- model as the endpoint reported it in the response
  host TEXT NOT NULL,             -- host[:port] of the endpoint
  request_sha256 TEXT NOT NULL,   -- SHA-256 of the request body as sent
  response_sha256 TEXT NOT NULL,  -- SHA-256 of the response body as received
  content_sha256 TEXT,            -- SHA-256 of the answer text (without thinking), if any
  author TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_attestations_content ON agent_attestations(content_sha256);
"#;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConversation {
    pub id: String,
    pub title: String,
    pub author: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub turns: i64,
    /// The author lets everyone who may open the case read it (server mode, ADR 0079).
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConsent {
    pub host: String,
    pub author: String,
    pub granted_at: i64,
}

/// A model call as the server recorded it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentAttestation {
    pub conversation: Option<String>,
    /// Milliseconds since 1970-01-01 UTC.
    pub at: i64,
    pub model: Option<String>,
    pub host: String,
    pub request_sha256: String,
    pub response_sha256: String,
    pub content_sha256: Option<String>,
    pub author: String,
}

/// Identifier of a conversation: 1–64 characters from `A-Za-z0-9_-`.
pub fn valid_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl Notes {
    /// Conversations, most recently changed first. `query`: all words (case-insensitive) must occur in the
    /// title or in the content.
    pub fn agent_conversations(&self, query: &str) -> Result<Vec<AgentConversation>> {
        self.agent_conversations_for(query, None)
    }

    /// Like [`Notes::agent_conversations`], with `reader`: only the conversations that person
    /// may read (their own and shared ones, ADR 0079). Filtered here and not by the caller, so a
    /// search does not read and lowercase the content of everyone else's conversations.
    pub fn agent_conversations_for(
        &self,
        query: &str,
        reader: Option<&str>,
    ) -> Result<Vec<AgentConversation>> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|w| !w.is_empty())
            .collect();
        let mut st = self.conn().prepare_cached(
            "SELECT id, title, author, created_at, updated_at, turns, \
             CASE WHEN ?1 THEN body ELSE '' END, shared FROM agent_conversations \
             WHERE ?2 IS NULL OR author = ?2 OR shared \
             ORDER BY updated_at DESC, id",
        )?;
        let rows = st.query_map(params![!words.is_empty(), reader], |r| {
            Ok((
                AgentConversation {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    author: r.get(2)?,
                    created_at: r.get(3)?,
                    updated_at: r.get(4)?,
                    turns: r.get(5)?,
                    shared: r.get(7)?,
                },
                r.get::<_, String>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (c, body) = row?;
            if !words.is_empty() {
                let hay = format!("{}\n{}", c.title, body).to_lowercase();
                if !words.iter().all(|w| hay.contains(w.as_str())) {
                    continue;
                }
            }
            out.push(c);
        }
        Ok(out)
    }

    /// One conversation including content (JSON text).
    pub fn agent_conversation(&self, id: &str) -> Result<Option<(AgentConversation, String)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, title, author, created_at, updated_at, turns, body, shared \
                 FROM agent_conversations WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        AgentConversation {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            author: r.get(2)?,
                            created_at: r.get(3)?,
                            updated_at: r.get(4)?,
                            turns: r.get(5)?,
                            shared: r.get(7)?,
                        },
                        r.get(6)?,
                    ))
                },
            )
            .optional()?)
    }

    /// Creates a conversation or replaces its content; author and creation time stay.
    pub fn save_agent_conversation(
        &self,
        id: &str,
        title: &str,
        turns: i64,
        body: &str,
        author: &str,
    ) -> Result<()> {
        self.save_agent_conversation_scoped(id, title, turns, body, author, None)
    }

    /// [`Self::save_agent_conversation`]; a new conversation's `agent.ask` entry also names the
    /// search scope (the data view's filters) its first question was asked in, so the log says
    /// which records the search could see. One transaction with the log entry.
    pub fn save_agent_conversation_scoped(
        &self,
        id: &str,
        title: &str,
        turns: i64,
        body: &str,
        author: &str,
        scope: Option<&str>,
    ) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        let now = now_ms();
        // The upsert reports one changed row for an update too; only a new conversation is
        // logged (the viewer saves the first turn several times while it runs).
        let existed = self
            .conn()
            .prepare_cached("SELECT 1 FROM agent_conversations WHERE id = ?1")?
            .exists([id])?;
        self.conn().execute(
            "INSERT INTO agent_conversations(id, title, author, created_at, updated_at, turns, body) \
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6) \
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, updated_at = excluded.updated_at, \
             turns = excluded.turns, body = excluded.body",
            params![id, title, author, now, turns, body],
        )?;
        if !existed {
            let detail = match scope.filter(|s| !s.is_empty()) {
                Some(s) => format!("{title} [search scope: {s}]"),
                None => title.to_string(),
            };
            self.log(author, "agent.ask", Some(id), Some(&detail))?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Older sidecars: the column for sharing a conversation.
    pub(crate) fn migrate_agent_shared(&self) -> Result<()> {
        let has: bool = self
            .conn()
            .prepare(
                "SELECT 1 FROM pragma_table_info('agent_conversations') WHERE name = 'shared'",
            )?
            .exists([])?;
        if !has {
            self.conn().execute_batch(
                "ALTER TABLE agent_conversations ADD COLUMN shared INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        Ok(())
    }

    /// Lets the others read a conversation, or takes that back.
    pub fn share_agent_conversation(&self, id: &str, shared: bool, author: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE agent_conversations SET shared = ?2 WHERE id = ?1",
            params![id, shared],
        )?;
        if n > 0 {
            self.log(
                author,
                if shared {
                    "agent.share"
                } else {
                    "agent.unshare"
                },
                Some(id),
                None,
            )?;
        }
        Ok(n > 0)
    }

    pub fn delete_agent_conversation(&self, id: &str, author: &str) -> Result<bool> {
        let n = self
            .conn()
            .execute("DELETE FROM agent_conversations WHERE id = ?1", [id])?;
        if n > 0 {
            self.log(author, "agent.delete", Some(id), None)?;
        }
        Ok(n > 0)
    }

    /// Records a model call (server side only).
    pub fn record_agent_attestation(&self, a: &AgentAttestation) -> Result<()> {
        self.conn().execute(
            "INSERT INTO agent_attestations(conversation, at, model, host, request_sha256, \
             response_sha256, content_sha256, author) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                a.conversation,
                a.at,
                a.model,
                a.host,
                a.request_sha256,
                a.response_sha256,
                a.content_sha256,
                a.author
            ],
        )?;
        Ok(())
    }

    /// The recorded model call whose answer text has this hash, for this conversation or one
    /// recorded without a conversation; the most recent first.
    pub fn agent_attestation_for(
        &self,
        conversation: &str,
        content_sha256: &str,
    ) -> Result<Option<AgentAttestation>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT conversation, at, model, host, request_sha256, response_sha256, \
                 content_sha256, author FROM agent_attestations \
                 WHERE content_sha256 = ?2 AND (conversation = ?1 OR conversation IS NULL) \
                 ORDER BY at DESC, id DESC LIMIT 1",
                [conversation, content_sha256],
                |r| {
                    Ok(AgentAttestation {
                        conversation: r.get(0)?,
                        at: r.get(1)?,
                        model: r.get(2)?,
                        host: r.get(3)?,
                        request_sha256: r.get(4)?,
                        response_sha256: r.get(5)?,
                        content_sha256: r.get(6)?,
                        author: r.get(7)?,
                    })
                },
            )
            .optional()?)
    }

    /// Consent to send case data of this case to `host`.
    pub fn agent_consent(&self, host: &str) -> Result<Option<AgentConsent>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT host, author, granted_at FROM agent_consent WHERE host = ?1",
                [host],
                |r| {
                    Ok(AgentConsent {
                        host: r.get(0)?,
                        author: r.get(1)?,
                        granted_at: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Grants or revokes the consent; recorded in the activity log in the same transaction (no
    /// consent without its entry). The first grant keeps its time and author; approving again is
    /// logged as such.
    pub fn set_agent_consent(&self, host: &str, on: bool, author: &str) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        if on {
            let new = self.conn().execute(
                "INSERT OR IGNORE INTO agent_consent(host, author, granted_at) VALUES (?1, ?2, ?3)",
                params![host, author, now_ms()],
            )? > 0;
            let detail = if new { "granted" } else { "granted again" };
            self.log(author, "agent.consent", Some(host), Some(detail))?;
        } else if self
            .conn()
            .execute("DELETE FROM agent_consent WHERE host = ?1", [host])?
            > 0
        {
            self.log(author, "agent.consent", Some(host), Some("revoked"))?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn attestations_are_found_by_answer_hash() {
        let dir = tempfile::tempdir().unwrap();
        let n = Notes::open_unbound(&dir.path().join("n.db")).unwrap();
        let a = AgentAttestation {
            conversation: Some("c1".into()),
            at: 1,
            model: Some("m".into()),
            host: "127.0.0.1:1234".into(),
            request_sha256: "aa".into(),
            response_sha256: "bb".into(),
            content_sha256: Some("cc".into()),
            author: "pia".into(),
        };
        n.record_agent_attestation(&a).unwrap();
        assert_eq!(n.agent_attestation_for("c1", "cc").unwrap(), Some(a));
        assert!(n.agent_attestation_for("c2", "cc").unwrap().is_none());
        assert!(n.agent_attestation_for("c1", "dd").unwrap().is_none());
    }

    #[test]
    fn conversations_and_consent() {
        let dir = tempfile::tempdir().unwrap();
        let n = Notes::open_unbound(&dir.path().join("n.db")).unwrap();
        assert!(valid_conversation_id("c_1-a"));
        assert!(!valid_conversation_id("a/b"));
        assert!(!valid_conversation_id(""));
        n.save_agent_conversation(
            "c1",
            "Wer hat Bitcoin erwähnt?",
            1,
            r#"{"m":["Übergabe am Bahnhof"]}"#,
            "pia",
        )
        .unwrap();
        n.save_agent_conversation("c2", "Andere Frage", 1, "{}", "pia")
            .unwrap();
        // Saving the running first turn again is not a new question.
        n.save_agent_conversation("c2", "Andere Frage", 1, "{\"x\":1}", "pia")
            .unwrap();
        let asked = |n: &Notes| {
            n.activity(100, None)
                .unwrap()
                .iter()
                .filter(|a| a.action == "agent.ask")
                .count()
        };
        assert_eq!(asked(&n), 2);
        n.save_agent_conversation_scoped("c3", "Q", 1, "{}", "pia", Some("deleted=only"))
            .unwrap();
        let log = n.activity(100, None).unwrap();
        let entry = log
            .iter()
            .find(|a| a.target.as_deref() == Some("c3"))
            .unwrap();
        assert_eq!(
            entry.detail.as_deref(),
            Some("Q [search scope: deleted=only]")
        );
        assert!(n.delete_agent_conversation("c3", "pia").unwrap());
        assert_eq!(n.agent_conversations("").unwrap().len(), 2);
        let hit = n.agent_conversations("übergabe BITCOIN").unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].id, "c1");
        n.save_agent_conversation("c1", "Neu", 2, "{}", "max")
            .unwrap();
        let (c, body) = n.agent_conversation("c1").unwrap().unwrap();
        assert_eq!(
            (c.title.as_str(), c.author.as_str(), c.turns),
            ("Neu", "pia", 2)
        );
        assert_eq!(body, "{}");
        assert!(n.delete_agent_conversation("c1", "pia").unwrap());
        assert!(n.agent_conversation("c1").unwrap().is_none());

        assert!(n.agent_consent("api.example.com").unwrap().is_none());
        n.set_agent_consent("api.example.com", true, "pia").unwrap();
        let first = n.agent_consent("api.example.com").unwrap().unwrap();
        assert_eq!(first.author, "pia");
        // Approving again keeps the first grant and is logged as such.
        n.set_agent_consent("api.example.com", true, "max").unwrap();
        assert_eq!(n.agent_consent("api.example.com").unwrap().unwrap(), first);
        let details: Vec<String> = n
            .activity(100, None)
            .unwrap()
            .into_iter()
            .filter(|a| a.action == "agent.consent")
            .filter_map(|a| a.detail)
            .collect();
        assert!(details.iter().any(|d| d == "granted again"), "{details:?}");
        n.set_agent_consent("api.example.com", false, "pia")
            .unwrap();
        assert!(n.agent_consent("api.example.com").unwrap().is_none());
        let log = n.activity(10, None).unwrap();
        assert!(log.iter().any(|a| a.action == "agent.consent"));
        assert!(log.iter().any(|a| a.action == "agent.ask"));
    }
}
