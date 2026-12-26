//! Storage interface of the viewer: one method per query of the read API and per change to
//! annotations (`docs/canonical-data-layer.md`, section 6).
//!
//! The handlers of these routes know only this interface ([`StoreRef`] is their state), not the
//! database behind it. The implementation is the SQLite case file with its sidecar
//! (`SqliteStore` in `store_sqlite.rs`); its queries stay exactly as they are tuned for SQLite. Another backend would be a second implementation of this trait, accepted by the
//! same comparison of answers that already checks the sql.js adapter of the HTML export
//! (`web/scripts/compare.mjs`).
//!
//! Rules of the interface:
//! - A method is one complete answer in the shape the API delivers (`serde_json::Value`, fields
//!   in camelCase). The wire shape is the contract; nothing database-specific crosses it.
//!   Records and media inside an answer are built as typed structs (`ArtifactRow`, `MediaRef`
//!   in `api/dto.rs`, ADR 0081) whose TypeScript form the frontend uses.
//! - Methods block. They are called through [`crate::api::with_store`], which runs them off the
//!   async runtime, with the time budget and cancellation of the request
//!   ([`crate::pool::current`]).
//! - Who acts is an argument (`actor`), never state of the store: one store serves everyone who
//!   has the case open.
//! - Arguments are already checked for form by the handler (lengths, required fields); what only
//!   the data can decide (unknown tag, unknown record) the store reports as an error.
//!
//! Not behind the interface: what is not a query with one answer. File contents, media and
//! exports are streamed; list matching, similarity, enrichment and verification run as jobs
//! that outlive a request; reports are files; the agent's query tool is SQL by nature. They
//! work on the case file directly ([`crate::api::router`]).

use crate::api::ApiResult;
use crate::query::Params;
use serde_json::Value as J;
use std::sync::Arc;

pub type StoreRef = Arc<dyn CaseStore>;

/// Result of setting or removing a tag on records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagChange {
    Done,
    /// The tag was set on or removed from the targets. `changed`: those whose assignment
    /// actually changed (for undo), `None` when all of them did (not worth echoing).
    Set {
        changed: Option<Vec<String>>,
    },
    /// Removing would delete comments that hang on the assignments (ADR 0046); nothing was
    /// changed. The caller asks and repeats with `delete_comments`.
    CommentsAttached {
        targets: i64,
        comments: i64,
    },
    /// Deleting the whole tag needs a confirmation that names what goes with it (annotate-09):
    /// `assignments` assignments, `comments` comments on `targets` targets. Nothing was changed.
    TagInUse {
        assignments: i64,
        targets: i64,
        comments: i64,
    },
}

/// Removal of a tag from targets or setting it (arguments of [`CaseStore::set_tag`]).
#[derive(Debug, Clone)]
pub struct TagAssignment {
    pub targets: Vec<String>,
    pub tag_id: i64,
    pub on: bool,
    pub delete_comments: bool,
    /// Also the other records of the targets' duplicate groups (ADR 0072).
    pub duplicates: bool,
}

pub trait CaseStore: Send + Sync + 'static {
    // ---------------------------------------------------------------- Navigation
    /// Case, sources, descriptions, counts; `actor` is shown as the author of new annotations.
    fn meta(&self, actor: &str) -> ApiResult<J>;
    /// [`CaseStore::meta`] serialized (the response of `/api/meta`).
    fn meta_bytes(&self, actor: &str) -> ApiResult<Vec<u8>> {
        serde_json::to_vec(&self.meta(actor)?).map_err(|e| {
            crate::api::ApiError(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        })
    }
    fn tree(&self, p: &Params) -> ApiResult<J>;

    // ---------------------------------------------------------------- Records
    fn artifacts(&self, p: &Params) -> ApiResult<J>;
    /// Records the list folds away under `p` ("each file once", duplicate groups):
    /// `{folded, total}`; `folded: null` when the store cannot tell.
    fn artifacts_folded(&self, _p: &Params) -> ApiResult<J> {
        Ok(serde_json::json!({ "folded": null }))
    }
    fn artifact_values(&self, p: &Params) -> ApiResult<J>;
    fn artifact_histogram(&self, p: &Params, buckets: i64) -> ApiResult<J>;
    fn artifact(&self, id: i64) -> ApiResult<J>;
    /// Raw data of the source row, where the detail delivers it deferred.
    fn artifact_raw(&self, id: i64) -> ApiResult<J>;
    fn artifact_duplicates(&self, id: i64, limit: i64) -> ApiResult<J>;
    /// Row of the record with this stable key (ADR 0012): what a link to a record carries,
    /// because row numbers change when the case is processed again.
    fn record_id(&self, key: &str) -> ApiResult<Option<i64>>;

    // ---------------------------------------------------------------- Conversations
    fn threads(&self, p: &Params) -> ApiResult<J>;
    fn thread(&self, description: &str, thread: &str) -> ApiResult<J>;
    fn thread_messages(&self, description: &str, thread: &str, p: &Params) -> ApiResult<J>;
    /// Attachments, paged by message with media (`offset`, `limit`), newest first.
    fn thread_attachments(&self, description: &str, thread: &str, p: &Params) -> ApiResult<J>;

    // ---------------------------------------------------------------- Map, timeline
    fn locations(&self, p: &Params) -> ApiResult<J>;
    /// Builds the relation facts of a selection in the background (G11); nothing where there
    /// is no relations cache.
    fn warm_relations(&self, _p: Params) -> ApiResult<()> {
        Ok(())
    }
    /// Position of a record in the list of the filters (`/api/artifacts/position`, G15);
    /// `{index: null}` where it cannot be told.
    fn position(&self, _p: &Params) -> ApiResult<J> {
        Ok(serde_json::json!({ "index": null }))
    }
    fn timeline(&self, p: &Params) -> ApiResult<J>;
    fn timeline_events(&self, p: &Params) -> ApiResult<J>;
    fn timeline_lanes(&self, p: &Params) -> ApiResult<J>;

    // ---------------------------------------------------------------- File system view
    /// One level of the directory tree or a flat list of files.
    fn files(&self, q: &crate::files::ListQuery) -> ApiResult<J>;
    /// All versions of a path (today, shadow copies, deleted; ADR 0064).
    fn file_versions(&self, path: &str) -> ApiResult<J>;
    /// Matching records per subfolder of `parent` under all other filters (ADR 0069).
    fn folder_counts(&self, p: &Params) -> ApiResult<J>;

    // ---------------------------------------------------------------- Relations
    /// Excerpt of the graph of people and identifiers for the selection `p`.
    fn relations(&self, p: &Params, r: &crate::relations::Request) -> ApiResult<J>;
    /// The records behind one connection, paginated.
    fn relation_evidence(&self, p: &Params, r: &crate::relations::Request) -> ApiResult<J>;
    /// Labels, notes, focus, merges and hidden items of the graph.
    fn relation_curation(&self) -> ApiResult<J>;
    /// One change of the curation (`op` in `change`); answers the curation afterwards.
    fn curate_relations(&self, actor: &str, change: &J) -> ApiResult<J>;

    // ---------------------------------------------------------------- Activity log
    fn activity(&self, limit: usize, before: Option<i64>) -> ApiResult<J>;
    /// Records that `actor` opened `target` ([`crate::audit`]); best effort, never fails the view.
    fn viewed(&self, actor: &str, action: &'static str, target: &str) {
        let _ = (actor, action, target);
    }

    // ---------------------------------------------------------------- Annotations
    //
    // Targets are `r:<record_key>` or `t:<description>|<thread>`; `a:<id>` of older clients is
    // accepted and stored as `r:` (ADR 0012).
    fn tags(&self) -> ApiResult<J>;
    fn create_tag(&self, actor: &str, name: &str, color: &str) -> ApiResult<J>;
    fn set_tag(&self, actor: &str, change: TagAssignment) -> ApiResult<TagChange>;
    /// Deletes the tag with its assignments. A tag still assigned (or with comments, ADR 0046)
    /// is only deleted with `confirmed`; otherwise nothing changes and the answer
    /// ([`TagChange::TagInUse`]) names the assignments and comments.
    fn delete_tag(&self, actor: &str, id: i64, confirmed: bool) -> ApiResult<TagChange>;
    /// Renames and/or recolours a tag (logged as `tag.rename` / `tag.recolor`); answers the tag.
    fn update_tag(
        &self,
        actor: &str,
        id: i64,
        name: Option<&str>,
        color: Option<&str>,
    ) -> ApiResult<J>;
    fn notes(&self, target: &str) -> ApiResult<J>;
    fn add_note(&self, actor: &str, target: &str, text: &str, tag_id: Option<i64>) -> ApiResult<J>;
    /// The same comment on several targets, in one transaction; answers `{added}`.
    fn add_notes(
        &self,
        actor: &str,
        targets: Vec<String>,
        text: &str,
        tag_id: Option<i64>,
    ) -> ApiResult<J>;
    fn delete_note(&self, actor: &str, id: i64) -> ApiResult<()>;
    fn bookmarks(&self) -> ApiResult<J>;
    fn set_bookmark(&self, actor: &str, target: &str, on: bool) -> ApiResult<()>;
}
