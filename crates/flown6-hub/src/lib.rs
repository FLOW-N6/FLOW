//! Central DB of the verification on the device (ADR 0024).
//!
//! Accepts signed submissions `flown6-verification/1`, manages the reviewers (pending,
//! confirmed, revoked) and serves the coverage snapshot `flown6-coverage/1` plus a public
//! overview. Schema, values and signature are checked by the same code as in FLOW Explore
//! ([`flown6_case::verification::format`]).
//!
//! Only the operator knows the reviewers' identity (name, organisation, contact) and keys
//! (`flown6-hub reviewers list`). They appear in no public route and in no log.

pub mod diag;
pub mod web;

use flown6_case::verification::format::{Submission, now_utc, os_major};
use flown6_case::verification::{COVERAGE_FORMAT, Check, Coverage, CoverageEntry};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reviewers (
    public_key   TEXT PRIMARY KEY,
    alias        TEXT NOT NULL UNIQUE,
    name         TEXT NOT NULL,
    organisation TEXT NOT NULL,
    contact      TEXT NOT NULL,
    status       TEXT NOT NULL CHECK (status IN ('pending', 'confirmed', 'revoked')),
    first_seen   TEXT NOT NULL,
    last_seen    TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS submissions (
    id                   TEXT PRIMARY KEY,
    public_key           TEXT NOT NULL REFERENCES reviewers (public_key),
    received_at          TEXT NOT NULL,
    created_at           TEXT NOT NULL,
    platform             TEXT NOT NULL,
    os_version           TEXT NOT NULL,
    os_major             TEXT NOT NULL,
    tool_version         TEXT NOT NULL,
    catalog_commit       TEXT NOT NULL,
    catalog_content_hash TEXT NOT NULL,
    signature            TEXT NOT NULL,
    raw                  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS submissions_key ON submissions (public_key);
CREATE TABLE IF NOT EXISTS results (
    submission_id       TEXT NOT NULL REFERENCES submissions (id),
    idx                 INTEGER NOT NULL,
    check_kind          TEXT NOT NULL,
    description_id      TEXT,
    description_version INTEGER,
    description_sha256  TEXT,
    variant             TEXT,
    app_version         TEXT,
    outcome             TEXT NOT NULL,
    deviation           TEXT,
    app_name            TEXT,
    PRIMARY KEY (submission_id, idx)
);
CREATE INDEX IF NOT EXISTS results_description ON results (description_sha256);
-- Earlier versions of a submission that a reopened session replaced (append-only): the signed
-- original stays verifiable, so a replacement (e.g. a deviation turned into `ok`) is traceable.
CREATE TABLE IF NOT EXISTS superseded_submissions (
    id            TEXT NOT NULL,
    public_key    TEXT NOT NULL,
    received_at   TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    superseded_at TEXT NOT NULL,
    signature     TEXT NOT NULL,
    raw           TEXT NOT NULL,
    PRIMARY KEY (id, created_at)
);
PRAGMA user_version = 1;
"#;

/// Opens (and creates) the hub's database.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    init(&c)?;
    Ok(c)
}

/// In-memory database (tests).
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    let c = Connection::open_in_memory()?;
    init(&c)?;
    Ok(c)
}

fn init(c: &Connection) -> rusqlite::Result<()> {
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    // WAL for a file; in memory it stays `memory`.
    let _: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    c.execute_batch("PRAGMA foreign_keys = ON;")?;
    c.execute_batch(SCHEMA)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Confirmed,
    Revoked,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Confirmed => "confirmed",
            Status::Revoked => "revoked",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        match s {
            "pending" => Some(Status::Pending),
            "confirmed" => Some(Status::Confirmed),
            "revoked" => Some(Status::Revoked),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    #[error("{0}")]
    Validation(String),
    #[error(
        "The ID {0} is already stored with different content (different reviewer or not newer)"
    )]
    IdConflict(String),
    #[error("The alias `{0}` belongs to another reviewer")]
    AliasTaken(String),
    #[error("This reviewer's key is revoked")]
    Revoked,
    /// Limit for submissions of reviewers who are not confirmed yet ([`Limits`]).
    #[error("{0}")]
    PendingLimit(String),
    /// The sender's per-address rate limit is used up and the submission is not from a
    /// confirmed reviewer ([`Limits::confirmed_only`]).
    #[error("Too many submissions; please try again later")]
    RateLimited,
    #[error("Database: {0}")]
    Db(#[from] rusqlite::Error),
}

/// Accepted submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub id: String,
    pub alias: String,
    pub status: Status,
    /// `false`: the same submission already existed (idempotent) or was replaced.
    pub created: bool,
    /// An older version of the same ID from the same reviewer was replaced.
    pub replaced: bool,
}

fn reviewer_status(tx: &Connection, key: &str) -> rusqlite::Result<Option<(String, Status)>> {
    tx.query_row(
        "SELECT alias, status FROM reviewers WHERE public_key = ?1",
        [key],
        |r| {
            let s: String = r.get(1)?;
            Ok((r.get(0)?, Status::parse(&s).unwrap_or(Status::Pending)))
        },
    )
    .optional()
}

/// Limits for new submissions of reviewers who are not confirmed (yet): anyone can create a
/// key, so these are what an anonymous sender can fill the database with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// New submissions of unconfirmed reviewers are accepted at all (the caller's per-address
    /// quota, see [`web`]).
    pub allow_pending: bool,
    /// At most this many stored submissions of unconfirmed reviewers in total.
    pub max_pending_total: u64,
    /// The per-address rate limits of the sender are used up: only submissions signed by a
    /// confirmed reviewer are accepted (the signature proves who sent them, so a shared address
    /// such as a lab's NAT or another sender's flood does not lock them out).
    pub confirmed_only: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            allow_pending: true,
            max_pending_total: 10_000,
            confirmed_only: false,
        }
    }
}

/// Checks and stores a submission (size, schema, values, signature, reviewer rules).
pub fn submit(conn: &mut Connection, bytes: &[u8]) -> Result<Accepted, SubmitError> {
    submit_limited(conn, bytes, Limits::default())
}

/// [`submit`] with [`Limits`] for unconfirmed reviewers. Confirmed reviewers are never limited;
/// an unchanged resubmission (idempotent) is always answered.
pub fn submit_limited(
    conn: &mut Connection,
    bytes: &[u8],
    limits: Limits,
) -> Result<Accepted, SubmitError> {
    let s =
        Submission::parse_verified(bytes).map_err(|e| SubmitError::Validation(e.to_string()))?;
    let key = s.reviewer.public_key.clone();
    let signature = s.signature.clone().unwrap_or_default();
    // Write lock first: a read that later turns into a write fails at once (`SQLITE_BUSY`, without
    // waiting) if the operator's `reviewers confirm` commits in between.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let known = reviewer_status(&tx, &key)?;
    if matches!(known, Some((_, Status::Revoked))) {
        return Err(SubmitError::Revoked);
    }
    let confirmed = matches!(known, Some((_, Status::Confirmed)));
    if limits.confirmed_only && !confirmed {
        return Err(SubmitError::RateLimited);
    }
    let idempotent: bool = tx
        .query_row(
            "SELECT 1 FROM submissions WHERE id = ?1 AND public_key = ?2 AND signature = ?3",
            params![s.id, key, signature],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !confirmed && !idempotent {
        if !limits.allow_pending {
            return Err(SubmitError::PendingLimit(
                "Too many submissions of unconfirmed reviewers from this address; please try again later"
                    .into(),
            ));
        }
        let pending: i64 = tx.query_row(
            "SELECT COUNT(*) FROM submissions s JOIN reviewers r ON r.public_key = s.public_key
             WHERE r.status = 'pending'",
            [],
            |r| r.get(0),
        )?;
        if u64::try_from(pending).unwrap_or(0) >= limits.max_pending_total {
            return Err(SubmitError::PendingLimit(
                "The hub holds too many submissions of unconfirmed reviewers; please try again after the operator has reviewed them"
                    .into(),
            ));
        }
    }
    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT public_key, signature, created_at FROM submissions WHERE id = ?1",
            [&s.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let mut replaced = false;
    if let Some((k, sig, created_at)) = existing {
        // Ed25519 is deterministic: same key and same signature means same content.
        if k == key && sig == signature {
            let (alias, status) = known.unwrap_or((s.reviewer.alias.clone(), Status::Pending));
            return Ok(Accepted {
                id: s.id,
                alias,
                status,
                created: false,
                replaced: false,
            });
        }
        // Reopened and finished-again session: the same ID, the same reviewer, a newer
        // `created_at` (`YYYY-MM-DDTHH:MM:SSZ`, lexicographically comparable) replaces the old version.
        if k != key || s.created_at <= created_at {
            return Err(SubmitError::IdConflict(s.id));
        }
        // Keep the signed earlier version: results are append-only, a replacement is visible.
        tx.execute(
            "INSERT OR IGNORE INTO superseded_submissions (id, public_key, received_at, created_at,
             superseded_at, signature, raw)
             SELECT id, public_key, received_at, created_at, ?2, signature, raw
             FROM submissions WHERE id = ?1",
            params![s.id, now_utc()],
        )?;
        tx.execute("DELETE FROM results WHERE submission_id = ?1", [&s.id])?;
        tx.execute("DELETE FROM submissions WHERE id = ?1", [&s.id])?;
        replaced = true;
    }
    let owner: Option<String> = tx
        .query_row(
            "SELECT public_key FROM reviewers WHERE alias = ?1",
            [&s.reviewer.alias],
            |r| r.get(0),
        )
        .optional()?;
    if owner.is_some_and(|o| o != key) {
        return Err(SubmitError::AliasTaken(s.reviewer.alias));
    }
    let now = now_utc();
    let id = &s.reviewer.identity;
    let status = match known {
        Some((_, st)) => {
            tx.execute(
                "UPDATE reviewers SET alias = ?2, name = ?3, organisation = ?4, contact = ?5,
                 last_seen = ?6 WHERE public_key = ?1",
                params![
                    key,
                    s.reviewer.alias,
                    id.name.trim(),
                    id.organisation.trim(),
                    id.contact.trim(),
                    now
                ],
            )?;
            st
        }
        None => {
            tx.execute(
                "INSERT INTO reviewers (public_key, alias, name, organisation, contact, status,
                 first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?6)",
                params![
                    key,
                    s.reviewer.alias,
                    id.name.trim(),
                    id.organisation.trim(),
                    id.contact.trim(),
                    now
                ],
            )?;
            Status::Pending
        }
    };
    tx.execute(
        "INSERT INTO submissions (id, public_key, received_at, created_at, platform, os_version,
         os_major, tool_version, catalog_commit, catalog_content_hash, signature, raw)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            s.id,
            key,
            now,
            s.created_at,
            s.device.platform,
            s.device.os_version,
            os_major(&s.device.os_version),
            s.tool.version,
            s.tool.catalog_commit,
            s.tool.catalog_content_hash,
            signature,
            String::from_utf8_lossy(bytes),
        ],
    )?;
    {
        let mut ins = tx.prepare(
            "INSERT INTO results (submission_id, idx, check_kind, description_id,
             description_version, description_sha256, variant, app_version, outcome, deviation,
             app_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for (i, r) in s.results.iter().enumerate() {
            ins.execute(params![
                s.id,
                i as i64,
                r.check.as_str(),
                r.description_id,
                r.description_version,
                r.description_sha256,
                r.variant,
                r.app_version,
                r.outcome.as_str(),
                r.deviation.map(|d| d.as_str()),
                r.app_name.as_deref().map(str::trim),
            ])?;
        }
    }
    tx.commit()?;
    Ok(Accepted {
        id: s.id,
        alias: s.reviewer.alias,
        status,
        created: !replaced,
        replaced,
    })
}

/// An earlier, replaced version of a submission (operator only; `raw` is the signed original).
#[derive(Debug, Clone, Serialize)]
pub struct SupersededRow {
    pub created_at: String,
    pub received_at: String,
    pub superseded_at: String,
    pub raw: String,
}

/// Earlier versions of submission `id`, oldest first.
pub fn superseded(conn: &Connection, id: &str) -> rusqlite::Result<Vec<SupersededRow>> {
    let mut st = conn.prepare(
        "SELECT created_at, received_at, superseded_at, raw FROM superseded_submissions
         WHERE id = ?1 ORDER BY created_at",
    )?;
    st.query_map([id], |r| {
        Ok(SupersededRow {
            created_at: r.get(0)?,
            received_at: r.get(1)?,
            superseded_at: r.get(2)?,
            raw: r.get(3)?,
        })
    })?
    .collect()
}

/// Row of the reviewer list (operator only).
#[derive(Debug, Clone, Serialize)]
pub struct ReviewerRow {
    pub alias: String,
    pub status: Status,
    pub name: String,
    pub organisation: String,
    pub contact: String,
    pub public_key: String,
    pub first_seen: String,
    pub last_seen: String,
    pub submissions: u32,
}

pub fn reviewers(conn: &Connection) -> rusqlite::Result<Vec<ReviewerRow>> {
    let mut st = conn.prepare(
        "SELECT v.alias, v.status, v.name, v.organisation, v.contact, v.public_key, v.first_seen,
         v.last_seen, (SELECT COUNT(*) FROM submissions s WHERE s.public_key = v.public_key)
         FROM reviewers v ORDER BY v.status, v.alias",
    )?;
    st.query_map([], |r| {
        let s: String = r.get(1)?;
        Ok(ReviewerRow {
            alias: r.get(0)?,
            status: Status::parse(&s).unwrap_or(Status::Pending),
            name: r.get(2)?,
            organisation: r.get(3)?,
            contact: r.get(4)?,
            public_key: r.get(5)?,
            first_seen: r.get(6)?,
            last_seen: r.get(7)?,
            submissions: r.get(8)?,
        })
    })?
    .collect()
}

/// Sets the status of a reviewer, looked up by alias or public key.
/// Returns the alias; `None` if the reviewer does not exist.
pub fn set_status(
    conn: &Connection,
    who: &str,
    status: Status,
) -> rusqlite::Result<Option<String>> {
    let alias: Option<String> = conn
        .query_row(
            "SELECT alias FROM reviewers WHERE alias = ?1 OR public_key = ?1",
            [who],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(a) = &alias {
        conn.execute(
            "UPDATE reviewers SET status = ?2 WHERE alias = ?1",
            params![a, status.as_str()],
        )?;
    }
    Ok(alias)
}

/// A group of results of one reviewer (basis of snapshot and overview).
struct Group {
    description_id: String,
    description_sha256: String,
    variant: Option<String>,
    platform: String,
    os_major: String,
    check: Option<Check>,
    public_key: String,
    status: Status,
    alias: String,
    checks: u32,
    ok: u32,
    deviations: u32,
    not_checkable: u32,
    last_at: Option<String>,
}

/// Results with a description from confirmed and pending reviewers, grouped per key, check and
/// reviewer. Revoked reviewers are left out entirely.
fn groups(conn: &Connection) -> rusqlite::Result<Vec<Group>> {
    let mut st = conn.prepare(
        "SELECT r.description_id, r.description_sha256, r.variant, s.platform, s.os_major,
                r.check_kind, v.public_key, v.status, v.alias,
                COUNT(*), SUM(r.outcome = 'ok'), SUM(r.outcome = 'deviation'),
                SUM(r.outcome = 'not_checkable'), MAX(s.created_at)
         FROM results r
         JOIN submissions s ON s.id = r.submission_id
         JOIN reviewers v ON v.public_key = s.public_key
         WHERE v.status IN ('confirmed', 'pending')
           AND r.description_id IS NOT NULL AND r.description_sha256 IS NOT NULL
         GROUP BY r.description_id, r.description_sha256, r.variant, s.platform, s.os_major,
                  r.check_kind, v.public_key",
    )?;
    let rows = st.query_map([], |r| {
        let check: String = r.get(5)?;
        let status: String = r.get(7)?;
        Ok(Group {
            description_id: r.get(0)?,
            description_sha256: r.get(1)?,
            variant: r.get(2)?,
            platform: r.get(3)?,
            os_major: r.get(4)?,
            check: Check::parse(&check),
            public_key: r.get(6)?,
            status: Status::parse(&status).unwrap_or(Status::Pending),
            alias: r.get(8)?,
            checks: r.get(9)?,
            ok: r.get(10)?,
            deviations: r.get(11)?,
            not_checkable: r.get(12)?,
            last_at: r.get(13)?,
        })
    })?;
    let mut out = vec![];
    for g in rows {
        let g = g?;
        if g.check.is_some_and(Check::has_description) {
            out.push(g);
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Acc {
    confirmed: BTreeSet<String>,
    pending: BTreeSet<String>,
    aliases: BTreeSet<String>,
    checks: u32,
    ok: u32,
    deviations: u32,
    not_checkable: u32,
    last_at: Option<String>,
}

impl Acc {
    fn add(&mut self, g: &Group) {
        match g.status {
            Status::Confirmed => {
                self.confirmed.insert(g.public_key.clone());
                self.aliases.insert(g.alias.clone());
            }
            Status::Pending => {
                self.pending.insert(g.public_key.clone());
            }
            Status::Revoked => return,
        }
        self.checks += g.checks;
        self.ok += g.ok;
        self.deviations += g.deviations;
        self.not_checkable += g.not_checkable;
        if g.last_at > self.last_at {
            self.last_at = g.last_at.clone();
        }
    }
}

/// Coverage snapshot `flown6-coverage/1`. Key: hash of the description, variant, platform, major
/// version. `reviewers` counts distinct confirmed keys, `pending_reviewers` distinct pending
/// ones; checks count over both.
pub fn coverage(conn: &Connection) -> rusqlite::Result<Coverage> {
    type Key = (String, Option<String>, String, String, String);
    let mut acc: BTreeMap<Key, Acc> = BTreeMap::new();
    for g in groups(conn)? {
        let k = (
            g.description_sha256.clone(),
            g.variant.clone(),
            g.platform.clone(),
            g.os_major.clone(),
            g.description_id.clone(),
        );
        acc.entry(k).or_default().add(&g);
    }
    let entries = acc
        .into_iter()
        .map(
            |((sha, variant, platform, os_major, id), a)| CoverageEntry {
                description_id: id,
                description_sha256: sha,
                variant,
                platform,
                os_major,
                reviewers: a.confirmed.len() as u32,
                pending_reviewers: a.pending.len() as u32,
                checks: a.checks,
                ok: a.ok,
                deviations: a.deviations,
                last_at: a.last_at,
            },
        )
        .collect();
    Ok(Coverage {
        format: COVERAGE_FORMAT.into(),
        generated_at: now_utc(),
        entries,
    })
}

/// Public overview: only numbers and aliases of confirmed reviewers, never names, organisations,
/// contacts or keys.
#[derive(Debug, Clone, Serialize)]
pub struct Stats {
    pub generated_at: String,
    pub totals: Totals,
    pub descriptions: Vec<StatsEntry>,
    pub missing_apps: Vec<MissingApp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Totals {
    pub submissions: u32,
    pub confirmed_reviewers: u32,
    pub pending_reviewers: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatsEntry {
    pub description_id: String,
    pub platform: String,
    pub os_major: String,
    pub reviewers: u32,
    pub pending_reviewers: u32,
    /// Aliases of the confirmed reviewers.
    pub aliases: Vec<String>,
    pub checks: u32,
    pub ok: u32,
    pub deviations: u32,
    pub not_checkable: u32,
    pub last_at: Option<String>,
}

/// App that FLOW did not decode on devices (`app_missing`), with the number of distinct reviewers
/// who reported it.
#[derive(Debug, Clone, Serialize)]
pub struct MissingApp {
    pub app_name: String,
    pub reviewers: u32,
}

pub fn stats(conn: &Connection) -> rusqlite::Result<Stats> {
    type Key = (String, String, String);
    let mut acc: BTreeMap<Key, Acc> = BTreeMap::new();
    for g in groups(conn)? {
        let k = (
            g.description_id.clone(),
            g.platform.clone(),
            g.os_major.clone(),
        );
        acc.entry(k).or_default().add(&g);
    }
    let descriptions = acc
        .into_iter()
        .map(|((description_id, platform, os_major), a)| StatsEntry {
            description_id,
            platform,
            os_major,
            reviewers: a.confirmed.len() as u32,
            pending_reviewers: a.pending.len() as u32,
            aliases: a.aliases.into_iter().collect(),
            checks: a.checks,
            ok: a.ok,
            deviations: a.deviations,
            not_checkable: a.not_checkable,
            last_at: a.last_at,
        })
        .collect();

    // Missing apps: merge upper/lower case; the most frequent spelling is shown.
    let mut st = conn.prepare(
        "SELECT r.app_name, s.public_key
         FROM results r
         JOIN submissions s ON s.id = r.submission_id
         JOIN reviewers v ON v.public_key = s.public_key
         WHERE r.check_kind = 'app_missing' AND r.app_name IS NOT NULL
           AND v.status IN ('confirmed', 'pending')",
    )?;
    let mut apps: BTreeMap<String, (BTreeMap<String, u32>, BTreeSet<String>)> = BTreeMap::new();
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (name, key) = row?;
        let name = name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let e = apps.entry(name.to_lowercase()).or_default();
        *e.0.entry(name).or_default() += 1;
        e.1.insert(key);
    }
    let mut missing_apps: Vec<MissingApp> = apps
        .into_values()
        .map(|(spellings, keys)| MissingApp {
            app_name: spellings
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
                .map(|(n, _)| n)
                .unwrap_or_default(),
            reviewers: keys.len() as u32,
        })
        .collect();
    missing_apps.sort_by(|a, b| {
        b.reviewers
            .cmp(&a.reviewers)
            .then_with(|| a.app_name.to_lowercase().cmp(&b.app_name.to_lowercase()))
    });

    let totals = conn.query_row(
        "SELECT
           (SELECT COUNT(*) FROM submissions s JOIN reviewers v ON v.public_key = s.public_key
            WHERE v.status IN ('confirmed', 'pending')),
           (SELECT COUNT(*) FROM reviewers WHERE status = 'confirmed'),
           (SELECT COUNT(*) FROM reviewers WHERE status = 'pending')",
        [],
        |r| {
            Ok(Totals {
                submissions: r.get(0)?,
                confirmed_reviewers: r.get(1)?,
                pending_reviewers: r.get(2)?,
            })
        },
    )?;
    Ok(Stats {
        generated_at: now_utc(),
        totals,
        descriptions,
        missing_apps,
    })
}
