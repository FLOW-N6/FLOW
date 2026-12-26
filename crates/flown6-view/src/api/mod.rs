//! JSON API of the viewer. Reads from the case file (with the `notes` sidecar attached),
//! writes exclusively through `flown6_case::notes::Notes` into `case.notes.db`.

use crate::assets;
use crate::catalog::{self, CaseCatalog, jpath};
use crate::query::{self, Opts, Params, Sql};
use crate::state::AppState;
use crate::store::{CaseStore, StoreRef, TagAssignment, TagChange};
use crate::{hooks, media, report, time};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use flown6_case::notes::Notes;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params_from_iter};
use serde::Deserialize;
use serde_json::{Map, Value as J, json};
use std::collections::HashMap;
use std::sync::Arc;

pub type AppRef = Arc<AppState>;

/// Who acts in this request: author of tags, comments and log entries.
///
/// A case state is shared by everyone who has the case open, so the author belongs to the
/// request, not to the state. Whoever authenticates the caller (case node, ADR 0034) puts an
/// `Actor` into the request's extensions; without one it is the user of this machine
/// ([`AppState::default_author`], [`default_actor`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor(pub String);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Actor {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &S,
    ) -> Result<Self, Self::Rejection> {
        // [`default_actor`] puts one into every request of a case that names nobody.
        Ok(parts
            .extensions
            .get::<Actor>()
            .cloned()
            .unwrap_or_else(|| Actor("Examiner".into())))
    }
}

/// Put into a request by whoever lets people in who do not sit at this machine's file system
/// (browser access, ADR 0079): arguments that name a path on this machine are refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoLocalPaths;

/// Put into a request that comes from a person signed in at the browser access: what is
/// personal (conversations with the agent) is then theirs alone unless they share it. At the
/// machine itself and in a case that was handed on, everything in the case is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Personal;

/// Whether the request may name paths on this machine.
#[derive(Clone, Copy, Debug)]
pub struct LocalPaths(pub bool);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for LocalPaths {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(LocalPaths(parts.extensions.get::<NoLocalPaths>().is_none()))
    }
}

/// Middleware: a request that names nobody acts as the user of this machine.
async fn default_actor(
    State(st): State<AppRef>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req.extensions().get::<Actor>().is_none() {
        req.extensions_mut()
            .insert(Actor(st.default_author.clone()));
    }
    // Who asks, for the fair share of the query places ([`crate::pool::admission`]).
    let user = req
        .extensions()
        .get::<Actor>()
        .map(|a| a.0.clone())
        .unwrap_or_default();
    REQUEST_USER.scope(user, next.run(req)).await
}

tokio::task_local! {
    /// Actor of the request this task serves ([`default_actor`]).
    static REQUEST_USER: String;
}

/// Actor of the request the current task serves, if it came through the case router.
pub(crate) fn request_user() -> Option<String> {
    REQUEST_USER.try_with(|u| u.clone()).ok()
}

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub fn bad(msg: &str) -> ApiError {
        ApiError(StatusCode::BAD_REQUEST, msg.to_string())
    }
    fn internal(msg: impl ToString) -> ApiError {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, msg.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // Error shape as in canonical-data-layer §6: the UI evaluates `code`.
        let code = match self.0 {
            StatusCode::BAD_REQUEST
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::UNSUPPORTED_MEDIA_TYPE => "validation_error",
            StatusCode::UNAUTHORIZED => "auth_required",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
            StatusCode::PAYLOAD_TOO_LARGE => "too_large",
            StatusCode::TOO_MANY_REQUESTS => "rate_limited",
            StatusCode::NOT_FOUND => "not_found",
            StatusCode::CONFLICT => "conflict",
            StatusCode::NOT_IMPLEMENTED => "not_supported",
            StatusCode::SERVICE_UNAVAILABLE => "timeout",
            s if s.is_server_error() => "internal_error",
            _ => "error",
        };
        if self.0.is_server_error() && self.0 != StatusCode::SERVICE_UNAVAILABLE {
            flown6_log::error!(
                crate::diag::codes::API_ERROR,
                status = flown6_log::tech(self.0.as_u16()),
                code = flown6_log::tech(code)
            );
        }
        let mut r = (self.0, Json(json!({ "error": self.1, "code": code }))).into_response();
        if self.0 == StatusCode::SERVICE_UNAVAILABLE {
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        r
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        // Diagnostic projection (code, result code) before the text becomes the user's message.
        if !matches!(e, rusqlite::Error::QueryReturnedNoRows) {
            flown6_log::report(flown6_log::Level::Warn, &e);
        }
        match e {
            rusqlite::Error::QueryReturnedNoRows => {
                ApiError(StatusCode::NOT_FOUND, "Not found".into())
            }
            rusqlite::Error::SqliteFailure(f, _)
                if f.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                ApiError(StatusCode::SERVICE_UNAVAILABLE, "Query cancelled".into())
            }
            rusqlite::Error::SqliteFailure(f, m)
                if matches!(
                    f.code,
                    rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
                ) =>
            {
                ApiError::internal(format!(
                    "{CORRUPT_PREFIX} ({})",
                    m.unwrap_or_else(|| f.to_string())
                ))
            }
            other => ApiError::internal(other),
        }
    }
}

/// Start of the message when a query hits a damaged page.
pub const CORRUPT_PREFIX: &str = "The case file is damaged at this location";

impl From<flown6_case::CaseError> for ApiError {
    fn from(e: flown6_case::CaseError) -> Self {
        flown6_log::report(flown6_log::Level::Warn, &e);
        ApiError::internal(e)
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// Time limit of a query; after it the query is cancelled (`503`, `code: timeout`).
const QUERY_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

/// Runs a query against the case file (read-only) in a blocking thread, on a connection from
/// the pool. If the future is dropped (client discarded the request) or the time limit runs
/// out, the query is cancelled via `sqlite3_interrupt`. Before it gets a thread the request
/// waits for a place ([`crate::pool::admission`]); that wait counts against the time limit.
pub async fn with_conn<T: Send + 'static>(
    st: &AppRef,
    f: impl FnOnce(&Connection) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let st = st.clone();
    let cancel = Arc::new(crate::pool::Cancel::default());
    let c2 = cancel.clone();
    let user = request_user();
    let run = async move {
        let admitted = crate::pool::admission()
            .admit(user.as_deref())
            .await
            .map_err(ApiError::internal)?;
        tokio::task::spawn_blocking(move || {
            // Held until the work ends, not only until the response is dropped.
            let _admitted = admitted;
            let conn = st.pool.get().map_err(ApiError::internal)?;
            let Some(_armed) = c2.arm(&conn) else {
                return Err(ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Query cancelled".into(),
                ));
            };
            // For split queries ([`crate::pool::Pool::scatter`]): the cancellation also reaches their helpers.
            let _current = crate::pool::enter(&c2);
            let r = f(&conn);
            if let Err(e) = &r
                && e.1.starts_with(CORRUPT_PREFIX)
            {
                st.note_corruption(&e.1);
            }
            r
        })
        .await
        .map_err(ApiError::internal)?
    };
    within_budget(QUERY_BUDGET, cancel, run).await
}

/// Runs a call against the storage interface ([`crate::store`]) in a blocking thread, with the
/// time budget and the admission of a query ([`with_conn`]). If the future is dropped (client
/// discarded the request) or the time limit runs out, the store's running query is cancelled
/// ([`crate::pool::current`]).
pub async fn with_store<T: Send + 'static>(
    store: &StoreRef,
    f: impl FnOnce(&dyn CaseStore) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let store = store.clone();
    let cancel = Arc::new(crate::pool::Cancel::default());
    let c2 = cancel.clone();
    let user = request_user();
    let run = async move {
        let admitted = crate::pool::admission()
            .admit(user.as_deref())
            .await
            .map_err(ApiError::internal)?;
        tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            let _current = crate::pool::enter(&c2);
            f(&*store)
        })
        .await
        .map_err(ApiError::internal)?
    };
    within_budget(QUERY_BUDGET, cancel, run).await
}

/// Waits at most `budget` for `task`. If the budget runs out or the future is dropped first,
/// the query is cancelled via `cancel`; only a finished query releases the guard.
async fn within_budget<T>(
    budget: std::time::Duration,
    cancel: Arc<crate::pool::Cancel>,
    task: impl std::future::Future<Output = ApiResult<T>>,
) -> ApiResult<T> {
    let guard = crate::pool::CancelOnDrop(Some(cancel));
    match tokio::time::timeout(budget, task).await {
        Ok(r) => {
            guard.done();
            r
        }
        // `guard` is dropped here and cancels the running query (`sqlite3_interrupt`); otherwise
        // it would keep running and hold its connection although nobody waits for it any more.
        Err(_) => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Query time limit exceeded".into(),
        )),
    }
}

/// Reads from the sidecar on one of its read connections ([`flown6_case::notes::read_shared`]),
/// so a long write (bulk tagging) does not hold up every reader of the case. Never write in
/// `f`: the read connections are `query_only`; writes go through [`with_notes_write`].
async fn with_notes<T: Send + 'static>(
    st: &AppRef,
    f: impl FnOnce(&Notes, &AppState) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let st = st.clone();
    tokio::task::spawn_blocking(move || flown6_case::notes::read_shared(&st.notes, |n| f(n, &st)))
        .await
        .map_err(ApiError::internal)?
}

/// Annotations are refused once another program has added or removed exhibits of the open case
/// folder or replaced its case index ([`AppState::case_changed`]): record keys and exhibit
/// identifiers of this view may mean something else on disk now. Reloading the case lifts it.
pub(crate) fn unchanged(st: &AppState) -> ApiResult<()> {
    match st.case_changed() {
        None => Ok(()),
        Some(why) => Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "The case was changed by another program ({why}). Reload it before adding or changing annotations."
            ),
        )),
    }
}

/// `GET /api/case-changed`: `{ "changed": reason }` once another program has changed the open
/// case folder ([`AppState::case_changed`]), `null` otherwise. Polled by the viewer, which then
/// asks to reload.
async fn case_changed(State(st): State<AppRef>, LocalPaths(local): LocalPaths) -> Json<J> {
    // The path stays on this machine (ADR 0079).
    let path = local.then(|| st.opened_path().display().to_string());
    let why = tokio::task::spawn_blocking(move || st.case_changed())
        .await
        .unwrap_or(None);
    Json(json!({ "changed": why, "path": path }))
}

/// Writes to the sidecar under its write lock, without invalidating caches: for settings that
/// are in no cached answer.
async fn with_notes_write<T: Send + 'static>(
    st: &AppRef,
    f: impl FnOnce(&Notes, &AppState) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let st = st.clone();
    tokio::task::spawn_blocking(move || {
        unchanged(&st)?;
        let guard = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard, &st)
    })
    .await
    .map_err(ApiError::internal)?
}

/// Writes to the sidecar (never to the case file); afterwards ETags and caches are no longer valid.
async fn with_notes_mut<T: Send + 'static>(
    st: &AppRef,
    f: impl FnOnce(&Notes, &AppState) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    let r = with_notes_write(st, f).await;
    st.bump_annotations();
    r
}

/// Routes of the read API and of annotations: they see only the storage interface
/// ([`crate::store::CaseStore`]), not the database behind it.
fn store_routes() -> Router<StoreRef> {
    Router::new()
        .route("/api/meta", get(meta))
        .route("/api/tree", get(tree))
        .route("/api/artifacts", get(artifacts))
        .route("/api/artifacts/histogram", get(histogram_handler))
        .route("/api/artifacts/values", get(column_values))
        .route("/api/artifacts/folded", get(artifacts_folded))
        .route("/api/artifacts/position", get(artifact_position))
        .route("/api/records/by-key", get(record_by_key))
        .route("/api/artifacts/{id}", get(artifact_detail))
        .route("/api/artifacts/{id}/raw", get(artifact_raw))
        .route("/api/artifacts/{id}/duplicates", get(artifact_duplicates))
        .route("/api/threads", get(threads))
        .route("/api/thread", get(thread_detail))
        .route("/api/thread/messages", get(thread_messages))
        .route("/api/thread/attachments", get(thread_attachments))
        .route("/api/locations", get(locations))
        .route("/api/timeline", get(timeline))
        .route("/api/timeline/events", get(timeline_events))
        .route("/api/timeline/lanes", get(timeline_lanes))
        .route("/api/tags", get(tags).post(post_tags))
        .route("/api/tags/{id}", delete(delete_tag).patch(patch_tag))
        .route("/api/notes", get(notes_list).post(add_note))
        .route("/api/notes/{id}", delete(delete_note))
        .route("/api/bookmarks", get(bookmarks).post(set_bookmark))
        .route(
            "/api/relations",
            get(crate::relations::relations).post(crate::relations::relations_post),
        )
        .route(
            "/api/relations/warm",
            axum::routing::post(crate::relations::warm_post),
        )
        .route(
            "/api/relations/evidence",
            axum::routing::post(crate::relations::evidence),
        )
        .route(
            "/api/relations/curation",
            get(crate::relations::curation_get).post(crate::relations::curation_post),
        )
        .route("/api/activity", get(activity))
        .merge(crate::files::store_routes())
        .merge(crate::folders::store_routes())
}

/// The read API and annotations on any implementation of the storage interface. For a case
/// file use [`router`]: it adds everything that still reads the case file directly.
pub fn store_router(store: StoreRef) -> Router {
    store_routes()
        .layer(axum::middleware::from_fn(catch_panic))
        .layer(axum::middleware::from_fn(crate::api_errors::json_errors))
        .with_state(store)
}

pub fn router(state: AppRef) -> Router {
    crate::assets::prewarm();
    let store: StoreRef = Arc::new(store_sqlite::SqliteStore(state.clone()));
    Router::new()
        .merge(store_routes().with_state(store))
        .route(
            "/api/artifacts/export.csv",
            get(artifacts_csv).post(artifacts_csv_form),
        )
        .route("/api/settings/unblur", get(get_unblur).post(set_unblur))
        .route("/api/reports", get(reports).post(create_report))
        .route("/api/reports/outline", get(report_outline))
        .route("/api/reports/{id}", delete(delete_report))
        .route("/api/reports/{id}/file", get(report_file))
        .route("/api/activity/grouped", get(activity_grouped))
        .route("/api/activity/runs/{id}", get(activity_of_run))
        .route("/api/activity/export.csv", get(activity_csv))
        .route("/api/case-changed", get(case_changed))
        .merge(annotate_query::routes())
        .merge(crate::lists_api::routes())
        .merge(crate::verification::routes())
        .merge(crate::verify_jobs::routes())
        .merge(crate::contrib_rounds::routes())
        .merge(crate::similarity_api::routes())
        .merge(crate::enrich_api::routes())
        .merge(crate::embed_api::routes())
        .merge(crate::files::routes())
        .merge(crate::map::routes())
        .merge(agent_routes())
        .route("/media/{sha256}", get(media::media))
        .route("/media/{sha256}/thumb", get(media::thumb))
        .route("/media/{sha256}/frame/{idx}", get(media::frame))
        .fallback(assets::static_asset)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::cache::etag,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            prepare_carved,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            default_actor,
        ))
        .layer(axum::middleware::from_fn(catch_panic))
        .layer(axum::middleware::from_fn(crate::api_errors::json_errors))
        .layer(axum::middleware::from_fn(crate::compress::gzip_remote))
        .layer(axum::middleware::from_fn(crate::activity::track))
        .with_state(state)
}

/// A panic in a handler (unexpected data) becomes a `500` error response; the server and the
/// other requests keep running.
pub async fn catch_panic(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    match CatchUnwind(Box::pin(next.run(req))).await {
        Ok(r) => r,
        // The panic hook recorded location and code (ADR 0090 §6.3); the message may contain
        // values of the evidence and goes neither to the log nor to the user interface.
        Err(_) => ApiError::internal(format!(
            "Internal error ({code}). Details are in the diagnostic report.",
            code = flown6_log::codes::PANIC.code
        ))
        .into_response(),
    }
}

struct CatchUnwind<F>(std::pin::Pin<Box<F>>);

impl<F: std::future::Future> std::future::Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn std::any::Any + Send>>;
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let inner = self.0.as_mut();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Ok(std::task::Poll::Ready(v)) => std::task::Poll::Ready(Ok(v)),
            Err(p) => std::task::Poll::Ready(Err(p)),
        }
    }
}

/// Agent search (ADR 0045): only in the FLOW Explore program.
#[cfg(feature = "viewer")]
fn agent_routes() -> Router<AppRef> {
    crate::agent::routes()
}
#[cfg(not(feature = "viewer"))]
fn agent_routes() -> Router<AppRef> {
    Router::new()
}

/// Before the first request with the "Carving" filter (`carved=…`, ADR 0028): determine the
/// layout and counters of the carved artifacts once ([`crate::carved`]). If that fails, or a
/// request carries the filter differently than in the URL, the filter falls back to
/// `source_ref`; the result is the same.
async fn prepare_carved(
    State(st): State<AppRef>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if st.derived.is_some()
        && req
            .uri()
            .query()
            .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("carved=")))
    {
        if st.catalog.carved.get().is_none() {
            let s2 = st.clone();
            let _ = with_conn(&st, move |c| {
                ensure_carved(c, &s2);
                Ok(())
            })
            .await;
        }
        verify_carved(&st);
    }
    next.run(req).await
}

/// Cross-check of the computed layout in the background, once per case
/// ([`crate::carved::CarvedIndex::verify`]). If it is rejected, responses and caches are no
/// longer valid (`bump`).
fn verify_carved(st: &AppRef) {
    let Some(Some(ix)) = st.catalog.carved.get() else {
        return;
    };
    if !ix.claim_verification() {
        return;
    }
    let weak = Arc::downgrade(st);
    let _ = std::thread::Builder::new()
        .name("carved-verify".into())
        .spawn(move || {
            let Some(st) = weak.upgrade() else { return };
            let Some(Some(ix)) = st.catalog.carved.get() else {
                return;
            };
            let ok = st
                .pool
                .connect()
                .map_err(|e| e.to_string())
                // If only this thread still holds the case, it has been closed: abort.
                .and_then(|c| {
                    ix.verify(&c, &|| Arc::strong_count(&st) <= 1)
                        .map_err(|e| e.to_string())
                });
            match ok {
                Ok(true) => {}
                Ok(false) => {
                    flown6_log::warn!(crate::diag::codes::CARVING_FILTER_FALLBACK);
                    st.bump();
                }
                Err(_) => flown6_log::warn!(crate::diag::codes::CARVING_CHECK_FAILED),
            }
        });
}

/// Computes [`crate::carved::CarvedIndex`] if not done yet.
pub fn ensure_carved(c: &Connection, st: &AppState) {
    let Some(d) = &st.derived else { return };
    if st.catalog.carved.get().is_some() {
        return;
    }
    // An error (e.g. a cancelled query) leaves the cell empty: next attempt later.
    if let Ok(ix) = crate::carved::CarvedIndex::load(c, d) {
        let _ = st.catalog.carved.set(ix);
    }
}

// ------------------------------------------------------------------ Helpers

pub fn cell(row: &Row, i: usize) -> J {
    match row.get_ref(i) {
        Ok(ValueRef::Null) | Err(_) => J::Null,
        Ok(ValueRef::Integer(v)) => json!(v),
        Ok(ValueRef::Real(v)) => json!(v),
        Ok(ValueRef::Text(t)) => json!(String::from_utf8_lossy(t)),
        Ok(ValueRef::Blob(b)) => json!({ "len": b.len() }),
    }
}

/// Text of a column, lossy: not UTF-8 → replacement characters, numbers as text, NULL/blob → None.
pub fn text_lossy(row: &Row, i: usize) -> Option<String> {
    match row.get_ref(i).ok()? {
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Integer(v) => Some(v.to_string()),
        ValueRef::Real(v) => Some(v.to_string()),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

/// Largest `data` column delivered as JSON; above that (broken source, bit error in a length)
/// a truncated text, so that a list does not fail on one row.
const MAX_DATA_BYTES: usize = 32 << 20;

/// `artifacts.data` as a JSON object, always: empty or NULL → `{}`; text that is not a JSON
/// object (damaged case file, too large) → `{"_raw": "<text>"}`, the same shape the frontend's
/// `normData` makes (web/src/adapter/json.ts), so every view can iterate over the fields.
pub fn data_json(data: String) -> J {
    let raw = |t: String| json!({ "_raw": t });
    if data.len() > MAX_DATA_BYTES {
        let mut end = MAX_DATA_BYTES;
        while !data.is_char_boundary(end) {
            end -= 1;
        }
        return raw(format!(
            "{} … [truncated, {} bytes]",
            &data[..end],
            data.len()
        ));
    }
    if data.is_empty() {
        return json!({});
    }
    match serde_json::from_str::<J>(&data) {
        Ok(J::Object(m)) => J::Object(m),
        Ok(J::Null) => json!({}),
        _ => raw(data),
    }
}

pub const FROM: &str = "artifacts a JOIN source_files s ON s.id = a.source_file_id";

/// Columns of an artifact. Annotations hang on the stable `record_key` (`r:<key>`, ADR 0012);
/// older case files provide it through the compatibility view of `flown6_case::open_read_only`.
pub const ARTIFACT_COLS: &str = "a.id, a.description_id, a.source_file_id, a.source_ref, a.ts / 1000000, CAST(a.ts AS TEXT), a.data, a.error, s.path, s.sha256, \
  (SELECT group_concat(tl.tag_id) FROM notes.tag_links tl WHERE tl.target = 'r:' || a.record_key), \
  (SELECT count(*) FROM notes.notes nt WHERE nt.target = 'r:' || a.record_key), \
  ('r:' || a.record_key) IN (SELECT l.target FROM notes.tag_links l JOIN notes.tags tg ON tg.id = l.tag_id WHERE tg.name = 'Lesezeichen'), \
  a.record_key, a.time_raw, \
  (SELECT group_concat(DISTINCT lh.list_id) FROM notes.list_hits lh WHERE lh.record_key = a.record_key)";

/// Columns of `ARTIFACT_COLS` from index `o` as JSON, in the shape of [`ArtifactRow`].
pub fn artifact_json(r: &Row, o: usize) -> rusqlite::Result<J> {
    Ok(serde_json::to_value(artifact_row(r, o)).unwrap_or(J::Null))
}

/// Columns of `ARTIFACT_COLS` from index `o` as [`ArtifactRow`].
pub fn artifact_row(r: &Row, o: usize) -> ArtifactRow {
    // Hardening: text lossy (not UTF-8, wrong type, NULL), JSON errors as text.
    let text = |i: usize| text_lossy(r, o + i).unwrap_or_default();
    let source_ref = text(3);
    ArtifactRow {
        id: int_lossy(r, o),
        description_id: text(1),
        source_file_id: int_lossy(r, o + 2),
        deleted: flown6_case::is_deleted(&source_ref),
        source_ref,
        ts: opt_int_lossy(r, o + 4),
        ts_ns: text_lossy(r, o + 5),
        data: data_json(text(6)),
        error: text_lossy(r, o + 7),
        path: text(8),
        source_sha256: text(9),
        tags: id_list_sorted(text_lossy(r, o + 10)),
        comments: int_lossy(r, o + 11),
        bookmarked: r.get::<_, i64>(o + 12).unwrap_or(0) == 1,
        record_key: text(13),
        time_raw: text_lossy(r, o + 14).and_then(|t| serde_json::from_str::<J>(&t).ok()),
        lists: id_list_sorted(text_lossy(r, o + 15)),
        media: Vec::new(),
        duplicate_count: None,
        raw_values: None,
        origin: None,
        local_times: None,
        ts_field: None,
    }
}

fn load<T>(
    conn: &Connection,
    sql: &str,
    values: &[Value],
    f: impl Fn(&Row) -> rusqlite::Result<T>,
) -> ApiResult<Vec<T>> {
    let mut st = conn.prepare(sql)?;
    let rows = st.query_map(params_from_iter(values.iter()), |r| f(r))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn count(conn: &Connection, sql: &str, values: &[Value]) -> ApiResult<i64> {
    Ok(conn.query_row(sql, params_from_iter(values.iter()), |r| r.get(0))?)
}

/// Count through the cache: paging in the same list counts only once, and identical counts
/// asked for at the same time (several users, several panels of one view) run once.
fn cached_count(c: &Connection, st: &AppState, sql: &str, values: &[Value]) -> ApiResult<i64> {
    let key = st.cache_key(sql, values);
    let v = st.cache.get_or_compute(&key, &request_cancelled, || {
        Ok::<_, ApiError>(json!(count(c, sql, values)?))
    })?;
    v.as_i64()
        .ok_or_else(|| ApiError::internal("cached count is not a number"))
}

/// Like [`load`], through the cache (and computed once for concurrent identical requests).
fn cached_rows(
    c: &Connection,
    st: &AppState,
    sql: &str,
    values: &[Value],
    f: impl Fn(&Row) -> rusqlite::Result<J>,
) -> ApiResult<Vec<J>> {
    let key = st.cache_key(sql, values);
    match st.cache.get_or_compute(&key, &request_cancelled, || {
        Ok::<_, ApiError>(J::Array(load(c, sql, values, &f)?))
    })? {
        J::Array(rows) => Ok(rows),
        _ => Ok(load(c, sql, values, f)?),
    }
}

/// Revision for a cache key built from request parameters instead of SQL: the full one if the
/// filters of `p` read the sidecar (tags, comments, bookmarks, lists, AI results), otherwise
/// the data revision ([`AppState::rev_for`]).
pub(crate) fn params_revision(st: &AppState, p: &Params) -> u64 {
    if reads_sidecar(st, p) {
        st.revision()
    } else {
        st.data_revision()
    }
}

/// Runs the work of a job thread; a panic becomes an error, so that the job ends as failed
/// instead of staying "running" (and refusing every later run) until FLOW is restarted.
pub(crate) fn caught<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(|_| "The run ended unexpectedly".to_string())
}

/// 400 for a malformed time filter or range ([`query::invalid_time_filter`]): ignored, it would
/// pass off everything as the filtered result.
pub(crate) fn time_filter_ok(st: &AppState, p: &Params) -> ApiResult<()> {
    match query::invalid_time_filter(p, &st.catalog) {
        Some(msg) => Err(ApiError::bad(&msg)),
        None => Ok(()),
    }
}

/// Whether the filters of `p` read the sidecar.
pub(crate) fn reads_sidecar(st: &AppState, p: &Params) -> bool {
    query::artifact_where(p, &st.catalog, query::ALL)
        .sql()
        .contains("notes.")
}

/// The request this thread works for was cancelled (client gone, time budget): stop waiting
/// for another request's computation.
pub(crate) fn request_cancelled() -> bool {
    crate::pool::current().is_some_and(|c| c.is_cancelled())
}

/// FROM for artifacts: `source_files` only if one of the clauses needs it. Without the join
/// SQLite reads only the index `artifacts_ts` for sorting and scope.
fn from_for(parts: &[&str]) -> &'static str {
    if parts.iter().any(|s| query::refs(s, "s")) {
        FROM
    } else {
        "artifacts a"
    }
}

// ------------------------------------------------------------------ Areas of the API

mod annotate_query;
mod artifacts;
#[cfg(test)]
mod canonical;
mod csv;
mod detail;
mod dto;
mod exhibits;
mod locations;
mod meta;
mod reports;
mod scan;
mod seek;
mod sidecar;
mod threads;
mod timeline;
pub use annotate_query::QueryJobs;
pub use artifacts::*;
pub use csv::*;
pub use detail::*;
pub use dto::*;
pub(crate) use exhibits::*;
pub use locations::*;
pub use meta::*;
pub(crate) use reports::*;
pub use scan::*;
pub use seek::set_day_seek_min_offset;
pub(crate) use seek::*;
pub(crate) use sidecar::*;
pub use threads::*;
pub use timeline::*;

/// For tests and the export: optional single value from the case file.
pub fn meta_value(c: &Connection, key: &str) -> Option<String> {
    c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests;

/// The SQLite case file as [`crate::store::CaseStore`].
#[path = "../store_sqlite.rs"]
mod store_sqlite;
