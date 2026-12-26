//! The SQLite case file with its sidecar as [`CaseStore`] ([`SqliteStore`]): every method takes a read-only
//! connection from the pool (or the sidecar for annotations) and runs the query functions of
//! [`crate::api`] unchanged.

use super::*;
use crate::store::{CaseStore, TagAssignment, TagChange};
use flown6_case::notes::{artifact_of, record_key_of, record_target, valid_target};

impl AppState {
    /// Runs `f` on a pooled read-only connection, tied to the cancellation of the request this
    /// thread works for ([`crate::pool::current`]).
    fn read<T>(&self, f: impl FnOnce(&Connection) -> ApiResult<T>) -> ApiResult<T> {
        let conn = self.pool.get().map_err(ApiError::internal)?;
        let cancel = crate::pool::current();
        let _armed = match &cancel {
            Some(c) => Some(c.arm(&conn).ok_or_else(|| {
                ApiError(StatusCode::SERVICE_UNAVAILABLE, "Query cancelled".into())
            })?),
            None => None,
        };
        let r = f(&conn);
        if let Err(e) = &r
            && e.1.starts_with(CORRUPT_PREFIX)
        {
            self.note_corruption(&e.1);
        }
        r
    }

    /// Reads from the sidecar ([`flown6_case::notes::read_shared`]): many people reading tags
    /// and comments do not queue behind each other or behind someone tagging.
    fn annotations<T>(&self, f: impl FnOnce(&Notes) -> ApiResult<T>) -> ApiResult<T> {
        flown6_case::notes::read_shared(&self.notes, f)
    }

    /// Writes annotations to the sidecar (never to the case file); afterwards ETags and the
    /// cached queries that read the sidecar are no longer valid ([`AppState::bump_annotations`]).
    fn annotate<T>(&self, f: impl FnOnce(&Notes) -> ApiResult<T>) -> ApiResult<T> {
        crate::api::unchanged(self)?;
        // The writer itself, never a read connection (those are read-only).
        let r = {
            let guard = self.notes.lock().unwrap_or_else(|e| e.into_inner());
            f(&guard)
        };
        self.bump_annotations();
        r
    }

    /// Rewrites targets `a:<id>` (row number, old clients) to `r:<record_key>` of this case file;
    /// all others stay as they are. Only stable targets end up in the sidecar (ADR 0012).
    fn normalize_targets(&self, targets: Vec<String>) -> ApiResult<Vec<String>> {
        if !targets.iter().any(|t| artifact_of(t).is_some()) {
            return Ok(targets);
        }
        self.read(|c| {
            targets
                .into_iter()
                .map(|t| match artifact_of(&t) {
                    Some(id) => c
                        .query_row(
                            "SELECT record_key FROM artifacts WHERE id = ?1",
                            [id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                        .map(|k| record_target(&k))
                        .ok_or_else(|| ApiError::bad("Invalid target")),
                    None => Ok(t),
                })
                .collect()
        })
    }

    fn normalize_target(&self, target: &str) -> ApiResult<String> {
        Ok(self
            .normalize_targets(vec![target.to_string()])?
            .pop()
            .unwrap_or_default())
    }

    /// Adds the other records of the duplicate groups of the record targets `r:<key>` (ADR 0072:
    /// a tag on a merged row applies to the whole group). Without duplicate groups unchanged.
    fn with_duplicates(&self, targets: Vec<String>) -> ApiResult<Vec<String>> {
        if !self.catalog.dup_groups {
            return Ok(targets);
        }
        self.read(|c| {
            let mut out = targets.clone();
            let mut seen: std::collections::HashSet<String> = targets.iter().cloned().collect();
            let mut stmt = c.prepare_cached(
                "SELECT m.record_key FROM artifacts a JOIN dup_groups g ON g.artifact_id = a.id \
                 JOIN dup_groups o ON o.rep = g.rep JOIN artifacts m ON m.id = o.artifact_id \
                 WHERE a.record_key = ?1 ORDER BY o.ord",
            )?;
            for t in &targets {
                let Some(key) = record_key_of(t) else {
                    continue;
                };
                let keys = stmt
                    .query_map([key], |r| r.get::<_, Option<String>>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                for k in keys.into_iter().flatten() {
                    let t = record_target(&k);
                    if seen.insert(t.clone()) {
                        out.push(t);
                    }
                }
            }
            Ok(out)
        })
    }
}

fn unknown_tag() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "Unknown tag".into())
}

fn is_unique_violation(e: &flown6_case::CaseError) -> bool {
    matches!(
        e,
        flown6_case::CaseError::Sql(rusqlite::Error::SqliteFailure(f, _))
            if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

/// The case file with its sidecar as storage of the viewer.
pub struct SqliteStore(pub AppRef);

impl SqliteStore {
    /// 400 for a malformed time filter ([`time_filter_ok`]).
    fn time_filter_ok(&self, p: &Params) -> ApiResult<()> {
        time_filter_ok(self, p)
    }
}

impl std::ops::Deref for SqliteStore {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.0
    }
}

impl CaseStore for SqliteStore {
    fn viewed(&self, actor: &str, action: &'static str, target: &str) {
        // `a:<id>` (row number) becomes the stable `r:<record_key>` (ADR 0012).
        let target = self
            .normalize_target(target)
            .unwrap_or_else(|_| target.to_string());
        crate::audit::viewed(&self.notes, actor, action, &target);
    }

    fn meta(&self, actor: &str) -> ApiResult<J> {
        self.read(|c| meta_json(c, self, actor))
    }

    fn meta_bytes(&self, actor: &str) -> ApiResult<Vec<u8>> {
        self.read(|c| meta_bytes(c, self, actor))
    }

    fn tree(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| tree_json(c, self, p))
    }

    fn artifacts(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| artifacts_page(c, self, p, 200))
    }

    fn artifacts_folded(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| folded_json(c, self, p))
    }

    fn artifact_values(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| values_json(c, self, p))
    }

    fn artifact_histogram(&self, p: &Params, buckets: i64) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| histogram_trimmed(c, self, p, buckets))
    }

    fn artifact(&self, id: i64) -> ApiResult<J> {
        self.read(|c| artifact_detail_json(c, self, id, Raw::IfOpen))
    }

    fn artifact_raw(&self, id: i64) -> ApiResult<J> {
        // Fall: open the exhibit's image first, without holding a database connection.
        if let Some(prefixed) = self.image.as_deref().and_then(|i| i.prefixed()) {
            let path: Option<String> = self.read(|c| {
                Ok(c.query_row(
                    "SELECT s.path FROM artifacts a JOIN source_files s ON s.id = a.source_file_id WHERE a.id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?)
            })?;
            if let Some(path) = path {
                prefixed.prepare(&path);
            }
        }
        self.read(|c| {
            let row = artifact_detail_json(c, self, id, Raw::Always)?;
            Ok(row["raw"].clone())
        })
    }

    fn artifact_duplicates(&self, id: i64, limit: i64) -> ApiResult<J> {
        self.read(|c| duplicates_json(c, self, id, limit))
    }

    fn record_id(&self, key: &str) -> ApiResult<Option<i64>> {
        let key = key.to_string();
        self.read(move |c| {
            Ok(c.query_row(
                "SELECT MIN(id) FROM artifacts WHERE record_key = ?1",
                [&key],
                |r| r.get::<_, Option<i64>>(0),
            )?)
        })
    }

    fn threads(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| threads_page(c, self, p))
    }

    fn thread(&self, description: &str, thread: &str) -> ApiResult<J> {
        self.read(|c| thread_one(c, self, description, thread))
    }

    fn thread_messages(&self, description: &str, thread: &str, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| thread_messages_json(c, self, description, thread, p))
    }

    fn thread_attachments(&self, description: &str, thread: &str, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| thread_attachments_json(c, self, description, thread, p))
    }

    fn position(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| artifact_position_json(c, self, p))
    }

    fn locations(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| locations_json(c, self, p))
    }

    fn timeline(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| timeline_json(c, self, p))
    }

    fn timeline_events(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| events_page(c, self, p))
    }

    fn timeline_lanes(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| lanes_json(c, self, p))
    }

    fn files(&self, q: &crate::files::ListQuery) -> ApiResult<J> {
        self.read(|c| crate::files::list_blocking(c, &self.0, q))
    }

    fn file_versions(&self, path: &str) -> ApiResult<J> {
        self.read(|c| crate::files::versions_blocking(c, &self.0, path))
    }

    fn folder_counts(&self, p: &Params) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| crate::folders::counts_blocking(c, &self.0, p))
    }

    fn warm_relations(&self, p: Params) -> ApiResult<()> {
        self.time_filter_ok(&p)?;
        crate::relations::warm(self, p);
        Ok(())
    }

    fn relations(&self, p: &Params, r: &crate::relations::Request) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| crate::relations::view_blocking(c, self, p, r))
    }

    fn relation_evidence(&self, p: &Params, r: &crate::relations::Request) -> ApiResult<J> {
        self.time_filter_ok(p)?;
        self.read(|c| crate::relations::evidence_blocking(c, self, p, r))
    }

    fn relation_curation(&self) -> ApiResult<J> {
        self.annotations(|n| Ok(json!(n.relation_curation()?)))
    }

    fn curate_relations(&self, actor: &str, change: &J) -> ApiResult<J> {
        self.annotate(|n| crate::relations::curate(n, actor, change))
    }

    fn activity(&self, limit: usize, before: Option<i64>) -> ApiResult<J> {
        self.annotations(|n| Ok(json!({ "activity": n.activity(limit, before)? })))
    }

    fn tags(&self) -> ApiResult<J> {
        self.annotations(|n| Ok(json!({ "tags": n.tags()? })))
    }

    fn create_tag(&self, actor: &str, name: &str, color: &str) -> ApiResult<J> {
        self.annotate(|n| {
            let tag = n.create_tag(name, color, actor).map_err(|e| {
                if is_unique_violation(&e) {
                    ApiError::bad("Tag already exists")
                } else {
                    ApiError::from(e)
                }
            })?;
            Ok(json!(tag))
        })
    }

    fn set_tag(&self, actor: &str, change: TagAssignment) -> ApiResult<TagChange> {
        let TagAssignment {
            targets,
            tag_id,
            on,
            delete_comments,
            duplicates,
        } = change;
        let mut targets = self.normalize_targets(targets)?;
        if duplicates {
            targets = self.with_duplicates(targets)?;
        }
        if targets.is_empty() || !targets.iter().all(|t| valid_target(t)) {
            return Err(ApiError::bad("Invalid target"));
        }
        self.annotate(|n| {
            if on && !n.tag_exists(tag_id)? {
                return Err(unknown_tag());
            }
            if !on && !delete_comments {
                let loss = n.comment_loss(&targets, tag_id)?;
                if loss.comments > 0 {
                    return Ok(TagChange::CommentsAttached {
                        targets: loss.targets,
                        comments: loss.comments,
                    });
                }
            }
            let changed = n.set_tag(&targets, tag_id, on, actor)?;
            Ok(TagChange::Set {
                changed: (changed.len() < targets.len()).then_some(changed),
            })
        })
    }

    fn delete_tag(&self, actor: &str, id: i64, confirmed: bool) -> ApiResult<TagChange> {
        self.annotate(|n| {
            if !n.tag_exists(id)? {
                return Err(unknown_tag());
            }
            if !confirmed {
                let loss = n.comment_loss_for_tag(id)?;
                let assignments = n.tag_assignments(id)?;
                if assignments > 0 || loss.comments > 0 {
                    return Ok(TagChange::TagInUse {
                        assignments,
                        targets: loss.targets,
                        comments: loss.comments,
                    });
                }
            }
            // Logs comments, assignments and the tag itself in the same transaction.
            n.delete_tag_by(actor, id)?;
            Ok(TagChange::Done)
        })
    }

    fn update_tag(
        &self,
        actor: &str,
        id: i64,
        name: Option<&str>,
        color: Option<&str>,
    ) -> ApiResult<J> {
        self.annotate(|n| {
            let Some(old) = n.tag_name(id)? else {
                return Err(unknown_tag());
            };
            if let Some(new) = name
                && new != old
            {
                // Bookmark and comment tag are found by their name (ADR 0046).
                if Notes::is_reserved_tag_name(&old) {
                    return Err(ApiError::bad("This tag cannot be renamed"));
                }
                if Notes::is_reserved_tag_name(new) {
                    return Err(ApiError::bad("Tag already exists"));
                }
            }
            match n.update_tag(id, name, color, actor) {
                Ok(Some(tag)) => Ok(json!(tag)),
                Ok(None) => Err(unknown_tag()),
                Err(e) if is_unique_violation(&e) => Err(ApiError::bad("Tag already exists")),
                Err(e) => Err(ApiError::from(e)),
            }
        })
    }

    fn notes(&self, target: &str) -> ApiResult<J> {
        let target = self.normalize_target(target)?;
        if !valid_target(&target) {
            return Err(ApiError::bad("Invalid target"));
        }
        self.annotations(|n| Ok(json!({ "notes": n.notes(&target)? })))
    }

    fn add_note(&self, actor: &str, target: &str, text: &str, tag_id: Option<i64>) -> ApiResult<J> {
        let target = self.normalize_target(target)?;
        if !valid_target(&target) {
            return Err(ApiError::bad("Target or text missing"));
        }
        self.annotate(|n| {
            if let Some(id) = tag_id
                && !n.tag_exists(id)?
            {
                return Err(unknown_tag());
            }
            Ok(json!(n.add_note_tagged(&target, text, actor, tag_id)?))
        })
    }

    fn add_notes(
        &self,
        actor: &str,
        targets: Vec<String>,
        text: &str,
        tag_id: Option<i64>,
    ) -> ApiResult<J> {
        let mut targets = self.normalize_targets(targets)?;
        targets.sort_unstable();
        targets.dedup();
        if targets.is_empty() || !targets.iter().all(|t| valid_target(t)) {
            return Err(ApiError::bad("Target or text missing"));
        }
        self.annotate(|n| {
            if let Some(id) = tag_id
                && !n.tag_exists(id)?
            {
                return Err(unknown_tag());
            }
            let added = n.add_note_to_many(&targets, text, actor, tag_id)?;
            Ok(json!({ "added": added }))
        })
    }

    fn delete_note(&self, actor: &str, id: i64) -> ApiResult<()> {
        self.annotate(|n| {
            n.delete_note_by(actor, id)?;
            Ok(())
        })
    }

    fn bookmarks(&self) -> ApiResult<J> {
        self.annotations(|n| Ok(json!({ "bookmarks": n.bookmarks()? })))
    }

    fn set_bookmark(&self, actor: &str, target: &str, on: bool) -> ApiResult<()> {
        let target = self.normalize_target(target)?;
        if !valid_target(&target) {
            return Err(ApiError::bad("Invalid target"));
        }
        self.annotate(|n| {
            n.set_bookmark(&target, on, actor)?;
            Ok(())
        })
    }
}
