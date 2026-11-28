//! Verification sessions in the sidecar `case.notes.db` (ADR 0024). A session belongs to one
//! source of the case (`""` for an image, otherwise the name of the source of a merged case).

use super::format::{
    Check, Deviation, Device, Outcome, ResultEntry, Reviewer, SUBMISSION_FORMAT, Submission, Tool,
    check_app_version, check_os_version, now_utc, random_uuid,
};
use super::reviewer::ReviewerKey;
use crate::notes::{Notes, now_ms};
use crate::{CaseError, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS verification_sessions (
  id INTEGER PRIMARY KEY,
  uuid TEXT NOT NULL UNIQUE,
  source TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  finished_at INTEGER,
  platform TEXT,
  os_version TEXT,
  timezone TEXT,
  seed INTEGER NOT NULL,
  plan TEXT NOT NULL DEFAULT '[]',
  app_versions TEXT NOT NULL DEFAULT '{}',
  reason TEXT,
  submission TEXT
);
CREATE TABLE IF NOT EXISTS verification_results (
  session_id INTEGER NOT NULL REFERENCES verification_sessions(id) ON DELETE CASCADE,
  check_id TEXT NOT NULL,
  outcome TEXT NOT NULL,
  deviation TEXT,
  app_name TEXT,
  note TEXT,
  author TEXT NOT NULL,
  answered_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, check_id)
);
"#;

/// A planned check. `target`, `artifact_id`, `thread` and `hint` only serve for display in the
/// viewer and never get into a submission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedCheck {
    pub id: String,
    pub check: Check,
    pub description_id: Option<String>,
    pub description_version: Option<i64>,
    pub description_sha256: Option<String>,
    pub variant: Option<String>,
    /// App (package name) for the question about the app version.
    pub app: Option<String>,
    pub app_label: Option<String>,
    /// `r:<record_key>` or `t:<description>|<thread>`.
    pub target: Option<String>,
    pub artifact_id: Option<i64>,
    pub thread: Option<String>,
    #[serde(default)]
    pub hint: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Open,
    Done,
    NotPossible,
}

impl Status {
    fn parse(s: &str) -> Status {
        match s {
            "done" => Status::Done,
            "not_possible" => Status::NotPossible,
            _ => Status::Open,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub check_id: String,
    pub outcome: Outcome,
    pub deviation: Option<Deviation>,
    pub app_name: Option<String>,
    pub note: Option<String>,
    pub author: String,
    pub answered_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: i64,
    pub uuid: String,
    pub source: String,
    pub status: Status,
    pub author: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub platform: Option<String>,
    pub os_version: Option<String>,
    pub timezone: Option<String>,
    pub seed: i64,
    pub plan: Vec<PlannedCheck>,
    pub app_versions: BTreeMap<String, String>,
    pub reason: Option<String>,
    pub results: Vec<CheckResult>,
    /// Signed submission (JSON), once completed.
    pub submission: Option<String>,
}

impl Session {
    pub fn result(&self, check_id: &str) -> Option<&CheckResult> {
        self.results.iter().find(|r| r.check_id == check_id)
    }
}

/// New session: device, time zone and plan.
pub struct NewSession<'a> {
    pub source: &'a str,
    pub author: &'a str,
    pub platform: &'a str,
    pub os_version: &'a str,
    pub timezone: &'a str,
    pub seed: i64,
    pub plan: &'a [PlannedCheck],
}

fn bad(msg: impl Into<String>) -> CaseError {
    CaseError::Input(msg.into())
}

/// Random seed for the sample (positive, fits in SQLite and JavaScript).
pub fn random_seed() -> i64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    (u64::from_le_bytes(b) >> 11) as i64
}

impl Notes {
    pub fn verification_sessions(&self) -> Result<Vec<Session>> {
        let ids: Vec<i64> = {
            let mut st = self
                .conn()
                .prepare("SELECT id FROM verification_sessions ORDER BY id")?;
            st.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        ids.into_iter()
            .filter_map(|id| self.verification_session(id).transpose())
            .collect()
    }

    pub fn verification_session(&self, id: i64) -> Result<Option<Session>> {
        let row = self
            .conn()
            .query_row(
                "SELECT id, uuid, source, status, author, created_at, finished_at, platform, os_version,
                        timezone, seed, plan, app_versions, reason, submission
                 FROM verification_sessions WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, Option<String>>(9)?,
                        r.get::<_, i64>(10)?,
                        r.get::<_, String>(11)?,
                        r.get::<_, String>(12)?,
                        r.get::<_, Option<String>>(13)?,
                        r.get::<_, Option<String>>(14)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            id,
            uuid,
            source,
            status,
            author,
            created_at,
            finished_at,
            platform,
            os_version,
            timezone,
            seed,
            plan,
            app_versions,
            reason,
            submission,
        )) = row
        else {
            return Ok(None);
        };
        let mut st = self.conn().prepare(
            "SELECT check_id, outcome, deviation, app_name, note, author, answered_at
             FROM verification_results WHERE session_id = ?1 ORDER BY answered_at, check_id",
        )?;
        let results = st
            .query_map([id], |r| {
                Ok(CheckResult {
                    check_id: r.get(0)?,
                    outcome: Outcome::parse(&r.get::<_, String>(1)?)
                        .unwrap_or(Outcome::NotCheckable),
                    deviation: r
                        .get::<_, Option<String>>(2)?
                        .and_then(|d| Deviation::parse(&d)),
                    app_name: r.get(3)?,
                    note: r.get(4)?,
                    author: r.get(5)?,
                    answered_at: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(Session {
            id,
            uuid,
            source,
            status: Status::parse(&status),
            author,
            created_at,
            finished_at,
            platform,
            os_version,
            timezone,
            seed,
            plan: serde_json::from_str(&plan).unwrap_or_default(),
            app_versions: serde_json::from_str(&app_versions).unwrap_or_default(),
            reason,
            results,
            submission,
        }))
    }

    /// Starts a session. An open session of the same source is replaced.
    pub fn start_verification(&self, n: &NewSession) -> Result<Session> {
        if !crate::verification::format::PLATFORMS.contains(&n.platform) {
            return Err(bad("Platform unknown"));
        }
        check_os_version(n.os_version).map_err(|e| bad(e.to_string()))?;
        if n.timezone.is_empty() || n.timezone.len() > 64 {
            return Err(bad("Time zone missing"));
        }
        let plan = serde_json::to_string(n.plan).map_err(|e| bad(e.to_string()))?;
        self.conn().execute(
            "DELETE FROM verification_sessions WHERE source = ?1 AND status = 'open'",
            [n.source],
        )?;
        self.conn().execute(
            "INSERT INTO verification_sessions(uuid, source, status, author, created_at, platform,
               os_version, timezone, seed, plan)
             VALUES (?1, ?2, 'open', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                random_uuid(),
                n.source,
                n.author,
                now_ms(),
                n.platform,
                n.os_version.trim(),
                n.timezone,
                n.seed,
                plan
            ],
        )?;
        let id = self.conn().last_insert_rowid();
        self.log(
            n.author,
            "verification.start",
            None,
            Some(&format!("Source {:?}, {} checks", n.source, n.plan.len())),
        )?;
        self.verification_session(id)?
            .ok_or_else(|| bad("Session not found"))
    }

    /// Records that no verification is possible for this source.
    pub fn verification_not_possible(
        &self,
        source: &str,
        reason: &str,
        author: &str,
    ) -> Result<Session> {
        let reason = reason.trim();
        if reason.is_empty() || reason.chars().count() > 500 {
            return Err(bad("Reason missing or too long"));
        }
        self.conn().execute(
            "DELETE FROM verification_sessions WHERE source = ?1 AND status = 'open'",
            [source],
        )?;
        let now = now_ms();
        self.conn().execute(
            "INSERT INTO verification_sessions(uuid, source, status, author, created_at, finished_at, seed, reason)
             VALUES (?1, ?2, 'not_possible', ?3, ?4, ?4, 0, ?5)",
            params![random_uuid(), source, author, now, reason],
        )?;
        let id = self.conn().last_insert_rowid();
        self.log(author, "verification.not_possible", None, Some(reason))?;
        self.verification_session(id)?
            .ok_or_else(|| bad("Session not found"))
    }

    fn open_session(&self, id: i64) -> Result<Session> {
        let s = self
            .verification_session(id)?
            .ok_or_else(|| bad("Session not found"))?;
        if s.status != Status::Open {
            return Err(bad("Session is completed"));
        }
        Ok(s)
    }

    /// Answer to a planned check (or `None` = withdraw the answer).
    pub fn answer_verification(
        &self,
        id: i64,
        check_id: &str,
        answer: Option<(Outcome, Option<Deviation>, Option<&str>)>,
        author: &str,
    ) -> Result<()> {
        let s = self.open_session(id)?;
        let Some(c) = s.plan.iter().find(|c| c.id == check_id) else {
            return Err(bad("Check not in the plan"));
        };
        if c.check == Check::AppMissing {
            return Err(bad("Record missing apps via the app list"));
        }
        let Some((outcome, deviation, note)) = answer else {
            self.conn().execute(
                "DELETE FROM verification_results WHERE session_id = ?1 AND check_id = ?2",
                params![id, check_id],
            )?;
            return Ok(());
        };
        let deviation = match (outcome, deviation) {
            (Outcome::Deviation, None) => Some(Deviation::Other),
            (Outcome::Deviation, d) => d,
            _ => None,
        };
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        if note.is_some_and(|n| n.chars().count() > 2000) {
            return Err(bad("Note too long"));
        }
        self.conn().execute(
            "INSERT OR REPLACE INTO verification_results(session_id, check_id, outcome, deviation, note, author, answered_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, check_id, outcome.as_str(), deviation.map(|d| d.as_str()), note, author, now_ms()],
        )?;
        Ok(())
    }

    /// Replaces the list of apps that are present on the device but not decoded.
    pub fn set_missing_apps(&self, id: i64, apps: &[String], author: &str) -> Result<()> {
        self.open_session(id)?;
        let mut names: Vec<String> = vec![];
        for a in apps {
            let a = a.trim();
            if a.is_empty() {
                continue;
            }
            if a.chars().count() > 64 || a.chars().any(char::is_control) {
                return Err(bad("App name too long or invalid"));
            }
            if !names.iter().any(|n| n.eq_ignore_ascii_case(a)) {
                names.push(a.to_string());
            }
        }
        if names.len() > 20 {
            return Err(bad("At most 20 missing apps"));
        }
        self.conn().execute(
            "DELETE FROM verification_results WHERE session_id = ?1 AND check_id LIKE 'missing:%'",
            [id],
        )?;
        let now = now_ms();
        for (i, n) in names.iter().enumerate() {
            self.conn().execute(
                "INSERT INTO verification_results(session_id, check_id, outcome, deviation, app_name, author, answered_at)
                 VALUES (?1, ?2, 'deviation', 'missing', ?3, ?4, ?5)",
                params![id, format!("missing:{}", i + 1), n, author, now],
            )?;
        }
        Ok(())
    }

    /// App version, read off the device (empty = unknown).
    pub fn set_app_version(&self, id: i64, app: &str, version: &str) -> Result<()> {
        let s = self.open_session(id)?;
        let mut v = s.app_versions;
        let version = version.trim();
        if version.is_empty() {
            v.remove(app);
        } else {
            check_app_version(version).map_err(|e| bad(e.to_string()))?;
            if !s.plan.iter().any(|c| c.app.as_deref() == Some(app)) {
                return Err(bad("App not in the plan"));
            }
            v.insert(app.to_string(), version.to_string());
        }
        self.conn().execute(
            "UPDATE verification_sessions SET app_versions = ?2 WHERE id = ?1",
            params![
                id,
                serde_json::to_string(&v).map_err(|e| bad(e.to_string()))?
            ],
        )?;
        Ok(())
    }

    /// Cancels an open session (it is deleted).
    pub fn discard_verification(&self, id: i64) -> Result<()> {
        self.open_session(id)?;
        self.conn()
            .execute("DELETE FROM verification_sessions WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Completes the session and stores the signed submission.
    pub fn finish_verification(
        &self,
        id: i64,
        tool: Tool,
        reviewer: &ReviewerKey,
        author: &str,
    ) -> Result<(Session, Submission)> {
        let s = self.open_session(id)?;
        let sub = build_submission(&s, tool, reviewer)?;
        let json = sub.to_pretty();
        self.conn().execute(
            "UPDATE verification_sessions SET status = 'done', finished_at = ?2, submission = ?3 WHERE id = ?1",
            params![id, now_ms(), json],
        )?;
        let ok = sub
            .results
            .iter()
            .filter(|r| r.outcome == Outcome::Ok)
            .count();
        self.log(
            author,
            "verification.done",
            None,
            Some(&format!(
                "{ok}/{} OK, submission {}",
                sub.results.len(),
                sub.id
            )),
        )?;
        let s = self
            .verification_session(id)?
            .ok_or_else(|| bad("Session not found"))?;
        Ok((s, sub))
    }

    /// Reopens a completed session (e.g. to repeat it); the answers stay.
    pub fn reopen_verification(&self, id: i64) -> Result<()> {
        let s = self
            .verification_session(id)?
            .ok_or_else(|| bad("Session not found"))?;
        if s.status == Status::NotPossible {
            self.conn()
                .execute("DELETE FROM verification_sessions WHERE id = ?1", [id])?;
            return Ok(());
        }
        self.conn().execute(
            "UPDATE verification_sessions SET status = 'open', finished_at = NULL, submission = NULL WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }
}

/// Builds the submission from plan and answers and signs it. Unanswered checks are left out.
pub fn build_submission(s: &Session, tool: Tool, reviewer: &ReviewerKey) -> Result<Submission> {
    let (Some(platform), Some(os_version)) = (&s.platform, &s.os_version) else {
        return Err(bad("Device missing"));
    };
    let mut results = vec![];
    for c in &s.plan {
        let Some(r) = s.result(&c.id) else { continue };
        results.push(ResultEntry {
            check: c.check,
            description_id: c.description_id.clone(),
            description_version: c.description_version,
            description_sha256: c.description_sha256.clone(),
            variant: c.variant.clone(),
            app_version: c.app.as_ref().and_then(|a| s.app_versions.get(a)).cloned(),
            outcome: r.outcome,
            deviation: r.deviation,
            app_name: None,
        });
    }
    for r in s
        .results
        .iter()
        .filter(|r| r.check_id.starts_with("missing:"))
    {
        results.push(ResultEntry {
            check: Check::AppMissing,
            description_id: None,
            description_version: None,
            description_sha256: None,
            variant: None,
            app_version: None,
            outcome: Outcome::Deviation,
            deviation: Some(Deviation::Missing),
            app_name: r.app_name.clone(),
        });
    }
    if results.is_empty() {
        return Err(bad("No check answered"));
    }
    let mut sub = Submission {
        format: SUBMISSION_FORMAT.to_string(),
        id: s.uuid.clone(),
        created_at: now_utc(),
        tool,
        device: Device {
            platform: platform.clone(),
            os_version: os_version.clone(),
        },
        reviewer: Reviewer {
            alias: reviewer.alias.clone(),
            public_key: String::new(),
            identity: reviewer.identity.clone(),
        },
        results,
        signature: None,
    };
    sub.sign(&reviewer.key);
    sub.validate().map_err(|e| bad(e.to_string()))?;
    Ok(sub)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verification::format::Identity;

    fn plan() -> Vec<PlannedCheck> {
        let base = PlannedCheck {
            id: "c1".into(),
            check: Check::AppsComplete,
            description_id: None,
            description_version: None,
            description_sha256: None,
            variant: None,
            app: None,
            app_label: None,
            target: None,
            artifact_id: None,
            thread: None,
            hint: serde_json::Value::Null,
        };
        vec![
            base.clone(),
            PlannedCheck {
                id: "c2".into(),
                check: Check::Message,
                description_id: Some("ios/net.example.chat/messages".into()),
                description_version: Some(2),
                description_sha256: Some("b".repeat(64)),
                variant: None,
                app: Some("net.example.chat".into()),
                app_label: Some("Chat".into()),
                target: Some("r:abc".into()),
                artifact_id: Some(5),
                thread: Some("t:ios/net.example.chat/messages|42".into()),
                hint: serde_json::json!({"secret": "Hallo Welt"}),
            },
            PlannedCheck {
                id: "c3".into(),
                check: Check::Record,
                ..base
            },
        ]
    }

    #[test]
    fn session_lifecycle_and_submission_without_content() {
        let t = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&t.path().join("n.db")).expect("notes");
        let plan = plan();
        let s = n
            .start_verification(&NewSession {
                source: "",
                author: "erika",
                platform: "ios",
                os_version: "18.1",
                timezone: "Europe/Zurich",
                seed: 42,
                plan: &plan,
            })
            .expect("start");
        n.answer_verification(s.id, "c1", Some((Outcome::Ok, None, None)), "erika")
            .expect("c1");
        n.answer_verification(
            s.id,
            "c2",
            Some((
                Outcome::Deviation,
                Some(Deviation::Time),
                Some("eine Stunde daneben"),
            )),
            "erika",
        )
        .expect("c2");
        assert!(
            n.answer_verification(s.id, "zz", Some((Outcome::Ok, None, None)), "erika")
                .is_err()
        );
        n.set_missing_apps(
            s.id,
            &["Threema".into(), " threema ".into(), "".into()],
            "erika",
        )
        .expect("apps");
        n.set_app_version(s.id, "net.example.chat", "2.24.1")
            .expect("version");
        assert!(n.set_app_version(s.id, "other.app", "1").is_err());

        let t2 = tempfile::tempdir().expect("tmp");
        let rk = crate::verification::reviewer::save_reviewer(
            t2.path(),
            "lab-1",
            &Identity {
                name: "Erika".into(),
                organisation: String::new(),
                contact: String::new(),
            },
        )
        .expect("reviewer");
        let tool = Tool {
            version: "0.1.0".into(),
            catalog_commit: "c".into(),
            catalog_content_hash: "h".into(),
        };
        let (s, sub) = n
            .finish_verification(s.id, tool, &rk, "erika")
            .expect("finish");
        assert_eq!(s.status, Status::Done);
        // c3 unanswered, missing app once.
        assert_eq!(sub.results.len(), 3);
        assert_eq!(sub.results[1].app_version.as_deref(), Some("2.24.1"));
        assert_eq!(sub.results[2].app_name.as_deref(), Some("Threema"));
        let json = s.submission.expect("stored");
        assert!(!json.contains("Hallo Welt"));
        assert!(!json.contains("eine Stunde"));
        assert!(!json.contains("r:abc"));
        Submission::parse_verified(json.as_bytes()).expect("valid");
        assert!(
            n.answer_verification(s.id, "c3", Some((Outcome::Ok, None, None)), "erika")
                .is_err()
        );
        assert_eq!(n.verification_sessions().expect("list").len(), 1);
    }

    #[test]
    fn not_possible_is_recorded() {
        let t = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&t.path().join("n.db")).expect("notes");
        assert!(n.verification_not_possible("", " ", "erika").is_err());
        let s = n
            .verification_not_possible("", "Gerät zurückgegeben", "erika")
            .expect("np");
        assert_eq!(s.status, Status::NotPossible);
        n.reopen_verification(s.id).expect("reopen");
        assert!(n.verification_sessions().expect("list").is_empty());
    }
}
