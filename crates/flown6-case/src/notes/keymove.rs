//! One-time move of annotations to the record keys of a re-processed case (ADR 0012 addendum
//! 2026-11-27).
//!
//! A `record_key` is the hash of description, path of the source file and `source_ref`. When an
//! engine version changes how a description references its rows (positional `row:<n>` became
//! `rowid:<n>` or `key:<value>`; the rowid of a 1:N join comes from the table of the `key: true`
//! column instead of the first table) or how a path is written (a further deleted file with the
//! same path keeps it and carries its discriminator in the state, `[deleted]/mft#81/…`; a real
//! folder `[deleted]` is written `[[deleted]]`), the
//! same record gets a different key in the re-processed case, and annotations on the old key
//! would be lost or, worse, land on a different record.
//!
//! The move is decided on the old case file, while it still exists (the run that replaces it, or
//! the rebuild of a case index), and never by guessing:
//!
//! 1. Every annotated key (tags, comments, bookmarks, list hits, text references of
//!    transcripts and translations, relation curation of contact entities, the items of bulk
//!    runs) is looked up in the old case: description, path, `source_ref` and content (`data`).
//! 2. The same key in the new case with the same description, path and content: unchanged.
//! 3. Otherwise the record with the same content among the new records of the same description
//!    and file (for an old duplicate deleted name also under its new path). Identical contents
//!    are paired in ID order, and only if both cases have the same number of them; a renamed
//!    path alone is matched by its unchanged `source_ref`.
//! 4. Whatever is not found unambiguously stays where it is and is reported: under its old key
//!    if that still exists in the new case ("kept": content changed, assumed the same record),
//!    otherwise as "unmatched" (also logged per key).
//!
//! Every moved key is logged in the activity log (`key.migrate`), duplicates that already exist
//! at the new key are dropped with a log entry naming them (`tag.migrate.drop`, …), as for the
//! conversion of `a:` targets. Applying happens in one transaction of the sidecar; the plan is
//! made first (both case files are only read), so a failed replacement of the case file changes
//! nothing. The plan is also kept in the sidecar (`meta`, [`PENDING`]) before the case file is
//! replaced: if the program ends between the replacement and the move, or if the new case index
//! only waits beside the open one, the move is made up for as soon as the new file is opened
//! ([`Notes::resume_key_moves`]). A marker in `meta` (`key_migration:<from>`) keeps the move from running twice for
//! the same old case file: its keys could otherwise be taken for keys of the old case again.

use super::{Notes, now_ms, record_key_of, record_target};
use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// What [`Notes::apply_key_moves`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct KeyMigration {
    /// Annotated keys looked at (found in the old case).
    pub checked: usize,
    /// Same key, same record in the new case.
    pub unchanged: usize,
    /// Moved to a new key.
    pub moved: usize,
    /// Not moved, the key still exists in the new case with a different content.
    pub kept: usize,
    /// Not found in the new case; the annotations stay on the old key.
    pub unmatched: usize,
    /// Assignments or bookmarks dropped because the same one already existed at the new key.
    pub dropped: usize,
    /// The move had run for this old case before (nothing done).
    pub already: bool,
}

/// Moves decided on the old and the new case file ([`plan_key_moves`]).
#[derive(Debug, Clone, Default)]
pub struct KeyPlan {
    /// Identifier of the old case file (SHA-256, or of a case index its state).
    pub from: String,
    /// Old key → (new key, how it was found).
    pub moves: BTreeMap<String, (String, &'static str)>,
    pub checked: usize,
    pub unchanged: usize,
    pub kept: Vec<String>,
    pub unmatched: Vec<String>,
    /// The move had run for this old case before.
    pub already: bool,
}

/// Key in `meta` of a plan decided but not applied yet (JSON, [`KeyPlan::to_json`]).
const PENDING: &str = "key_moves_pending";

/// Prefix in `meta`, followed by the [`case_state`] of the old case file: its annotations have
/// moved on to the keys of another one. A view that still shows the old one must not write any.
const MOVED_FROM: &str = "key_moved_from:";

impl KeyPlan {
    fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.kept.is_empty() && self.unmatched.is_empty()
    }

    fn to_json(&self, old_state: &str, new_state: &str) -> String {
        serde_json::json!({
            "from": self.from,
            "oldState": old_state,
            "newState": new_state,
            "moves": self.moves.iter().map(|(o, (n, how))| (o, n, how)).collect::<Vec<_>>(),
            "checked": self.checked,
            "unchanged": self.unchanged,
            "kept": self.kept,
            "unmatched": self.unmatched,
        })
        .to_string()
    }
}

/// A plan read back from the sidecar with the states of both case files.
struct Pending {
    plan: KeyPlan,
    old_state: String,
    new_state: String,
}

impl Pending {
    fn parse(text: &str) -> Option<Pending> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Stored {
            from: String,
            old_state: String,
            new_state: String,
            moves: Vec<(String, String, String)>,
            checked: usize,
            unchanged: usize,
            kept: Vec<String>,
            unmatched: Vec<String>,
        }
        let s: Stored = serde_json::from_str(text).ok()?;
        let how = |h: &str| if h == "path" { "path" } else { "content" };
        Some(Pending {
            plan: KeyPlan {
                from: s.from,
                moves: s
                    .moves
                    .into_iter()
                    .map(|(o, n, h)| (o, (n, how(&h))))
                    .collect(),
                checked: s.checked,
                unchanged: s.unchanged,
                kept: s.kept,
                unmatched: s.unmatched,
                already: false,
            },
            old_state: s.old_state,
            new_state: s.new_state,
        })
    }
}

/// Identifies the content of a case file or case index without hashing gigabytes: its meta data
/// (of a case index the exhibits with the SHA-256 of their case files; its other values change
/// without its records changing), the highest record and file number and the first and last record
/// key.
pub(crate) fn case_state(c: &Connection) -> String {
    let mut h = Sha256::new();
    let mut feed = |s: &str| {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    };
    if crate::meta(c, "fall").is_some() {
        let raw = crate::meta(c, "sources").unwrap_or_default();
        let list: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap_or_default();
        for s in &list {
            feed(s["prefix"].as_str().unwrap_or_default());
            feed(s["caseSha256"].as_str().unwrap_or_default());
        }
    } else if let Ok(mut st) = c.prepare("SELECT key || '=' || value FROM meta ORDER BY key")
        && let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0))
    {
        for v in rows.flatten() {
            feed(&v);
        }
    }
    for sql in [
        "SELECT coalesce(max(id), 0) || '' FROM artifacts",
        "SELECT coalesce(max(id), 0) || '' FROM source_files",
        "SELECT min(record_key) FROM artifacts",
        "SELECT max(record_key) FROM artifacts",
    ] {
        let v: Option<String> = c.query_row(sql, [], |r| r.get(0)).ok().flatten();
        feed(v.as_deref().unwrap_or("-"));
    }
    flown6_catalog::hex(&h.finalize())
}

/// Have the annotations of this sidecar moved on from the case file in `state`
/// ([`crate::fall::Fall::index_state`]) to the keys of another one? The value changes with every such move, so
/// a view compares it with the one from when it was opened.
pub fn keys_moved_from(sidecar: &std::path::Path, state: &str) -> Option<String> {
    let c =
        Connection::open_with_flags(sidecar, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    crate::untrusted_schema(&c).ok()?;
    c.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        [format!("{MOVED_FROM}{state}")],
        |r| r.get(0),
    )
    .optional()
    .ok()?
}

/// Is a move decided but not applied yet? Looks only, changes nothing in the sidecar.
pub(crate) fn has_pending(sidecar: &std::path::Path) -> bool {
    Connection::open_with_flags(sidecar, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| c.query_row("SELECT 1 FROM meta WHERE key = ?1", [PENDING], |_| Ok(())))
        .is_ok()
}

/// Prefix of a relation entity of a contact record (`kontakt:<record_key>`, relations).
const CONTACT: &str = "kontakt:";

/// Placeholder prefix during the move: moved values are renamed to it first, so that a chain or
/// a swap of keys (old key A becomes B while old B becomes C) never collides. Never a valid value.
const HOLD: &str = "~move:";

/// An annotated key to look for by content: key, its old record, does the key still exist in
/// the new case.
type Wanted = (String, Rec, bool);

/// One record of a case file as far as the move needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rec {
    description: String,
    path: String,
    source_ref: String,
    content: [u8; 16],
}

fn content_hash(data: rusqlite::types::ValueRef<'_>) -> [u8; 16] {
    let mut h = Sha256::new();
    match data {
        rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => h.update(t),
        rusqlite::types::ValueRef::Integer(i) => h.update(i.to_le_bytes()),
        rusqlite::types::ValueRef::Real(f) => h.update(f.to_le_bytes()),
        rusqlite::types::ValueRef::Null => {}
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize()[..16]);
    out
}

fn lookup(c: &Connection, key: &str) -> Result<Option<Rec>> {
    let mut st = c.prepare_cached(
        "SELECT a.description_id, s.path, a.source_ref, a.data FROM artifacts a \
         JOIN source_files s ON s.id = a.source_file_id WHERE a.record_key = ?1",
    )?;
    Ok(st
        .query_row([key], |r| {
            Ok(Rec {
                description: r.get(0)?,
                path: r.get(1)?,
                source_ref: r.get(2)?,
                content: content_hash(r.get_ref(3)?),
            })
        })
        .optional()?)
}

fn has_file(c: &Connection, path: &str) -> Result<bool> {
    Ok(
        c.prepare_cached("SELECT 1 FROM source_files WHERE path = ?1")?
            .exists([path])?,
    )
}

/// Records of one description in one file, in ID order: (key, `source_ref`, content).
fn records_of(
    c: &Connection,
    description: &str,
    path: &str,
) -> Result<Vec<(String, String, [u8; 16])>> {
    let Some(file): Option<i64> = c
        .query_row("SELECT id FROM source_files WHERE path = ?1", [path], |r| {
            r.get(0)
        })
        .optional()?
    else {
        return Ok(vec![]);
    };
    let mut st = c.prepare_cached(
        "SELECT record_key, source_ref, data FROM artifacts \
         WHERE description_id = ?1 AND source_file_id = ?2 ORDER BY id",
    )?;
    let rows = st.query_map(params![description, file], |r| {
        Ok((r.get(0)?, r.get(1)?, content_hash(r.get_ref(2)?)))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The path a run from 2026-11-27 on writes for a path that an older run gave a duplicate deleted
/// name with a discriminator suffix: `…/[deleted]/mft/d/a.txt.81` → `…/[deleted]/mft#81/d/a.txt`
/// (also `.83-41`, `.4711.2`; a stream after it stays after the name). The same rule as
/// `flown6_image::versions::reencode_legacy_dup` (checked against it in the engine's tests).
pub fn reencode_legacy_dup(path: &str) -> Option<String> {
    const DIR: &str = "[deleted]";
    let marked =
        |s: &str| s.len() > DIR.len() && s.starts_with(DIR) && s.as_bytes()[DIR.len()] == b'/';
    let at = if marked(path) {
        0
    } else {
        path.match_indices('/')
            .map(|(i, _)| i + 1)
            .find(|&i| marked(&path[i..]))?
    };
    let (state, rest) = path[at + DIR.len() + 1..].split_once('/')?;
    if state.contains('#') {
        return None;
    }
    let (dir, name) = match rest.rfind('/') {
        Some(i) => (&rest[..=i], &rest[i + 1..]),
        None => ("", rest),
    };
    let (base, stream) = match name.find(':') {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    let (head, last) = base.rsplit_once('.')?;
    let cut = if digits(last) {
        match head.rsplit_once('.') {
            Some((h2, prev)) if digits(prev) && !h2.is_empty() && h2.contains('.') => h2.len(),
            _ => head.len(),
        }
    } else {
        let (a, b) = last.split_once('-')?;
        if !(digits(a) && digits(b)) {
            return None;
        }
        head.len()
    };
    if cut == 0 {
        return None;
    }
    Some(format!(
        "{}{DIR}/{state}#{}/{dir}{}{stream}",
        &path[..at],
        &base[cut + 1..],
        &base[..cut]
    ))
}

/// The paths a run from 2026-12-26 on may write for a path of an older run with a real file or
/// folder called `[deleted]`: that name in one more pair of brackets, `[[deleted]]`, because
/// `[deleted]/<state>/` is the tree of deleted files. Each name `[deleted]` in the path may be
/// the real one: first all of them, then all but the first (a deleted file in such a folder).
/// The same rule as `flown6_image::versions::real_path` (checked against it in the engine's tests).
pub fn real_deleted_names(path: &str) -> Vec<String> {
    let reserved = |seg: &str| {
        let name = seg.split(':').next().unwrap_or_default();
        let inner = name.trim_start_matches('[');
        let open = name.len() - inner.len();
        let word = inner.trim_end_matches(']');
        (open > 0 && inner.len() - word.len() == open && word == "deleted").then_some(name.len())
    };
    let write = |keep: usize| {
        let mut seen = 0;
        let mut changed = false;
        let segs: Vec<String> = path
            .split('/')
            .map(|seg| match reserved(seg) {
                Some(n) => {
                    seen += 1;
                    if seen <= keep {
                        return seg.to_string();
                    }
                    changed = true;
                    format!("[{}]{}", &seg[..n], &seg[n..])
                }
                None => seg.to_string(),
            })
            .collect();
        changed.then(|| segs.join("/"))
    };
    [write(0), write(1)].into_iter().flatten().collect()
}

/// Decides the moves for all annotated keys of `notes` from the old case file `old` to the new
/// one `new` (both only read). `from`: identifier of the old case file for the run-once marker.
/// `only`: if given, only keys whose old record lies under one of these path prefixes are looked
/// at (a case index: the exhibits whose case file changed).
///
/// The plan is stored in the sidecar until it is applied. One stored earlier whose new case file
/// is `old` (the program ended before applying it) is applied first.
pub fn plan_key_moves(
    notes: &Notes,
    old: &Connection,
    new: &Connection,
    from: &str,
    only: Option<&[String]>,
) -> Result<KeyPlan> {
    notes.resume_key_moves(old)?;
    let mut plan = KeyPlan {
        from: from.to_string(),
        ..Default::default()
    };
    if notes.key_migration_done(from)? {
        plan.already = true;
        return Ok(plan);
    }
    let keys = notes.annotated_keys()?;
    // Keys to look for by content, per (description, path of the old record).
    let mut pending: BTreeMap<(String, String), Vec<Wanted>> = BTreeMap::new();
    for k in keys {
        let Some(o) = lookup(old, &k)? else {
            continue;
        };
        if let Some(prefixes) = only
            && !prefixes.iter().any(|p| o.path.starts_with(p.as_str()))
        {
            continue;
        }
        plan.checked += 1;
        let n = lookup(new, &k)?;
        if n.as_ref().is_some_and(|n| {
            n.description == o.description && n.path == o.path && n.content == o.content
        }) {
            plan.unchanged += 1;
            continue;
        }
        pending
            .entry((o.description.clone(), o.path.clone()))
            .or_default()
            .push((k, o, n.is_some()));
    }
    let mut taken: HashSet<String> = HashSet::new();
    for ((description, path), wanted) in pending {
        let olds = records_of(old, &description, &path)?;
        let mut renamed: Vec<String> = reencode_legacy_dup(&path).into_iter().collect();
        // Under its old path the new case may have a deleted file instead: then the old record
        // is taken for that one, never for the real folder.
        if !has_file(new, &path)? {
            renamed.extend(real_deleted_names(&path));
        }
        let mut news = records_of(new, &description, &path)?;
        let mut renamed_news = vec![];
        for p in &renamed {
            renamed_news.extend(records_of(new, &description, p)?);
        }
        news.extend(renamed_news.iter().cloned());
        let mut old_by: HashMap<[u8; 16], Vec<&str>> = HashMap::new();
        for (k, _, h) in &olds {
            old_by.entry(*h).or_default().push(k);
        }
        let mut new_by: HashMap<[u8; 16], Vec<&str>> = HashMap::new();
        for (k, _, h) in &news {
            new_by.entry(*h).or_default().push(k);
        }
        // Under the renamed path: by unchanged `source_ref` (the content may name the path).
        let mut by_ref: HashMap<&str, Vec<&str>> = HashMap::new();
        for (k, r, _) in &renamed_news {
            by_ref.entry(r.as_str()).or_default().push(k);
        }
        for (k, o, still) in wanted {
            let by_content = match (old_by.get(&o.content), new_by.get(&o.content)) {
                (Some(a), Some(b)) if a.len() == b.len() => a
                    .iter()
                    .position(|x| *x == k.as_str())
                    .map(|i| (b[i], "content")),
                _ => None,
            };
            let found = by_content.or_else(|| match by_ref.get(o.source_ref.as_str()) {
                Some(v) if v.len() == 1 => Some((v[0], "path")),
                _ => None,
            });
            match found {
                Some((n, _)) if n == k => plan.unchanged += 1,
                Some((n, how)) if taken.insert(n.to_string()) => {
                    plan.moves.insert(k, (n.to_string(), how));
                }
                _ if still => plan.kept.push(k),
                _ => plan.unmatched.push(k),
            }
        }
    }
    // For a single case file also without moves: the sidecar must be bound to the new one.
    if plan.is_empty() && !is_sha256(from) {
        notes.forget_pending()?;
    } else {
        notes.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            params![PENDING, plan.to_json(&case_state(old), &case_state(new))],
        )?;
    }
    Ok(plan)
}

/// Is this identifier the SHA-256 of a case file (and not the state of a case index)?
fn is_sha256(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Notes {
    fn pending(&self) -> Result<Option<Pending>> {
        let text: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [PENDING], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(text.as_deref().and_then(Pending::parse))
    }

    fn forget_pending(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM meta WHERE key = ?1", [PENDING])?;
        Ok(())
    }

    /// Makes up for a move that was decided but not applied, if `current` (the case file or index
    /// now in place) is the new one of that plan. `None` if nothing is open or it belongs to
    /// another case file (the new one is not in place yet).
    pub fn resume_key_moves(&self, current: &Connection) -> Result<Option<KeyMigration>> {
        let Some(p) = self.pending()? else {
            return Ok(None);
        };
        if case_state(current) != p.new_state || (p.old_state == p.new_state && !p.plan.is_empty())
        {
            return Ok(None);
        }
        let to = match current.path().filter(|_| is_sha256(&p.plan.from)) {
            Some(path) => crate::file_sha256(std::path::Path::new(path))?,
            None => format!("state:{}", p.new_state),
        };
        self.apply_key_moves(&p.plan, &to).map(Some)
    }

    /// [`Notes::resume_key_moves`] when a sidecar is opened, against the case file or case index
    /// next to it. Costs one lookup if nothing is open; an error leaves the plan for the next time.
    pub(super) fn resume_beside(&self) {
        let Ok(Some(_)) = self.pending() else {
            return;
        };
        let name = self.path.file_name().and_then(|n| n.to_str());
        let case = match name {
            Some(crate::fall::NOTES) => self.path.with_file_name(crate::fall::INDEX),
            Some(n) => match n.strip_suffix(".notes.db") {
                Some(stem) => self.path.with_file_name(format!("{stem}.db")),
                None => return,
            },
            None => return,
        };
        if case.is_file()
            && let Ok(c) = crate::open_read_only(&case)
        {
            let _ = self.resume_key_moves(&c);
        }
    }

    /// The old and new state of the plan still open, for deciding it anew.
    pub(crate) fn pending_states(&self) -> Result<Option<(String, String)>> {
        Ok(self.pending()?.map(|p| (p.old_state, p.new_state)))
    }

    /// Did the key move from the old case `from` run already?
    pub fn key_migration_done(&self, from: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM meta WHERE key = ?1",
                [format!("key_migration:{from}")],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// All record keys the sidecar refers to (with their `.<n>` suffix), sorted.
    pub fn annotated_keys(&self) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        let mut st = self.conn.prepare(
            "SELECT target FROM tag_links WHERE target LIKE 'r:%' \
             UNION SELECT target FROM notes WHERE target LIKE 'r:%' \
             UNION SELECT target FROM bookmarks WHERE target LIKE 'r:%'",
        )?;
        for t in st.query_map([], |r| r.get::<_, String>(0))? {
            if let Some(k) = record_key_of(&t?) {
                out.insert(k.to_string());
            }
        }
        let mut st = self.conn.prepare(
            "SELECT record_key FROM list_hits UNION SELECT record_key FROM ai_text_refs",
        )?;
        for k in st.query_map([], |r| r.get::<_, String>(0))? {
            let k = k?;
            if record_key_of(&record_target(&k)).is_some() {
                out.insert(k);
            }
        }
        let mut st = self.conn.prepare(
            "SELECT entity_id FROM relation_entities WHERE entity_id LIKE 'kontakt:%' \
             UNION SELECT member_id FROM relation_merges WHERE member_id LIKE 'kontakt:%' \
             UNION SELECT target_id FROM relation_merges WHERE target_id LIKE 'kontakt:%' \
             UNION SELECT a FROM relation_hidden_links WHERE a LIKE 'kontakt:%' \
             UNION SELECT b FROM relation_hidden_links WHERE b LIKE 'kontakt:%'",
        )?;
        for id in st.query_map([], |r| r.get::<_, String>(0))? {
            let id = id?;
            if let Some(k) = id.strip_prefix(CONTACT)
                && record_key_of(&record_target(k)).is_some()
            {
                out.insert(k.to_string());
            }
        }
        let mut st = self
            .conn
            .prepare("SELECT DISTINCT key FROM tag_run_items")?;
        for b in st.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
            if let Some(t) = super::runs::target_of(&b?)
                && let Some(k) = record_key_of(&t)
            {
                out.insert(k.to_string());
            }
        }
        Ok(out)
    }

    /// Applies a plan ([`plan_key_moves`]) in one transaction, logs every move and what stays,
    /// and marks the old case as done. `to`: identifier of the new case file. If both are single
    /// case files (SHA-256), the sidecar is bound to the new one in the same transaction.
    pub fn apply_key_moves(&self, plan: &KeyPlan, to: &str) -> Result<KeyMigration> {
        let mut out = KeyMigration {
            checked: plan.checked,
            unchanged: plan.unchanged,
            kept: plan.kept.len(),
            unmatched: plan.unmatched.len(),
            already: plan.already,
            ..Default::default()
        };
        // The write lock first: two programs opening the case at once must not both move (a key
        // could be the old one of another record).
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let rebind = |tx: rusqlite::Transaction<'_>| -> Result<()> {
            if is_sha256(&plan.from)
                && is_sha256(to)
                && self.bound_case().as_deref() == Some(&plan.from)
            {
                self.rebind(to)?;
            }
            self.forget_pending()?;
            Ok(tx.commit()?)
        };
        if plan.already || self.key_migration_done(&plan.from)? {
            out.already = true;
            rebind(tx)?;
            return Ok(out);
        }
        // Every key the same: nothing to move, nothing to log (the plan is the same next time).
        if plan.is_empty() {
            rebind(tx)?;
            return Ok(out);
        }
        let at = now_ms();
        if let Some((old_state, _)) = self.pending_states()? {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
                params![format!("{MOVED_FROM}{old_state}"), format!("{at} {to}")],
            )?;
        }
        let log = |action: &str, target: &str, detail: &str| -> Result<()> {
            tx.prepare_cached(
                "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, 'Migration', ?2, ?3, ?4)",
            )?
            .execute(params![at, action, target, detail])?;
            Ok(())
        };
        // 1. Everything that moves to its placeholder.
        for old in plan.moves.keys() {
            let (t, h) = (record_target(old), format!("{HOLD}{old}"));
            for table in ["tag_links", "bookmarks", "notes"] {
                tx.prepare_cached(&format!("UPDATE {table} SET target = ?2 WHERE target = ?1"))?
                    .execute(params![t, h])?;
            }
            for table in ["list_hits", "ai_text_refs"] {
                tx.prepare_cached(&format!(
                    "UPDATE {table} SET record_key = ?2 WHERE record_key = ?1"
                ))?
                .execute(params![old, h])?;
            }
            let (e, eh) = (format!("{CONTACT}{old}"), format!("{HOLD}{CONTACT}{old}"));
            for (table, col) in [
                ("relation_entities", "entity_id"),
                ("relation_merges", "member_id"),
                ("relation_merges", "target_id"),
                ("relation_hidden_links", "a"),
                ("relation_hidden_links", "b"),
            ] {
                tx.prepare_cached(&format!("UPDATE {table} SET {col} = ?2 WHERE {col} = ?1"))?
                    .execute(params![e, eh])?;
            }
        }
        // 2. From the placeholder to the new key. What already exists there stays once.
        for (old, (new, how)) in &plan.moves {
            let (h, t, nt) = (
                format!("{HOLD}{old}"),
                record_target(old),
                record_target(new),
            );
            tx.prepare_cached(
                "UPDATE OR IGNORE tag_links SET target = ?2, artifact_id = NULL WHERE target = ?1",
            )?
            .execute(params![h, nt])?;
            out.dropped += tx
                .prepare_cached(
                    "INSERT INTO activity(at, author, action, target, detail) \
                     SELECT ?1, 'Migration', 'tag.migrate.drop', ?2, \
                            'duplicate of ' || ?3 || ': [' || coalesce((SELECT name FROM tags WHERE id = l.tag_id), '?') \
                            || '] by ' || coalesce(l.author, '?') || ' at ' || l.created_at \
                     FROM tag_links l WHERE l.target = ?4 ORDER BY l.tag_id",
                )?
                .execute(params![at, t, nt, h])?;
            tx.prepare_cached("DELETE FROM tag_links WHERE target = ?1")?
                .execute([&h])?;
            tx.prepare_cached(
                "UPDATE OR IGNORE bookmarks SET target = ?2, artifact_id = NULL WHERE target = ?1",
            )?
            .execute(params![h, nt])?;
            out.dropped += tx
                .prepare_cached(
                    "INSERT INTO activity(at, author, action, target, detail) \
                     SELECT ?1, 'Migration', 'bookmark.migrate.drop', ?2, \
                            'duplicate of ' || ?3 || ': by ' || coalesce(b.author, '?') || ' at ' || b.created_at \
                     FROM bookmarks b WHERE b.target = ?4",
                )?
                .execute(params![at, t, nt, h])?;
            tx.prepare_cached("DELETE FROM bookmarks WHERE target = ?1")?
                .execute([&h])?;
            tx.prepare_cached(
                "UPDATE notes SET target = ?2, artifact_id = NULL WHERE target = ?1",
            )?
            .execute(params![h, nt])?;
            // The assignment of every comment must be at its target (ADR 0046).
            tx.prepare_cached(
                "INSERT OR IGNORE INTO tag_links(target, tag_id, author, created_at) \
                 SELECT target, tag_id, author, created_at FROM notes WHERE target = ?1 AND tag_id IS NOT NULL",
            )?
            .execute([&nt])?;
            tx.prepare_cached("UPDATE list_hits SET record_key = ?2 WHERE record_key = ?1")?
                .execute(params![h, new])?;
            // Text references point to a transcript or translation by content; a duplicate at
            // the new key names the same text.
            tx.prepare_cached(
                "UPDATE OR IGNORE ai_text_refs SET record_key = ?2 WHERE record_key = ?1",
            )?
            .execute(params![h, new])?;
            tx.prepare_cached("DELETE FROM ai_text_refs WHERE record_key = ?1")?
                .execute([&h])?;
            let (eh, en, eo) = (
                format!("{HOLD}{CONTACT}{old}"),
                format!("{CONTACT}{new}"),
                format!("{CONTACT}{old}"),
            );
            tx.prepare_cached(
                "UPDATE OR IGNORE relation_entities SET entity_id = ?2 WHERE entity_id = ?1",
            )?
            .execute(params![eh, en])?;
            out.dropped += tx
                .prepare_cached(
                    "INSERT INTO activity(at, author, action, target, detail) \
                     SELECT ?1, 'Migration', 'relation.migrate.drop', ?2, \
                            'duplicate of ' || ?3 || ': label ' || coalesce(e.label, '') || ', focus ' || coalesce(e.focus, '') \
                            || ', note ' || e.note || ' by ' || e.author \
                     FROM relation_entities e WHERE e.entity_id = ?4",
                )?
                .execute(params![at, eo, en, eh])?;
            tx.prepare_cached("DELETE FROM relation_entities WHERE entity_id = ?1")?
                .execute([&eh])?;
            tx.prepare_cached(
                "UPDATE OR IGNORE relation_merges SET member_id = ?2 WHERE member_id = ?1",
            )?
            .execute(params![eh, en])?;
            out.dropped += tx
                .prepare_cached(
                    "INSERT INTO activity(at, author, action, target, detail) \
                     SELECT ?1, 'Migration', 'relation.migrate.drop', ?2, \
                            'duplicate of ' || ?3 || ': merge into ' || coalesce(m.target_id, '(split)') || ' by ' || m.author \
                     FROM relation_merges m WHERE m.member_id = ?4",
                )?
                .execute(params![at, eo, en, eh])?;
            tx.prepare_cached("DELETE FROM relation_merges WHERE member_id = ?1")?
                .execute([&eh])?;
            tx.prepare_cached("UPDATE relation_merges SET target_id = ?2 WHERE target_id = ?1")?
                .execute(params![eh, en])?;
            for col in ["a", "b"] {
                tx.prepare_cached(&format!(
                    "UPDATE OR IGNORE relation_hidden_links SET {col} = ?2 WHERE {col} = ?1"
                ))?
                .execute(params![eh, en])?;
            }
            out.dropped += tx
                .prepare_cached(
                    "INSERT INTO activity(at, author, action, target, detail) \
                     SELECT ?1, 'Migration', 'relation.migrate.drop', ?2, \
                            'duplicate hidden link ' || replace(l.a, ?4, ?3) || ' – ' || replace(l.b, ?4, ?3) || ' by ' || l.author \
                     FROM relation_hidden_links l WHERE l.a = ?4 OR l.b = ?4",
                )?
                .execute(params![at, eo, en, eh])?;
            tx.prepare_cached("DELETE FROM relation_hidden_links WHERE a = ?1 OR b = ?1")?
                .execute([&eh])?;
            log("key.migrate", &t, &format!("{nt} ({how})"))?;
            out.moved += 1;
        }
        // Undo items of bulk runs: each row once, from its stored key.
        if !plan.moves.is_empty() {
            let items: Vec<(i64, i64, Vec<u8>)> = tx
                .prepare("SELECT run, seq, key FROM tag_run_items")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?;
            let mut upd =
                tx.prepare("UPDATE tag_run_items SET key = ?3 WHERE run = ?1 AND seq = ?2")?;
            for (run, seq, blob) in items {
                let moved = super::runs::target_of(&blob)
                    .as_deref()
                    .and_then(record_key_of)
                    .and_then(|k| plan.moves.get(k))
                    .and_then(|(n, _)| super::runs::key_blob(&record_target(n)));
                if let Some(b) = moved {
                    upd.execute(params![run, seq, b])?;
                }
            }
        }
        for k in &plan.unmatched {
            log(
                "key.migrate.unmatched",
                &record_target(k),
                "record not found in the re-processed case; annotations stay on this key",
            )?;
        }
        for k in &plan.kept {
            log(
                "key.migrate.kept",
                &record_target(k),
                "key still in the re-processed case with a different content; annotations stay",
            )?;
        }
        log(
            "key.migrate.summary",
            "",
            &format!(
                "record keys from {} to {to}: {} checked, {} unchanged, {} moved, {} kept, {} unmatched, {} duplicates dropped",
                plan.from,
                out.checked,
                out.unchanged,
                out.moved,
                out.kept,
                out.unmatched,
                out.dropped
            ),
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            params![format!("key_migration:{}", plan.from), to],
        )?;
        rebind(tx)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A case file with the columns the move reads: `(description, path, source_ref, data)`; the
    /// key as the writer computes it (`.<n>` for equal inputs).
    fn case(rows: &[(&str, &str, &str, &str)]) -> Connection {
        let c = Connection::open_in_memory().expect("db");
        c.execute_batch(
            "CREATE TABLE source_files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE);
             CREATE TABLE artifacts (id INTEGER PRIMARY KEY, description_id TEXT NOT NULL,
               source_file_id INTEGER NOT NULL, source_ref TEXT NOT NULL, data TEXT NOT NULL,
               record_key TEXT NOT NULL UNIQUE);",
        )
        .expect("schema");
        let mut seen: HashMap<String, u32> = HashMap::new();
        for (d, p, r, data) in rows {
            c.execute("INSERT OR IGNORE INTO source_files(path) VALUES (?1)", [p])
                .expect("file");
            let base = crate::record_key(d, p, r);
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            c.execute(
                "INSERT INTO artifacts(description_id, source_file_id, source_ref, data, record_key) \
                 VALUES (?1, (SELECT id FROM source_files WHERE path = ?2), ?3, ?4, ?5)",
                params![d, p, r, data, crate::record_key_nth(&base, *n)],
            )
            .expect("artifact");
        }
        c
    }

    fn key(c: &Connection, data: &str) -> String {
        c.query_row(
            "SELECT record_key FROM artifacts WHERE data = ?1",
            [data],
            |r| r.get(0),
        )
        .expect("key")
    }

    fn targets(n: &Notes, table: &str, col: &str) -> Vec<String> {
        n.conn
            .prepare(&format!("SELECT {col} FROM {table} ORDER BY 1"))
            .expect("q")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<std::result::Result<_, _>>()
            .expect("all")
    }

    const MSG: &str = "ios/com.apple.MobileSMS/messages";
    const CON: &str = "android/com.android.providers.contacts/contacts";
    const DB: &str = "private/var/mobile/Library/SMS/sms.db";
    const CDB: &str = "data/data/com.android.providers.contacts/databases/contacts2.db";

    /// Old engine: messages by position (`row:<n>`), contact data rows by the rowid of the
    /// contact (first table of the join, numbered `.2`). New engine: rowids of the messages and
    /// of the data rows. Annotations follow the records, a swap of keys does not collide, the
    /// unknown stays and is logged, and the move runs once.
    #[test]
    fn annotations_follow_their_records_to_the_new_keys() {
        let old = case(&[
            (MSG, DB, "row:0", r#"{"id":1,"text":"hi"}"#),
            (MSG, DB, "row:1", r#"{"id":2,"text":"second"}"#),
            (MSG, DB, "row:2", r#"{"id":3,"text":"third"}"#),
            (CON, CDB, "rowid:1", r#"{"id":2,"value":"+99912345601"}"#),
            (
                CON,
                CDB,
                "rowid:1",
                r#"{"id":3,"value":"quilla@example.org"}"#,
            ),
            (CON, CDB, "rowid:2", r#"{"id":4,"value":"other"}"#),
            (CON, CDB, "rowid:9", r#"{"id":9,"value":"gone"}"#),
        ]);
        // Message 2 deleted since; contact data rows by their own rowids. Old key of contact 2
        // (`rowid:2`) is now the phone number's key: a swap.
        let new = case(&[
            (MSG, DB, "rowid:1", r#"{"id":1,"text":"hi"}"#),
            (MSG, DB, "rowid:3", r#"{"id":3,"text":"third"}"#),
            (CON, CDB, "rowid:2", r#"{"id":2,"value":"+99912345601"}"#),
            (
                CON,
                CDB,
                "rowid:3",
                r#"{"id":3,"value":"quilla@example.org"}"#,
            ),
            (CON, CDB, "rowid:4", r#"{"id":4,"value":"other"}"#),
        ]);
        let (third, phone, mail, other, second, gone) = (
            key(&old, r#"{"id":3,"text":"third"}"#),
            key(&old, r#"{"id":2,"value":"+99912345601"}"#),
            key(&old, r#"{"id":3,"value":"quilla@example.org"}"#),
            key(&old, r#"{"id":4,"value":"other"}"#),
            key(&old, r#"{"id":2,"text":"second"}"#),
            key(&old, r#"{"id":9,"value":"gone"}"#),
        );
        assert_eq!(mail, format!("{phone}.2"));
        assert_eq!(other, key(&new, r#"{"id":2,"value":"+99912345601"}"#));
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "old").expect("notes");
        let tag = n.create_tag("relevant", "#e11", "ann").expect("tag");
        let both = n.create_tag("both", "#e11", "ann").expect("tag");
        for k in [&third, &phone, &mail, &other, &second, &gone] {
            n.set_tag(&[record_target(k)], tag.id, true, "ann")
                .expect("tag");
        }
        n.add_note_tagged(&record_target(&phone), "call back", "ann", Some(tag.id))
            .expect("note");
        n.set_bookmark(&record_target(&mail), true, "ann")
            .expect("bookmark");
        // The same tag on both the old and the new key of the email: kept once, logged.
        let new_mail = key(&new, r#"{"id":3,"value":"quilla@example.org"}"#);
        n.set_tag(&[record_target(&mail)], both.id, true, "ann")
            .expect("t");
        n.set_tag(&[record_target(&new_mail)], both.id, true, "bob")
            .expect("t");
        n.conn
            .execute_batch(&format!(
                "INSERT INTO relation_entities(entity_id, label, note, author, updated_at) VALUES ('kontakt:{phone}', 'Quilla mobile', '', 'ann', 0);
                 INSERT INTO relation_merges(member_id, target_id, author, created_at) VALUES ('kontakt:{other}', 'kontakt:{phone}', 'ann', 0);
                 INSERT INTO lists(id, name, kind, policy, format, author, created_at) VALUES (1, 'l', 'k', 'p', 'f', 'ann', 0);
                 INSERT INTO list_hits(list_id, record_key, value) VALUES (1, '{third}', 'x');"
            ))
            .expect("curation");

        let plan = plan_key_moves(&n, &old, &new, "old", None).expect("plan");
        let mut unmatched = plan.unmatched.clone();
        unmatched.sort();
        let mut want = vec![second.clone(), gone.clone()];
        want.sort();
        assert_eq!(unmatched, want);
        let m = n.apply_key_moves(&plan, "new").expect("apply");
        assert_eq!(
            (m.moved, m.unmatched, m.kept, m.unchanged),
            (4, 2, 0, 0),
            "{m:?}"
        );
        assert_eq!(m.dropped, 1);
        let k = |data: &str| record_target(&key(&new, data));
        let (n_third, n_phone, n_mail, n_other) = (
            k(r#"{"id":3,"text":"third"}"#),
            k(r#"{"id":2,"value":"+99912345601"}"#),
            k(r#"{"id":3,"value":"quilla@example.org"}"#),
            k(r#"{"id":4,"value":"other"}"#),
        );
        let tagged = n.targets_with_tags(&[tag.id]).expect("tagged");
        for t in [&n_third, &n_phone, &n_mail, &n_other] {
            assert!(tagged.contains(t), "{t} missing in {tagged:?}");
        }
        // Unmatched ones stay on their old keys.
        assert!(tagged.contains(&record_target(&second)) && tagged.contains(&record_target(&gone)));
        assert_eq!(n.notes(&n_phone).expect("notes")[0].text, "call back");
        assert_eq!(n.bookmarks().expect("bm"), std::slice::from_ref(&n_mail));
        assert_eq!(
            n.targets_with_tags(&[both.id]).expect("both"),
            std::slice::from_ref(&n_mail)
        );
        let strip = |t: &str| t.trim_start_matches("r:").to_string();
        assert_eq!(
            targets(&n, "relation_entities", "entity_id"),
            [format!("kontakt:{}", strip(&n_phone))]
        );
        assert_eq!(
            targets(&n, "relation_merges", "member_id || '>' || target_id"),
            [format!(
                "kontakt:{}>kontakt:{}",
                strip(&n_other),
                strip(&n_phone)
            )]
        );
        assert_eq!(targets(&n, "list_hits", "record_key"), [strip(&n_third)]);
        // Every move in the log, the unmatched too, plus the summary.
        let log = targets(&n, "activity", "action || ' ' || coalesce(target, '')");
        assert_eq!(
            log.iter().filter(|l| l.starts_with("key.migrate ")).count(),
            4
        );
        assert_eq!(
            log.iter()
                .filter(|l| l.starts_with("key.migrate.unmatched "))
                .count(),
            2
        );
        assert!(log.iter().any(|l| l.starts_with("key.migrate.summary")));
        assert!(log.iter().any(|l| l.starts_with("tag.migrate.drop ")));

        // Once only: a second plan for the same old case does nothing (its keys could be taken
        // for old ones again: the phone's new key is the old key of contact 4).
        let again = plan_key_moves(&n, &old, &new, "old", None).expect("plan");
        assert!(again.already && again.moves.is_empty());
        assert!(n.apply_key_moves(&again, "new").expect("apply").already);
        assert!(
            n.targets_with_tags(&[tag.id])
                .expect("t")
                .contains(&n_phone)
        );
    }

    /// Identical contents are paired in ID order when both cases have as many; a renamed
    /// duplicate deleted name is found under its new path by its unchanged `source_ref`; a key
    /// whose content changed stays (kept).
    #[test]
    fn equal_contents_renamed_paths_and_changed_contents() {
        const F: &str = "filesystem/timestamps";
        let old = case(&[
            (MSG, DB, "row:0", r#"{"text":"ok"}"#),
            (MSG, DB, "row:1", r#"{"text":"ok"}"#),
            (
                F,
                "[deleted]/mft/docs/twice.txt.81",
                "",
                r#"{"name":"twice.txt.81"}"#,
            ),
            (F, "docs/a.txt", "", r#"{"size":1}"#),
        ]);
        let new = case(&[
            (MSG, DB, "rowid:7", r#"{"text":"ok"}"#),
            (MSG, DB, "rowid:9", r#"{"text":"ok"}"#),
            (
                F,
                "[deleted]/mft#81/docs/twice.txt",
                "",
                r#"{"name":"twice.txt"}"#,
            ),
            (F, "docs/a.txt", "", r#"{"size":1,"new":true}"#),
        ]);
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "old").expect("notes");
        let tag = n.create_tag("t", "#e11", "ann").expect("tag");
        let olds: Vec<String> = old
            .prepare("SELECT record_key FROM artifacts ORDER BY id")
            .expect("q")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<std::result::Result<_, _>>()
            .expect("keys");
        n.set_tag(
            &olds.iter().map(|k| record_target(k)).collect::<Vec<_>>(),
            tag.id,
            true,
            "ann",
        )
        .expect("tag");
        let plan = plan_key_moves(&n, &old, &new, "old", None).expect("plan");
        let news: Vec<String> = new
            .prepare("SELECT record_key FROM artifacts ORDER BY id")
            .expect("q")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<std::result::Result<_, _>>()
            .expect("keys");
        assert_eq!(plan.moves[&olds[0]], (news[0].clone(), "content"));
        assert_eq!(plan.moves[&olds[1]], (news[1].clone(), "content"));
        assert_eq!(plan.moves[&olds[2]], (news[2].clone(), "path"));
        assert_eq!(plan.kept, [olds[3].clone()]);
        assert_eq!(olds[3], news[3]);
    }

    /// A real folder `[deleted]` is written `[[deleted]]` in the new case: the annotation follows,
    /// but never from a deleted file that is still under its old path.
    #[test]
    fn real_deleted_folder_keeps_its_annotations() {
        const F: &str = "filesystem/timestamps";
        let old = case(&[
            (F, "[deleted]/mft/live.txt", "", r#"{"path":"old"}"#),
            (F, "E1/d/[deleted]/x.txt", "", r#"{"path":"old2"}"#),
            (F, "[deleted]/mft/gone.txt", "", r#"{"size":1}"#),
        ]);
        let new = case(&[
            (F, "[[deleted]]/mft/live.txt", "", r#"{"path":"new"}"#),
            (F, "E1/d/[[deleted]]/x.txt", "", r#"{"path":"new2"}"#),
            (F, "[deleted]/mft/gone.txt", "", r#"{"size":2}"#),
            (F, "[[deleted]]/mft/gone.txt", "", r#"{"size":1}"#),
        ]);
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open(&dir.path().join("case.notes.db"), "old").expect("notes");
        let tag = n.create_tag("t", "#e11", "ann").expect("tag");
        let keys = |c: &Connection| -> Vec<String> {
            c.prepare("SELECT record_key FROM artifacts ORDER BY id")
                .expect("q")
                .query_map([], |r| r.get(0))
                .expect("rows")
                .collect::<std::result::Result<_, _>>()
                .expect("keys")
        };
        let (olds, news) = (keys(&old), keys(&new));
        let targets: Vec<String> = olds.iter().map(|k| record_target(k)).collect();
        n.set_tag(&targets, tag.id, true, "ann").expect("tag");
        let plan = plan_key_moves(&n, &old, &new, "old", None).expect("plan");
        assert_eq!(plan.moves.len(), 2, "{plan:?}");
        assert_eq!(plan.moves[&olds[0]], (news[0].clone(), "path"));
        assert_eq!(plan.moves[&olds[1]], (news[1].clone(), "path"));
        assert_eq!(plan.kept, [olds[2].clone()]);
    }

    #[test]
    fn reencodes_old_duplicate_names() {
        assert_eq!(
            reencode_legacy_dup("E1/[deleted]/mft/d/twice.txt.81:ads").as_deref(),
            Some("E1/[deleted]/mft#81/d/twice.txt:ads")
        );
        assert_eq!(
            reencode_legacy_dup("[deleted]/usn/r.txt.83-41").as_deref(),
            Some("[deleted]/usn#83-41/r.txt")
        );
        assert_eq!(
            reencode_legacy_dup("[deleted]/dirent/a.txt.4711.2").as_deref(),
            Some("[deleted]/dirent#4711.2/a.txt")
        );
        assert_eq!(reencode_legacy_dup("[deleted]/mft#81/a.txt.5"), None);
        assert_eq!(reencode_legacy_dup("docs/a.txt.81"), None);
        assert_eq!(reencode_legacy_dup("[deleted]/mft/.81"), None);
    }
}
