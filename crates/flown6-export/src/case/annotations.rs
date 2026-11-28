//! Examiner annotations (tags and comments of the sidecar) as `uco-core:Annotation` objects in the
//! CASE export (`flowN6 export --format case --annotations`). Off by default: the evidence bundle
//! then carries no examiner opinion unless it is asked for (ADR 0005 addendum 2026-11-27).
//!
//! One `uco-core:Annotation` per annotated record: `uco-core:object` is the artifact,
//! `uco-core:tag` the names of the tags assigned to it, `uco-core:statement` its comments
//! (`<text> — <author>, <time> (tag <name>)`), `uco-core:objectCreatedTime` the earliest
//! assignment or comment. Annotations on threads (`t:` targets) have no single artifact and are
//! only counted.

use crate::Result;
use crate::time::format_iso;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// What the sidecar says about one record.
#[derive(Debug, Default, Clone)]
pub struct RecordAnnotation {
    /// Names of the assigned tags, sorted.
    pub tags: Vec<String>,
    /// Comments in the order they were written: (text, author, ms, tag name).
    pub comments: Vec<(String, String, i64, String)>,
    /// Earliest assignment or comment (ms since 1970, UTC).
    pub first_ms: Option<i64>,
}

/// Annotations of a sidecar by `record_key`.
#[derive(Debug, Default)]
pub struct Annotations {
    pub by_record: HashMap<String, RecordAnnotation>,
    /// Annotated targets that are not a single record (threads).
    pub other_targets: u64,
}

/// What an export with annotations wrote (`annotations` in the export report).
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationCount {
    /// `uco-core:Annotation` objects written (annotated records found in the case file).
    pub annotations: u64,
    pub tag_assignments: u64,
    pub comments: u64,
    /// Annotated records of the sidecar not in this case file, and annotations on threads: not
    /// exported.
    pub not_exported: u64,
}

/// The record's entry, `None` for a target that is not a record (counted in `other`).
fn slot<'a>(
    by_record: &'a mut HashMap<String, RecordAnnotation>,
    other: &mut BTreeSet<String>,
    target: String,
    ms: i64,
) -> Option<&'a mut RecordAnnotation> {
    let Some(key) = flown6_case::notes::record_key_of(&target) else {
        other.insert(target);
        return None;
    };
    let e = by_record.entry(key.to_string()).or_default();
    e.first_ms = Some(e.first_ms.map_or(ms, |f| f.min(ms)));
    Some(e)
}

impl Annotations {
    /// Reads the tags and comments of the sidecar `path` (read-only; a missing sidecar has none).
    pub fn load(path: &Path) -> Result<Annotations> {
        let mut a = Annotations::default();
        if !path.is_file() {
            return Ok(a);
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
        let has = |t: &str| -> Result<bool> {
            Ok(conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [t],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        };
        if !has("tags")? {
            return Ok(a);
        }
        let mut other = BTreeSet::new();
        if has("tag_links")? {
            let mut st = conn.prepare(
                "SELECT l.target, t.name, l.created_at FROM tag_links l JOIN tags t ON t.id = l.tag_id ORDER BY l.target, t.name",
            )?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (target, tag, ms) = row?;
                if let Some(e) = slot(&mut a.by_record, &mut other, target, ms)
                    && !e.tags.contains(&tag)
                {
                    e.tags.push(tag);
                }
            }
        }
        if has("notes")? {
            let mut st = conn.prepare(
                "SELECT n.target, n.text, n.author, n.created_at, coalesce(t.name, '') FROM notes n LEFT JOIN tags t ON t.id = n.tag_id ORDER BY n.target, n.created_at, n.id",
            )?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for row in rows {
                let (target, text, author, ms, tag) = row?;
                if let Some(e) = slot(&mut a.by_record, &mut other, target, ms) {
                    e.comments.push((text, author, ms, tag));
                }
            }
        }
        for e in a.by_record.values_mut() {
            e.tags.sort();
        }
        a.other_targets = other.len() as u64;
        Ok(a)
    }
}

/// `uco-core:statement` lines of a record's comments.
pub fn statements(a: &RecordAnnotation) -> Vec<String> {
    a.comments
        .iter()
        .map(|(text, author, ms, tag)| {
            let when = format_iso(ms.saturating_mul(1_000_000));
            if tag.is_empty() {
                format!("{text} — {author}, {when}")
            } else {
                format!("{text} — {author}, {when} (tag {tag})")
            }
        })
        .collect()
}
