//! AI enrichment in the sidecar (ADR 0071): transcripts of voice messages and recordings and
//! translations of chat texts and transcripts. These are enriched values
//! (canonical-data-layer §4.7): they never come from the source and never change the case file.
//!
//! Storage is **content-addressed**:
//!
//! - a transcript belongs to the audio content (`ai_transcripts.sha256` = SHA-256 of the medium),
//! - a translation belongs to the original text and the target language
//!   (`ai_translations.text_sha256` = SHA-256 of the UTF-8 text).
//!
//! The same voice message in two exhibits, in a case with several exhibits (ADR 0033) or in a
//! portable case (ADR 0032) thus needs no re-keying; only [`ai_text_refs`] (which record field
//! holds which text, for search and display) points to record keys and is mapped on import like
//! the annotations.
//!
//! Every row records engine, model (with the SHA-256 of the model files where known), service and
//! parameters, so a result can be traced to what produced it.

use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value as J, json};
use std::collections::HashMap;
use std::path::Path;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ai_transcripts (
  sha256 TEXT PRIMARY KEY,         -- SHA-256 of the audio medium
  status TEXT NOT NULL,            -- ok | empty | failed | unsupported
  language TEXT,                   -- ISO 639-1 as detected or given
  language_prob REAL,
  text TEXT,                       -- whole transcript in the spoken language
  text_sha256 TEXT,                -- SHA-256 of `text` (key of its translation)
  segments TEXT,                   -- JSON [{start, end, text, noSpeech?, flags?}]
  duration_s REAL,
  flags TEXT,                      -- JSON list of plausibility notes
  engine TEXT NOT NULL,            -- local | openai | node
  model TEXT NOT NULL,
  model_sha256 TEXT,
  service TEXT,                    -- host[:port], node name or "local"
  params TEXT,                     -- JSON
  error TEXT,
  created_ms INTEGER NOT NULL,
  run_id INTEGER
);
CREATE INDEX IF NOT EXISTS ai_transcripts_text ON ai_transcripts(text_sha256);
CREATE TABLE IF NOT EXISTS ai_translations (
  text_sha256 TEXT NOT NULL,       -- SHA-256 of the original text
  target TEXT NOT NULL,            -- ISO 639-1 target language
  kind TEXT NOT NULL,              -- message | transcript
  status TEXT NOT NULL,            -- ok | same | failed | skipped
  source_lang TEXT,
  detector TEXT,
  detector_conf REAL,
  original TEXT NOT NULL,
  translated TEXT,
  engine TEXT NOT NULL,
  model TEXT NOT NULL,
  model_sha256 TEXT,
  service TEXT,
  params TEXT,
  error TEXT,
  created_ms INTEGER NOT NULL,
  run_id INTEGER,
  PRIMARY KEY (text_sha256, target)
);
CREATE TABLE IF NOT EXISTS ai_text_refs (
  record_key TEXT NOT NULL,
  field TEXT NOT NULL,
  text_sha256 TEXT NOT NULL,
  PRIMARY KEY (record_key, field)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ai_text_refs_text ON ai_text_refs(text_sha256);
CREATE TABLE IF NOT EXISTS ai_runs (
  id INTEGER PRIMARY KEY,
  started_ms INTEGER NOT NULL,
  finished_ms INTEGER,
  status TEXT NOT NULL,            -- running | done | failed | cancelled
  author TEXT NOT NULL,
  settings TEXT NOT NULL,          -- JSON without keys
  summary TEXT
);
-- Earlier versions (ADR 0071 addendum 2026-11-26): a re-run, "Retry failed" or "Discard
-- results" replaces the current row; a result that had text is kept here with its provenance,
-- so a text cited in a report stays retrievable. Same columns plus when and why it was replaced.
CREATE TABLE IF NOT EXISTS ai_transcripts_history (
  id INTEGER PRIMARY KEY,
  sha256 TEXT NOT NULL,
  status TEXT NOT NULL,
  language TEXT,
  language_prob REAL,
  text TEXT,
  text_sha256 TEXT,
  segments TEXT,
  duration_s REAL,
  flags TEXT,
  engine TEXT NOT NULL,
  model TEXT NOT NULL,
  model_sha256 TEXT,
  service TEXT,
  params TEXT,
  error TEXT,
  created_ms INTEGER NOT NULL,
  run_id INTEGER,
  replaced_ms INTEGER NOT NULL,
  replaced_by TEXT NOT NULL        -- rerun | clear | import
);
CREATE UNIQUE INDEX IF NOT EXISTS ai_transcripts_history_v
  ON ai_transcripts_history(sha256, created_ms, model);
CREATE TABLE IF NOT EXISTS ai_translations_history (
  id INTEGER PRIMARY KEY,
  text_sha256 TEXT NOT NULL,
  target TEXT NOT NULL,
  kind TEXT NOT NULL,
  status TEXT NOT NULL,
  source_lang TEXT,
  detector TEXT,
  detector_conf REAL,
  original TEXT NOT NULL,
  translated TEXT,
  engine TEXT NOT NULL,
  model TEXT NOT NULL,
  model_sha256 TEXT,
  service TEXT,
  params TEXT,
  error TEXT,
  created_ms INTEGER NOT NULL,
  run_id INTEGER,
  replaced_ms INTEGER NOT NULL,
  replaced_by TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ai_translations_history_v
  ON ai_translations_history(text_sha256, target, created_ms, model);
-- Consent per case to send case content (audio, texts) to a cloud service for enrichment
-- (ADR 0071 addendum 2026-11-26), like `agent_consent` for agent search (ADR 0045).
CREATE TABLE IF NOT EXISTS ai_consent (
  host TEXT PRIMARY KEY,           -- host[:port] of the service
  author TEXT NOT NULL,
  granted_at INTEGER NOT NULL
);
-- The same for the embedding service (ADR 0080 addendum 2026-12-26). Its own table: embeddings send
-- all texts and the images of the case, an approval of the enrichment does not cover that.
CREATE TABLE IF NOT EXISTS ai_embed_consent (
  host TEXT PRIMARY KEY,           -- host[:port] of the service
  author TEXT NOT NULL,
  granted_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ai_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE VIRTUAL TABLE IF NOT EXISTS ai_transcripts_fts USING fts5(text, content='ai_transcripts', content_rowid='rowid');
CREATE VIRTUAL TABLE IF NOT EXISTS ai_translations_fts USING fts5(translated, content='ai_translations', content_rowid='rowid');
CREATE TRIGGER IF NOT EXISTS ai_transcripts_ai AFTER INSERT ON ai_transcripts BEGIN
  INSERT INTO ai_transcripts_fts(rowid, text) VALUES (new.rowid, coalesce(new.text, ''));
END;
CREATE TRIGGER IF NOT EXISTS ai_transcripts_ad AFTER DELETE ON ai_transcripts BEGIN
  INSERT INTO ai_transcripts_fts(ai_transcripts_fts, rowid, text) VALUES ('delete', old.rowid, coalesce(old.text, ''));
END;
CREATE TRIGGER IF NOT EXISTS ai_transcripts_au AFTER UPDATE ON ai_transcripts BEGIN
  INSERT INTO ai_transcripts_fts(ai_transcripts_fts, rowid, text) VALUES ('delete', old.rowid, coalesce(old.text, ''));
  INSERT INTO ai_transcripts_fts(rowid, text) VALUES (new.rowid, coalesce(new.text, ''));
END;
CREATE TRIGGER IF NOT EXISTS ai_translations_ai AFTER INSERT ON ai_translations BEGIN
  INSERT INTO ai_translations_fts(rowid, translated) VALUES (new.rowid, coalesce(new.translated, ''));
END;
CREATE TRIGGER IF NOT EXISTS ai_translations_ad AFTER DELETE ON ai_translations BEGIN
  INSERT INTO ai_translations_fts(ai_translations_fts, rowid, translated) VALUES ('delete', old.rowid, coalesce(old.translated, ''));
END;
CREATE TRIGGER IF NOT EXISTS ai_translations_au AFTER UPDATE ON ai_translations BEGIN
  INSERT INTO ai_translations_fts(ai_translations_fts, rowid, translated) VALUES ('delete', old.rowid, coalesce(old.translated, ''));
  INSERT INTO ai_translations_fts(rowid, translated) VALUES (new.rowid, coalesce(new.translated, ''));
END;
"#;

/// Marker in `ai_state`: the full-text indexes of this sidecar match their tables.
const FTS_REBUILT: &str = "fts_rebuilt";

/// Creates the enrichment tables. Until 2026-12-25 a re-run replaced rows with `INSERT OR
/// REPLACE`, which does not run the delete trigger: the words of the replaced text stayed in the
/// full-text index (and could lead to another record that got its row number). Such an index is
/// rebuilt once; the marker makes every later opening cheap. Works inside and outside a
/// transaction.
pub(crate) fn create_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    let done = conn
        .prepare("SELECT 1 FROM ai_state WHERE key = ?1")?
        .exists([FTS_REBUILT])?;
    if done {
        return Ok(());
    }
    conn.execute_batch("SAVEPOINT ai_fts")?;
    let r = (|| -> Result<()> {
        // The write comes first: it waits for another writer, which may have done it meanwhile.
        let mine = conn.execute(
            "INSERT OR IGNORE INTO ai_state(key, value) VALUES (?1, '1')",
            [FTS_REBUILT],
        )?;
        if mine > 0 {
            conn.execute_batch(
                "INSERT INTO ai_transcripts_fts(ai_transcripts_fts) VALUES ('rebuild'); \
                 INSERT INTO ai_translations_fts(ai_translations_fts) VALUES ('rebuild');",
            )?;
        }
        Ok(())
    })();
    if r.is_err() {
        let _ = conn.execute_batch("ROLLBACK TO ai_fts");
    }
    conn.execute_batch("RELEASE ai_fts")?;
    r
}

impl crate::notes::Notes {
    /// Consent of this case for sending case content to the enrichment service at `host`:
    /// `(author, granted_at)`.
    pub fn ai_consent(&self, host: &str) -> Result<Option<(String, i64)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT author, granted_at FROM ai_consent WHERE host = ?1",
                [host],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Grants or revokes the consent of this case for `host`; recorded in the activity log
    /// (`ai.consent`).
    pub fn set_ai_consent(&self, host: &str, on: bool, author: &str) -> Result<()> {
        if on {
            self.conn().execute(
                "INSERT OR REPLACE INTO ai_consent(host, author, granted_at) VALUES (?1, ?2, ?3)",
                params![host, author, crate::notes::now_ms()],
            )?;
            self.log(author, "ai.consent", Some(host), Some("granted"))?;
        } else if self
            .conn()
            .execute("DELETE FROM ai_consent WHERE host = ?1", [host])?
            > 0
        {
            self.log(author, "ai.consent", Some(host), Some("revoked"))?;
        }
        Ok(())
    }
}

impl crate::notes::Notes {
    /// Consent of this case for sending its content and search texts to the embedding service at
    /// `host` (ADR 0080 addendum 2026-12-26): `(author, granted_at)`.
    pub fn embed_consent(&self, host: &str) -> Result<Option<(String, i64)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT author, granted_at FROM ai_embed_consent WHERE host = ?1",
                [host],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Grants or revokes the consent of this case for the embedding service at `host`; recorded in
    /// the activity log (`ai.consent`) in the same transaction (no consent without its entry).
    pub fn set_embed_consent(&self, host: &str, on: bool, author: &str) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        let changed = if on {
            self.conn().execute(
                "INSERT OR REPLACE INTO ai_embed_consent(host, author, granted_at) VALUES (?1, ?2, ?3)",
                params![host, author, crate::notes::now_ms()],
            )?
        } else {
            self.conn()
                .execute("DELETE FROM ai_embed_consent WHERE host = ?1", [host])?
        };
        if changed > 0 {
            let detail = if on {
                "granted (search by meaning)"
            } else {
                "revoked (search by meaning)"
            };
            self.log(author, "ai.consent", Some(host), Some(detail))?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// SHA-256 (hex) of a text as UTF-8; key of translations.
pub fn text_sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    flown6_catalog::hex(&Sha256::digest(text.as_bytes()))
}

/// Who produced a result.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Provenance {
    /// `local`, `openai`, `libretranslate`, `llm` or `node`.
    pub engine: String,
    pub model: String,
    pub model_sha256: Option<String>,
    /// `host[:port]`, node name or `local`.
    pub service: Option<String>,
    pub params: J,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    /// Seconds from the start of the recording.
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Probability that the segment contains no speech (where the engine reports it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_speech: Option<f64>,
    /// Plausibility notes of this segment (e.g. `hallucination`, `repetition`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub sha256: String,
    /// `ok`, `empty` (no speech), `failed`, `unsupported` (not decodable).
    pub status: String,
    pub language: Option<String>,
    pub language_prob: Option<f64>,
    pub text: Option<String>,
    pub segments: Vec<Segment>,
    pub duration_s: Option<f64>,
    pub flags: Vec<String>,
    pub provenance: Provenance,
    pub error: Option<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Translation {
    pub text_sha256: String,
    pub target: String,
    /// `message` or `transcript`.
    pub kind: String,
    /// `ok`, `same` (already in the target language), `failed`, `skipped`.
    pub status: String,
    pub source_lang: Option<String>,
    pub detector: Option<String>,
    pub detector_conf: Option<f64>,
    pub original: String,
    pub translated: Option<String>,
    pub provenance: Provenance,
    pub error: Option<String>,
    pub created_ms: i64,
}

/// Writer for the enrichment tables in a sidecar. Each result is committed on its own, so a
/// cancelled or crashed run keeps what it has done and the next run continues there.
pub struct EnrichStore {
    conn: Connection,
}

impl EnrichStore {
    /// Opens (creates) the sidecar and the enrichment tables.
    pub fn open(sidecar: &Path) -> Result<EnrichStore> {
        let conn = Connection::open(sidecar)?;
        crate::untrusted_schema(&conn)?;
        conn.execute_batch("PRAGMA busy_timeout = 15000;")?;
        create_schema(&conn)?;
        Ok(EnrichStore { conn })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Status of an existing transcript of this medium.
    pub fn transcript_status(&self, sha256: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status FROM ai_transcripts WHERE sha256 = ?1",
                [sha256],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Status and error of the stored transcript.
    pub fn transcript_state(&self, sha256: &str) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status, error FROM ai_transcripts WHERE sha256 = ?1",
                [sha256],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Stores a transcript; a different earlier one with text goes to the history first.
    pub fn put_transcript(&self, t: &Transcript, run_id: Option<i64>) -> Result<()> {
        let text_sha = t.text.as_deref().filter(|s| !s.is_empty()).map(text_sha256);
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            &format!(
                "INSERT OR IGNORE INTO ai_transcripts_history ({TRANSCRIPT_COLS}, run_id, replaced_ms, \
                 replaced_by) SELECT {TRANSCRIPT_COLS}, run_id, ?4, 'rerun' FROM ai_transcripts \
                 WHERE sha256 = ?1 AND text IS NOT NULL AND NOT (created_ms = ?2 AND text IS ?3)"
            ),
            params![t.sha256, t.created_ms, t.text, crate::notes::now_ms()],
        )?;
        // `ON CONFLICT … DO UPDATE`, not `OR REPLACE`: only then the trigger takes the replaced
        // text out of the full-text index.
        tx.execute(
            "INSERT INTO ai_transcripts (sha256, status, language, language_prob, text, \
             text_sha256, segments, duration_s, flags, engine, model, model_sha256, service, params, \
             error, created_ms, run_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, \
             ?13, ?14, ?15, ?16, ?17) \
             ON CONFLICT(sha256) DO UPDATE SET status = excluded.status, language = \
             excluded.language, language_prob = excluded.language_prob, text = excluded.text, \
             text_sha256 = excluded.text_sha256, segments = excluded.segments, duration_s = \
             excluded.duration_s, flags = excluded.flags, engine = excluded.engine, model = \
             excluded.model, model_sha256 = excluded.model_sha256, service = excluded.service, \
             params = excluded.params, error = excluded.error, created_ms = excluded.created_ms, \
             run_id = excluded.run_id",
            params![
                t.sha256,
                t.status,
                t.language,
                t.language_prob,
                t.text,
                text_sha,
                serde_json::to_string(&t.segments).unwrap_or_else(|_| "[]".into()),
                t.duration_s,
                serde_json::to_string(&t.flags).unwrap_or_else(|_| "[]".into()),
                t.provenance.engine,
                t.provenance.model,
                t.provenance.model_sha256,
                t.provenance.service,
                t.provenance.params.to_string(),
                t.error,
                t.created_ms,
                run_id,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Status of an existing translation of this text into `target`.
    pub fn translation_status(&self, text_sha: &str, target: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status FROM ai_translations WHERE text_sha256 = ?1 AND target = ?2",
                [text_sha, target],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Stores a translation; a different earlier one with text goes to the history first.
    pub fn put_translation(&self, t: &Translation, run_id: Option<i64>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            &format!(
                "INSERT OR IGNORE INTO ai_translations_history ({TRANSLATION_COLS}, run_id, \
                 replaced_ms, replaced_by) SELECT {TRANSLATION_COLS}, run_id, ?5, 'rerun' \
                 FROM ai_translations WHERE text_sha256 = ?1 AND target = ?2 \
                 AND translated IS NOT NULL AND NOT (created_ms = ?3 AND translated IS ?4)"
            ),
            params![
                t.text_sha256,
                t.target,
                t.created_ms,
                t.translated,
                crate::notes::now_ms()
            ],
        )?;
        tx.execute(
            "INSERT INTO ai_translations (text_sha256, target, kind, status, source_lang, \
             detector, detector_conf, original, translated, engine, model, model_sha256, service, \
             params, error, created_ms, run_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
             ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
             ON CONFLICT(text_sha256, target) DO UPDATE SET kind = excluded.kind, status = \
             excluded.status, source_lang = excluded.source_lang, detector = excluded.detector, \
             detector_conf = excluded.detector_conf, original = excluded.original, translated = \
             excluded.translated, engine = excluded.engine, model = excluded.model, model_sha256 \
             = excluded.model_sha256, service = excluded.service, params = excluded.params, error \
             = excluded.error, created_ms = excluded.created_ms, run_id = excluded.run_id",
            params![
                t.text_sha256,
                t.target,
                t.kind,
                t.status,
                t.source_lang,
                t.detector,
                t.detector_conf,
                t.original,
                t.translated,
                t.provenance.engine,
                t.provenance.model,
                t.provenance.model_sha256,
                t.provenance.service,
                t.provenance.params.to_string(),
                t.error,
                t.created_ms,
                run_id,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Which record field holds which text (`record_key`, `field`, `text_sha256`), in one
    /// transaction.
    pub fn put_refs(&self, refs: &[(String, String, String)]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT OR REPLACE INTO ai_text_refs (record_key, field, text_sha256) VALUES (?1, ?2, ?3)",
            )?;
            for (k, f, s) in refs {
                st.execute(params![k, f, s])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn start_run(&self, author: &str, settings: &J) -> Result<i64> {
        // A run that is still `running` belongs to a process that has ended (crash, power loss).
        self.conn.execute(
            "UPDATE ai_runs SET status = 'interrupted' WHERE status = 'running'",
            [],
        )?;
        self.conn.execute(
            "INSERT INTO ai_runs (started_ms, status, author, settings) VALUES (?1, 'running', ?2, ?3)",
            params![crate::notes::now_ms(), author, settings.to_string()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_run(&self, id: i64, status: &str, summary: &J) -> Result<()> {
        self.conn.execute(
            "UPDATE ai_runs SET finished_ms = ?2, status = ?3, summary = ?4 WHERE id = ?1",
            params![id, crate::notes::now_ms(), status, summary.to_string()],
        )?;
        Ok(())
    }

    /// Removes results so that the next run produces them again: `transcripts`,
    /// `translations`, `failed` (only failed ones of both) or `all`. Results with text are kept
    /// in the history (a discarded text may be cited in a report).
    pub fn clear(&self, what: &str) -> Result<usize> {
        let keep_t = format!(
            "INSERT OR IGNORE INTO ai_transcripts_history ({TRANSCRIPT_COLS}, run_id, replaced_ms, \
             replaced_by) SELECT {TRANSCRIPT_COLS}, run_id, ?1, 'clear' FROM ai_transcripts \
             WHERE text IS NOT NULL"
        );
        let keep_x = format!(
            "INSERT OR IGNORE INTO ai_translations_history ({TRANSLATION_COLS}, run_id, \
             replaced_ms, replaced_by) SELECT {TRANSLATION_COLS}, run_id, ?1, 'clear' \
             FROM ai_translations WHERE translated IS NOT NULL"
        );
        let (keep, sql): (Vec<&str>, &[&str]) = match what {
            "transcripts" => (vec![keep_t.as_str()], &["DELETE FROM ai_transcripts"]),
            "translations" => (vec![keep_x.as_str()], &["DELETE FROM ai_translations"]),
            // Failed rows have no text: nothing to keep.
            "failed" => (
                vec![],
                &[
                    "DELETE FROM ai_transcripts WHERE status = 'failed'",
                    "DELETE FROM ai_translations WHERE status = 'failed'",
                ],
            ),
            "all" => (
                vec![keep_t.as_str(), keep_x.as_str()],
                &[
                    "DELETE FROM ai_transcripts",
                    "DELETE FROM ai_translations",
                    "DELETE FROM ai_text_refs",
                ],
            ),
            _ => {
                return Err(crate::CaseError::Input(format!(
                    "unknown selection: {what}"
                )));
            }
        };
        let tx = self.conn.unchecked_transaction()?;
        let now = crate::notes::now_ms();
        for q in keep {
            tx.execute(q, [now])?;
        }
        let mut n = 0;
        for q in sql {
            // `execute` counts only the rows of the statement, not those of the FTS triggers.
            n += tx.execute(q, [])?;
        }
        tx.commit()?;
        Ok(n)
    }
}

/// Is the enrichment schema present in `schema` (e.g. `notes` attached to the case file)?
pub fn present(conn: &Connection, schema: &str) -> bool {
    conn.query_row(
        &format!(
            "SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = 'ai_transcripts'"
        ),
        [],
        |_| Ok(()),
    )
    .is_ok()
}

fn json_col(s: Option<String>) -> J {
    s.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(J::Null)
}

fn provenance_json(
    engine: String,
    model: String,
    model_sha: Option<String>,
    service: Option<String>,
    params: Option<String>,
) -> J {
    json!({
        "engine": engine,
        "model": model,
        "modelSha256": model_sha,
        "service": service,
        "params": json_col(params),
    })
}

const TRANSCRIPT_COLS: &str = "sha256, status, language, language_prob, text, text_sha256, \
     segments, duration_s, flags, engine, model, model_sha256, service, params, error, created_ms";

fn transcript_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<J> {
    Ok(json!({
        "sha256": r.get::<_, String>(0)?,
        "status": r.get::<_, String>(1)?,
        "language": r.get::<_, Option<String>>(2)?,
        "languageProb": r.get::<_, Option<f64>>(3)?,
        "text": r.get::<_, Option<String>>(4)?,
        "textSha256": r.get::<_, Option<String>>(5)?,
        "segments": json_col(r.get(6)?),
        "durationS": r.get::<_, Option<f64>>(7)?,
        "flags": json_col(r.get(8)?),
        "provenance": provenance_json(r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?),
        "error": r.get::<_, Option<String>>(14)?,
        "createdMs": r.get::<_, i64>(15)?,
        "enriched": { "kind": "transcript" },
    }))
}

const TRANSLATION_COLS: &str = "text_sha256, target, kind, status, source_lang, detector, \
     detector_conf, original, translated, engine, model, model_sha256, service, params, error, created_ms";

fn translation_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<J> {
    let engine: String = r.get(9)?;
    let model: String = r.get(10)?;
    Ok(json!({
        "textSha256": r.get::<_, String>(0)?,
        "target": r.get::<_, String>(1)?,
        "kind": r.get::<_, String>(2)?,
        "status": r.get::<_, String>(3)?,
        "sourceLang": r.get::<_, Option<String>>(4)?,
        "detector": r.get::<_, Option<String>>(5)?,
        "detectorConf": r.get::<_, Option<f64>>(6)?,
        "original": r.get::<_, String>(7)?,
        "translated": r.get::<_, Option<String>>(8)?,
        "provenance": provenance_json(engine.clone(), model.clone(), r.get(11)?, r.get(12)?, r.get(13)?),
        "error": r.get::<_, Option<String>>(14)?,
        "createdMs": r.get::<_, i64>(15)?,
        // canonical-data-layer §4.7
        "enriched": { "kind": "translation", "source": "ai", "method": format!("{engine}:{model}") },
    }))
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

/// Does `schema` have the history tables (sidecars from before 26 November 2026 get them on the
/// next write)?
fn history_present(conn: &Connection, schema: &str) -> bool {
    conn.query_row(
        &format!(
            "SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = 'ai_transcripts_history'"
        ),
        [],
        |_| Ok(()),
    )
    .is_ok()
}

/// Adds run, replacement time and reason of a history row (columns after the 16 regular ones).
fn with_replacement(mut v: J, r: &rusqlite::Row<'_>) -> rusqlite::Result<J> {
    v["runId"] = json!(r.get::<_, Option<i64>>(16)?);
    v["replacedMs"] = json!(r.get::<_, i64>(17)?);
    v["replacedBy"] = json!(r.get::<_, String>(18)?);
    Ok(v)
}

/// Earlier transcripts of these media, newest first: `{sha256: [transcript…]}`.
pub fn transcript_history(
    conn: &Connection,
    schema: &str,
    shas: &[String],
) -> Result<HashMap<String, Vec<J>>> {
    let mut out: HashMap<String, Vec<J>> = HashMap::new();
    if shas.is_empty() || !history_present(conn, schema) {
        return Ok(out);
    }
    for chunk in shas.chunks(500) {
        let mut st = conn.prepare(&format!(
            "SELECT {TRANSCRIPT_COLS}, run_id, replaced_ms, replaced_by \
             FROM {schema}.ai_transcripts_history WHERE sha256 IN ({}) \
             ORDER BY created_ms DESC, id DESC",
            placeholders(chunk.len())
        ))?;
        let rows = st.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
            with_replacement(transcript_row(r)?, r)
        })?;
        for r in rows {
            let v = r?;
            if let Some(s) = v["sha256"].as_str() {
                out.entry(s.to_string()).or_default().push(v);
            }
        }
    }
    Ok(out)
}

/// Earlier translations of these texts into `target`, newest first: `{text_sha256: [...]}`.
pub fn translation_history(
    conn: &Connection,
    schema: &str,
    text_shas: &[String],
    target: &str,
) -> Result<HashMap<String, Vec<J>>> {
    let mut out: HashMap<String, Vec<J>> = HashMap::new();
    if text_shas.is_empty() || !history_present(conn, schema) {
        return Ok(out);
    }
    for chunk in text_shas.chunks(500) {
        let mut st = conn.prepare(&format!(
            "SELECT {TRANSLATION_COLS}, run_id, replaced_ms, replaced_by \
             FROM {schema}.ai_translations_history WHERE target = ? AND text_sha256 IN ({}) \
             ORDER BY created_ms DESC, id DESC",
            placeholders(chunk.len())
        ))?;
        let mut p: Vec<&str> = vec![target];
        p.extend(chunk.iter().map(String::as_str));
        let rows = st.query_map(rusqlite::params_from_iter(p), |r| {
            with_replacement(translation_row(r)?, r)
        })?;
        for r in rows {
            let v = r?;
            if let Some(s) = v["textSha256"].as_str() {
                out.entry(s.to_string()).or_default().push(v);
            }
        }
    }
    Ok(out)
}

/// Sets `history` on each result that has earlier versions (key field `key`).
fn attach_history<'a>(
    items: impl Iterator<Item = &'a mut J>,
    key: &str,
    hist: &mut HashMap<String, Vec<J>>,
) {
    for v in items {
        if let Some(h) = v[key].as_str().and_then(|k| hist.remove(k)) {
            v["history"] = J::Array(h);
        }
    }
}

/// Transcripts of these media (by SHA-256), with the translation of the transcript into
/// `target` where present (`translation`).
pub fn transcripts_for(
    conn: &Connection,
    schema: &str,
    shas: &[String],
    target: Option<&str>,
) -> Result<HashMap<String, J>> {
    let mut out = HashMap::new();
    if shas.is_empty() || !present(conn, schema) {
        return Ok(out);
    }
    for chunk in shas.chunks(500) {
        let mut st = conn.prepare(&format!(
            "SELECT {TRANSCRIPT_COLS} FROM {schema}.ai_transcripts WHERE sha256 IN ({})",
            placeholders(chunk.len())
        ))?;
        let rows = st.query_map(rusqlite::params_from_iter(chunk.iter()), transcript_row)?;
        for r in rows {
            let v = r?;
            if let Some(s) = v["sha256"].as_str() {
                out.insert(s.to_string(), v);
            }
        }
    }
    let mut hist = transcript_history(conn, schema, &out.keys().cloned().collect::<Vec<_>>())?;
    attach_history(out.values_mut(), "sha256", &mut hist);
    if let Some(target) = target {
        let texts: Vec<String> = out
            .values()
            .filter_map(|v| v["textSha256"].as_str().map(str::to_string))
            .collect();
        let tr = translations_for_texts(conn, schema, &texts, target)?;
        for v in out.values_mut() {
            if let Some(t) = v["textSha256"].as_str().and_then(|s| tr.get(s)) {
                v["translation"] = t.clone();
            }
        }
    }
    Ok(out)
}

/// Translations of these texts (by SHA-256) into `target`.
pub fn translations_for_texts(
    conn: &Connection,
    schema: &str,
    text_shas: &[String],
    target: &str,
) -> Result<HashMap<String, J>> {
    let mut out = HashMap::new();
    if text_shas.is_empty() || !present(conn, schema) {
        return Ok(out);
    }
    for chunk in text_shas.chunks(500) {
        let mut st = conn.prepare(&format!(
            "SELECT {TRANSLATION_COLS} FROM {schema}.ai_translations WHERE target = ? AND text_sha256 IN ({})",
            placeholders(chunk.len())
        ))?;
        let mut p: Vec<&str> = vec![target];
        p.extend(chunk.iter().map(String::as_str));
        let rows = st.query_map(rusqlite::params_from_iter(p), translation_row)?;
        for r in rows {
            let v = r?;
            if let Some(s) = v["textSha256"].as_str() {
                out.insert(s.to_string(), v);
            }
        }
    }
    let mut hist = translation_history(
        conn,
        schema,
        &out.keys().cloned().collect::<Vec<_>>(),
        target,
    )?;
    attach_history(out.values_mut(), "textSha256", &mut hist);
    Ok(out)
}

/// Translations of record fields: `{record_key: {field: translation}}`.
pub fn translations_for_records(
    conn: &Connection,
    schema: &str,
    keys: &[String],
    target: &str,
) -> Result<HashMap<String, HashMap<String, J>>> {
    let mut out: HashMap<String, HashMap<String, J>> = HashMap::new();
    if keys.is_empty() || !present(conn, schema) {
        return Ok(out);
    }
    let cols: String = TRANSLATION_COLS
        .split(", ")
        .map(|c| format!("t.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    for chunk in keys.chunks(500) {
        let mut st = conn.prepare(&format!(
            "SELECT r.record_key, r.field, {cols} FROM {schema}.ai_text_refs r \
             JOIN {schema}.ai_translations t ON t.text_sha256 = r.text_sha256 AND t.target = ? \
             WHERE r.record_key IN ({})",
            placeholders(chunk.len())
        ))?;
        let mut p: Vec<&str> = vec![target];
        p.extend(chunk.iter().map(String::as_str));
        let mut rows = st.query(rusqlite::params_from_iter(p))?;
        while let Some(r) = rows.next()? {
            let key: String = r.get(0)?;
            let field: String = r.get(1)?;
            // `translation_row` reads from column 0; shift by the two leading columns.
            let v = shifted_translation(r, 2)?;
            out.entry(key).or_default().insert(field, v);
        }
    }
    let texts: Vec<String> = out
        .values()
        .flat_map(|m| m.values())
        .filter_map(|v| v["textSha256"].as_str().map(str::to_string))
        .collect();
    let hist = translation_history(conn, schema, &texts, target)?;
    if !hist.is_empty() {
        for v in out.values_mut().flat_map(|m| m.values_mut()) {
            if let Some(h) = v["textSha256"].as_str().and_then(|k| hist.get(k)) {
                v["history"] = J::Array(h.clone());
            }
        }
    }
    Ok(out)
}

fn shifted_translation(r: &rusqlite::Row<'_>, o: usize) -> rusqlite::Result<J> {
    let engine: String = r.get(o + 9)?;
    let model: String = r.get(o + 10)?;
    Ok(json!({
        "textSha256": r.get::<_, String>(o)?,
        "target": r.get::<_, String>(o + 1)?,
        "kind": r.get::<_, String>(o + 2)?,
        "status": r.get::<_, String>(o + 3)?,
        "sourceLang": r.get::<_, Option<String>>(o + 4)?,
        "detector": r.get::<_, Option<String>>(o + 5)?,
        "detectorConf": r.get::<_, Option<f64>>(o + 6)?,
        "original": r.get::<_, String>(o + 7)?,
        "translated": r.get::<_, Option<String>>(o + 8)?,
        "provenance": provenance_json(engine.clone(), model.clone(), r.get(o + 11)?, r.get(o + 12)?, r.get(o + 13)?),
        "error": r.get::<_, Option<String>>(o + 14)?,
        "createdMs": r.get::<_, i64>(o + 15)?,
        "enriched": { "kind": "translation", "source": "ai", "method": format!("{engine}:{model}") },
    }))
}

/// FTS5 query from free text: every word as a quoted prefix-free term, all must occur.
pub fn fts_query(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"", w.replace('"', "")))
        .collect();
    (!words.is_empty()).then(|| words.join(" AND "))
}

/// SQL condition on `artifacts` (alias `a`) that matches records whose voice message/recording
/// transcript, its translation, or the translation of one of its texts matches the FTS5 query.
/// Binds the query [`SEARCH_PARAMS`] times as anonymous `?` parameters; returns `None` if the
/// sidecar has no enrichment tables.
pub fn search_condition(conn: &Connection, schema: &str) -> Option<String> {
    present(conn, schema).then(|| search_sql(schema))
}

/// Number of parameters of [`search_sql`] (all the same FTS5 query).
pub const SEARCH_PARAMS: usize = 3;

/// [`search_condition`] without checking that the tables exist.
pub fn search_sql(schema: &str) -> String {
    format!(
        "(a.id IN (SELECT am.artifact_id FROM artifact_media am WHERE am.media_sha256 IN \
           (SELECT t.sha256 FROM {schema}.ai_transcripts t WHERE t.rowid IN \
             (SELECT rowid FROM {schema}.ai_transcripts_fts WHERE ai_transcripts_fts MATCH ?) \
            OR t.text_sha256 IN (SELECT x.text_sha256 FROM {schema}.ai_translations x WHERE x.rowid IN \
             (SELECT rowid FROM {schema}.ai_translations_fts WHERE ai_translations_fts MATCH ?)))) \
         OR a.record_key IN (SELECT r.record_key FROM {schema}.ai_text_refs r WHERE r.text_sha256 IN \
           (SELECT x.text_sha256 FROM {schema}.ai_translations x WHERE x.rowid IN \
             (SELECT rowid FROM {schema}.ai_translations_fts WHERE ai_translations_fts MATCH ?))))"
    )
}

/// Does the sidecar hold any transcript or translation?
pub fn any(conn: &Connection, schema: &str) -> bool {
    present(conn, schema)
        && conn
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM {schema}.ai_transcripts WHERE status = 'ok') \
                     OR EXISTS (SELECT 1 FROM {schema}.ai_translations WHERE status = 'ok')"
                ),
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
}

/// SQL condition "has an enrichment" for the filter: `transcript` (one of its media has a
/// transcript with text) or `translation` (a field has a translation that differs from the
/// original).
pub fn has_condition(conn: &Connection, schema: &str, what: &str) -> Option<String> {
    if !present(conn, schema) {
        return Some("0".into());
    }
    match what {
        "transcript" => Some(format!(
            "a.id IN (SELECT am.artifact_id FROM artifact_media am JOIN {schema}.ai_transcripts t \
             ON t.sha256 = am.media_sha256 WHERE t.status = 'ok')"
        )),
        "translation" => Some(format!(
            "a.record_key IN (SELECT r.record_key FROM {schema}.ai_text_refs r JOIN {schema}.ai_translations x \
             ON x.text_sha256 = r.text_sha256 WHERE x.status = 'ok')"
        )),
        _ => None,
    }
}

/// Counters for the status display.
pub fn status(conn: &Connection, schema: &str) -> Result<J> {
    if !present(conn, schema) {
        return Ok(json!({ "present": false }));
    }
    let count = |sql: &str| -> Result<J> {
        let mut st = conn.prepare(sql)?;
        let mut m = serde_json::Map::new();
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            m.insert(r.get::<_, String>(0)?, json!(r.get::<_, i64>(1)?));
        }
        Ok(J::Object(m))
    };
    let transcripts = count(&format!(
        "SELECT status, count(*) FROM {schema}.ai_transcripts GROUP BY status"
    ))?;
    let translations = count(&format!(
        "SELECT status, count(*) FROM {schema}.ai_translations GROUP BY status"
    ))?;
    let languages = count(&format!(
        "SELECT language, count(*) FROM {schema}.ai_transcripts WHERE status = 'ok' AND language IS NOT NULL GROUP BY language ORDER BY 2 DESC LIMIT 30"
    ))?;
    let last_run = conn
        .query_row(
            &format!(
                "SELECT id, started_ms, finished_ms, status, author, settings, summary FROM {schema}.ai_runs ORDER BY id DESC LIMIT 1"
            ),
            [],
            |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "startedMs": r.get::<_, i64>(1)?,
                    "finishedMs": r.get::<_, Option<i64>>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "author": r.get::<_, String>(4)?,
                    "settings": json_col(r.get(5)?),
                    "summary": json_col(r.get(6)?),
                }))
            },
        )
        .optional()?;
    Ok(json!({
        "present": true,
        "transcripts": transcripts,
        "translations": translations,
        "languages": languages,
        "lastRun": last_run,
    }))
}

/// Takes the enrichment of an exhibit's or a merged source's sidecar into this sidecar
/// (case with several exhibits, `flowN6 merge`). Transcripts and translations are
/// content-addressed and copied as they are (existing rows stay); the text references are
/// mapped with `keys` (old record key → new one); `lost` gets the record key of every reference
/// that `keys` does not know. Returns the number of copied rows.
pub fn import(
    target: &Connection,
    sidecar: &Path,
    keys: &HashMap<String, String>,
    lost: &mut dyn FnMut(&str),
) -> Result<i64> {
    create_schema(target)?;
    let src = Connection::open_with_flags(sidecar, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    crate::untrusted_schema(&src)?;
    if !present(&src, "main") {
        return Ok(0);
    }
    let mut n = 0i64;
    let tx = target.unchecked_transaction()?;
    let now = crate::notes::now_ms();
    // Current rows; one the target already has differently (another run on the same content)
    // stays as it is there, the source's one goes to the history.
    for (table, cols, same) in [
        (
            "ai_transcripts",
            TRANSCRIPT_COLS,
            "SELECT 1 FROM ai_transcripts WHERE sha256 = ?1 AND (created_ms != ?2 OR model != ?3) \
             AND ?4 IS NOT NULL AND ?5 IS NULL",
        ),
        (
            "ai_translations",
            TRANSLATION_COLS,
            "SELECT 1 FROM ai_translations WHERE text_sha256 = ?1 AND target = ?5 \
             AND (created_ms != ?2 OR model != ?3) AND ?4 IS NOT NULL",
        ),
    ] {
        let transcripts = table == "ai_transcripts";
        let mut st = src.prepare(&format!("SELECT {cols}, run_id FROM {table}"))?;
        let mut ins = tx.prepare(&format!(
            "INSERT OR IGNORE INTO {table} ({cols}) VALUES ({})",
            placeholders(16)
        ))?;
        let mut differs = tx.prepare(same)?;
        let mut keep = tx.prepare(&format!(
            "INSERT OR IGNORE INTO {table}_history ({cols}, run_id, replaced_ms, replaced_by) \
             VALUES ({}, ?, 'import')",
            placeholders(17)
        ))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let vals: Vec<rusqlite::types::Value> =
                (0..17).map(|i| r.get(i)).collect::<rusqlite::Result<_>>()?;
            let added = ins.execute(rusqlite::params_from_iter(&vals[..16]))? as i64;
            n += added;
            if added == 0 {
                // Key, created_ms, model and text column of the row.
                let (text_col, model_col) = if transcripts { (4, 10) } else { (8, 10) };
                let key = &vals[0];
                let target = if transcripts {
                    rusqlite::types::Value::Null
                } else {
                    vals[1].clone()
                };
                if differs.exists(rusqlite::params![
                    key,
                    vals[15],
                    vals[model_col],
                    vals[text_col],
                    target
                ])? {
                    let mut h = vals.clone();
                    h.push(rusqlite::types::Value::Integer(now));
                    keep.execute(rusqlite::params_from_iter(h))?;
                }
            }
        }
    }
    // Earlier versions of the source.
    if history_present(&src, "main") {
        for (table, cols) in [
            ("ai_transcripts_history", TRANSCRIPT_COLS),
            ("ai_translations_history", TRANSLATION_COLS),
        ] {
            let all = format!("{cols}, run_id, replaced_ms, replaced_by");
            let mut st = src.prepare(&format!("SELECT {all} FROM {table}"))?;
            let mut ins = tx.prepare(&format!(
                "INSERT OR IGNORE INTO {table} ({all}) VALUES ({})",
                placeholders(19)
            ))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let vals: Vec<rusqlite::types::Value> =
                    (0..19).map(|i| r.get(i)).collect::<rusqlite::Result<_>>()?;
                ins.execute(rusqlite::params_from_iter(vals))?;
            }
        }
    }
    {
        let mut st = src.prepare("SELECT record_key, field, text_sha256 FROM ai_text_refs")?;
        let mut ins = tx.prepare(
            "INSERT OR REPLACE INTO ai_text_refs (record_key, field, text_sha256) VALUES (?1, ?2, ?3)",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (k, f, s): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            if let Some(nk) = keys.get(&k).filter(|k| !k.is_empty()) {
                ins.execute(params![nk, f, s])?;
            } else {
                lost(&k);
            }
        }
    }
    tx.commit()?;
    Ok(n)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn transcript(sha: &str, text: &str) -> Transcript {
        Transcript {
            sha256: sha.into(),
            status: "ok".into(),
            language: Some("fr".into()),
            text: Some(text.into()),
            segments: vec![Segment {
                start: 0.0,
                end: 2.5,
                text: text.into(),
                ..Default::default()
            }],
            provenance: Provenance {
                engine: "local".into(),
                model: "whisper-tiny".into(),
                params: json!({"beam": 1}),
                ..Default::default()
            },
            created_ms: 1,
            ..Default::default()
        }
    }

    #[test]
    fn stores_reads_searches_and_imports() {
        let dir = tempfile::tempdir().unwrap();
        let side = dir.path().join("case.notes.db");
        let s = EnrichStore::open(&side).unwrap();
        let run = s.start_run("tester", &json!({"x": 1})).unwrap();
        s.put_transcript(&transcript("aa", "le rendez-vous est demain"), Some(run))
            .unwrap();
        let tsha = text_sha256("le rendez-vous est demain");
        let tr = Translation {
            text_sha256: tsha.clone(),
            target: "de".into(),
            kind: "transcript".into(),
            status: "ok".into(),
            source_lang: Some("fr".into()),
            original: "le rendez-vous est demain".into(),
            translated: Some("das Treffen ist morgen".into()),
            provenance: Provenance {
                engine: "local".into(),
                model: "madlad".into(),
                ..Default::default()
            },
            created_ms: 2,
            ..Default::default()
        };
        s.put_translation(&tr, Some(run)).unwrap();
        let msg = text_sha256("hola");
        let mut m = tr.clone();
        m.text_sha256 = msg.clone();
        m.kind = "message".into();
        m.original = "hola".into();
        m.translated = Some("hallo".into());
        s.put_translation(&m, Some(run)).unwrap();
        s.put_refs(&[("k1".into(), "body".into(), msg.clone())])
            .unwrap();
        s.finish_run(run, "done", &json!({"n": 2})).unwrap();
        assert_eq!(s.transcript_status("aa").unwrap().as_deref(), Some("ok"));
        // Replacing keeps the FTS index in step.
        s.put_transcript(&transcript("aa", "le rendez-vous est demain"), Some(run))
            .unwrap();

        let c = s.conn();
        let t = transcripts_for(c, "main", &["aa".into()], Some("de")).unwrap();
        assert_eq!(
            t["aa"]["translation"]["translated"],
            "das Treffen ist morgen"
        );
        assert_eq!(t["aa"]["segments"][0]["end"], 2.5);
        let r = translations_for_records(c, "main", &["k1".into()], "de").unwrap();
        assert_eq!(r["k1"]["body"]["translated"], "hallo");
        assert_eq!(r["k1"]["body"]["enriched"]["kind"], "translation");

        // Search over a minimal case schema.
        c.execute_batch(
            "CREATE TABLE artifacts (id INTEGER PRIMARY KEY, record_key TEXT); \
             CREATE TABLE artifact_media (artifact_id INTEGER, media_sha256 TEXT); \
             INSERT INTO artifacts VALUES (1, 'k1'), (2, 'k2'), (3, 'k3'); \
             INSERT INTO artifact_media VALUES (2, 'aa');",
        )
        .unwrap();
        let cond = search_condition(c, "main").unwrap();
        assert!(any(c, "main"));
        let ids = |q: &str| -> Vec<i64> {
            let mut st = c
                .prepare(&format!(
                    "SELECT a.id FROM artifacts a WHERE {cond} ORDER BY a.id"
                ))
                .unwrap();
            let q = fts_query(q).unwrap();
            st.query_map([&q, &q, &q], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(ids("rendez-vous demain"), vec![2]);
        // The translation of the transcript leads to the record with the recording.
        assert_eq!(ids("Treffen morgen"), vec![2]);
        assert_eq!(ids("hallo"), vec![1]);
        assert!(ids("nichts").is_empty());
        let has = has_condition(c, "main", "transcript").unwrap();
        let n: i64 = c
            .query_row(
                &format!("SELECT count(*) FROM artifacts a WHERE {has}"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        let st = status(c, "main").unwrap();
        assert_eq!(st["transcripts"]["ok"], 1);
        assert_eq!(st["lastRun"]["status"], "done");

        // Import into another sidecar with mapped keys.
        let side2 = dir.path().join("fall.notes.db");
        let c2 = Connection::open(&side2).unwrap();
        let keys: HashMap<String, String> = [("k1".to_string(), "n1".to_string())].into();
        assert_eq!(import(&c2, &side, &keys, &mut |_| {}).unwrap(), 3);
        let r = translations_for_records(&c2, "main", &["n1".into()], "de").unwrap();
        assert_eq!(r["n1"]["body"]["translated"], "hallo");
        // Again: nothing new.
        assert_eq!(import(&c2, &side, &keys, &mut |_| {}).unwrap(), 0);
        assert_eq!(s.clear("translations").unwrap(), 2);
    }

    fn found(s: &EnrichStore, table: &str, word: &str) -> i64 {
        s.conn()
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?1"),
                [word],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A re-run takes the replaced text out of the full-text index.
    #[test]
    fn replaced_texts_leave_the_search() {
        let dir = tempfile::tempdir().unwrap();
        let s = EnrichStore::open(&dir.path().join("case.notes.db")).unwrap();
        s.put_transcript(&transcript("aa", "kangaroo"), None)
            .unwrap();
        let mut t2 = transcript("aa", "wallaby");
        t2.created_ms = 5;
        s.put_transcript(&t2, None).unwrap();
        let mut tr = Translation {
            text_sha256: "x".into(),
            target: "de".into(),
            kind: "message".into(),
            status: "ok".into(),
            original: "o".into(),
            translated: Some("falsch".into()),
            created_ms: 1,
            ..Default::default()
        };
        s.put_translation(&tr, None).unwrap();
        tr.translated = Some("richtig".into());
        tr.created_ms = 2;
        s.put_translation(&tr, None).unwrap();
        assert_eq!(found(&s, "ai_transcripts_fts", "kangaroo"), 0);
        assert_eq!(found(&s, "ai_transcripts_fts", "wallaby"), 1);
        assert_eq!(found(&s, "ai_translations_fts", "falsch"), 0);
        assert_eq!(found(&s, "ai_translations_fts", "richtig"), 1);
        s.conn()
            .execute_batch(
                "INSERT INTO ai_transcripts_fts(ai_transcripts_fts, rank) VALUES ('integrity-check', 1); \
                 INSERT INTO ai_translations_fts(ai_translations_fts, rank) VALUES ('integrity-check', 1);",
            )
            .unwrap();
    }

    /// A sidecar written before the fix is rebuilt on the next opening, exactly once.
    #[test]
    fn stale_search_of_an_older_sidecar_is_rebuilt_once() {
        let dir = tempfile::tempdir().unwrap();
        let side = dir.path().join("case.notes.db");
        let stale = |s: &EnrichStore| {
            s.conn()
                .execute_batch(
                    "INSERT INTO ai_transcripts_fts(rowid, text) VALUES (77, 'kangaroo');",
                )
                .unwrap();
        };
        let s = EnrichStore::open(&side).unwrap();
        s.put_transcript(&transcript("aa", "wallaby"), None)
            .unwrap();
        stale(&s);
        s.conn().execute_batch("DELETE FROM ai_state;").unwrap();
        drop(s);
        let s = EnrichStore::open(&side).unwrap();
        assert_eq!(found(&s, "ai_transcripts_fts", "kangaroo"), 0);
        assert_eq!(found(&s, "ai_transcripts_fts", "wallaby"), 1);
        // With the marker nothing is rebuilt again (visible by an entry put in on purpose).
        stale(&s);
        drop(s);
        let s = EnrichStore::open(&side).unwrap();
        assert_eq!(found(&s, "ai_transcripts_fts", "kangaroo"), 1);
    }

    #[test]
    fn consent_per_case_is_logged() {
        let dir = tempfile::tempdir().unwrap();
        let n = crate::notes::Notes::open_unbound(&dir.path().join("n.db")).unwrap();
        assert!(n.ai_consent("api.example.com").unwrap().is_none());
        // Embeddings have a consent of their own, for exactly the host.
        n.set_embed_consent("vec.example.com", true, "pia").unwrap();
        assert!(n.embed_consent("vec.example.com").unwrap().is_some());
        assert!(n.embed_consent("other.example.com").unwrap().is_none());
        assert!(n.ai_consent("vec.example.com").unwrap().is_none());
        n.set_embed_consent("vec.example.com", false, "pia")
            .unwrap();
        assert!(n.embed_consent("vec.example.com").unwrap().is_none());
        n.set_ai_consent("api.example.com", true, "pia").unwrap();
        assert!(n.embed_consent("api.example.com").unwrap().is_none());
        assert_eq!(n.ai_consent("api.example.com").unwrap().unwrap().0, "pia");
        n.set_ai_consent("api.example.com", false, "pia").unwrap();
        assert!(n.ai_consent("api.example.com").unwrap().is_none());
        let n_log: i64 = n
            .conn()
            .query_row(
                "SELECT count(*) FROM activity WHERE action = 'ai.consent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n_log, 4, "both kinds, granted and revoked");
    }

    #[test]
    fn earlier_versions_stay_retrievable() {
        let dir = tempfile::tempdir().unwrap();
        let side = dir.path().join("case.notes.db");
        // A sidecar from before the history: the tables come with the next open (additive).
        {
            let c = Connection::open(&side).unwrap();
            c.execute_batch("CREATE TABLE ai_runs (id INTEGER PRIMARY KEY, started_ms INTEGER NOT NULL, finished_ms INTEGER, status TEXT NOT NULL, author TEXT NOT NULL, settings TEXT NOT NULL, summary TEXT);")
                .unwrap();
            assert!(!history_present(&c, "main"));
        }
        let s = EnrichStore::open(&side).unwrap();
        let r1 = s.start_run("a", &json!({})).unwrap();
        s.put_transcript(&transcript("aa", "first text"), Some(r1))
            .unwrap();
        // The same row written again is not a new version.
        s.put_transcript(&transcript("aa", "first text"), Some(r1))
            .unwrap();
        assert!(
            transcript_history(s.conn(), "main", &["aa".into()])
                .unwrap()
                .is_empty()
        );
        // A re-run with another model replaces it; the first one stays with its provenance.
        let r2 = s.start_run("b", &json!({})).unwrap();
        let mut t2 = transcript("aa", "second text");
        t2.created_ms = 5;
        t2.provenance.model = "whisper-large".into();
        s.put_transcript(&t2, Some(r2)).unwrap();
        let t = transcripts_for(s.conn(), "main", &["aa".into()], None).unwrap();
        assert_eq!(t["aa"]["text"], "second text");
        let h = t["aa"]["history"].as_array().unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["text"], "first text");
        assert_eq!(h[0]["provenance"]["model"], "whisper-tiny");
        assert_eq!(h[0]["runId"], r1);
        assert_eq!(h[0]["replacedBy"], "rerun");

        // Translations: re-run and discarding both keep the earlier text.
        let tr = |text: &str, ms: i64| Translation {
            text_sha256: text_sha256("hola"),
            target: "de".into(),
            kind: "message".into(),
            status: "ok".into(),
            original: "hola".into(),
            translated: Some(text.into()),
            provenance: Provenance {
                engine: "llm".into(),
                model: "m".into(),
                ..Default::default()
            },
            created_ms: ms,
            ..Default::default()
        };
        s.put_translation(&tr("hallo", 1), Some(r1)).unwrap();
        s.put_translation(&tr("guten Tag", 2), Some(r2)).unwrap();
        s.put_refs(&[("k1".into(), "body".into(), text_sha256("hola"))])
            .unwrap();
        let r = translations_for_records(s.conn(), "main", &["k1".into()], "de").unwrap();
        assert_eq!(r["k1"]["body"]["translated"], "guten Tag");
        assert_eq!(r["k1"]["body"]["history"][0]["translated"], "hallo");
        assert_eq!(s.clear("all").unwrap(), 3);
        let h = translation_history(s.conn(), "main", &[text_sha256("hola")], "de").unwrap();
        let texts: Vec<&str> = h[&text_sha256("hola")]
            .iter()
            .map(|v| v["translated"].as_str().unwrap())
            .collect();
        assert_eq!(texts, vec!["guten Tag", "hallo"]);
        let h = transcript_history(s.conn(), "main", &["aa".into()]).unwrap();
        assert_eq!(h["aa"].len(), 2);
        assert_eq!(h["aa"][0]["replacedBy"], "clear");

        // Import: the history comes along; a differing current row of the source is kept as an
        // earlier version in the target.
        let side2 = dir.path().join("fall.notes.db");
        let s2 = EnrichStore::open(&side2).unwrap();
        let mut other = transcript("aa", "third text");
        other.created_ms = 9;
        s2.put_transcript(&other, None).unwrap();
        let src = dir.path().join("src.notes.db");
        let s3 = EnrichStore::open(&src).unwrap();
        s3.put_transcript(&t2, Some(r2)).unwrap();
        drop(s3);
        import(s2.conn(), &src, &HashMap::new(), &mut |_| {}).unwrap();
        import(s2.conn(), &side, &HashMap::new(), &mut |_| {}).unwrap();
        let t = transcripts_for(s2.conn(), "main", &["aa".into()], None).unwrap();
        assert_eq!(t["aa"]["text"], "third text");
        let texts: Vec<&str> = t["aa"]["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, vec!["second text", "first text"], "{t:#?}");
    }
}
