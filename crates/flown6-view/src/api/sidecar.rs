//! Sidecar writes (tags, comments, bookmarks, unblur setting) and the activity log as a person
//! reads it (bulk runs grouped) or downloads it (CSV, streamed).

use super::*;

pub(crate) async fn tags(State(st): State<StoreRef>) -> ApiResult<Json<J>> {
    with_store(&st, |s| Ok(Json(s.tags()?))).await
}

/// `POST /api/tags`: `{name, color}` creates a tag; `{targets, tagId, on}` sets/removes it.
/// If comments hang on the assignments to be removed (ADR 0046), `deleteComments: true` is
/// required; otherwise `409` with `code: "comments"` and the counters `targets`/`comments` for the prompt.
/// With `changed: true` the answer names what actually changed (for undo): `{all: true, changed:
/// null}` when every target did, otherwise `{all: false, changed: [targets]}`; without it `204`.
pub(crate) async fn post_tags(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Json(body): Json<J>,
) -> ApiResult<Response> {
    if let Some(targets) = body.get("targets") {
        let targets: Vec<String> = serde_json::from_value(targets.clone())
            .map_err(|_| ApiError::bad("targets: list of targets"))?;
        let change = TagAssignment {
            targets,
            tag_id: body
                .get("tagId")
                .and_then(J::as_i64)
                .ok_or_else(|| ApiError::bad("tagId missing"))?,
            on: body.get("on").and_then(J::as_bool).unwrap_or(true),
            delete_comments: body
                .get("deleteComments")
                .and_then(J::as_bool)
                .unwrap_or(false),
            // `duplicates: true`: also the duplicates of the targets (ADR 0072).
            duplicates: body.get("duplicates").and_then(J::as_bool) == Some(true),
        };
        let name_changed = body.get("changed").and_then(J::as_bool) == Some(true);
        return with_store(&st, move |s| {
            Ok(match s.set_tag(&actor, change)? {
                TagChange::Set { changed } if name_changed => {
                    Json(json!({ "all": changed.is_none(), "changed": changed })).into_response()
                }
                other => tag_change_response(other),
            })
        })
        .await;
    }
    let name = body
        .get("name")
        .and_then(J::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(ApiError::bad("Tag name is missing or too long"));
    }
    let color = body
        .get("color")
        .and_then(J::as_str)
        .filter(|c| tag_color(c))
        .unwrap_or("#ef4444")
        .to_string();
    with_store(&st, move |s| {
        Ok(Json(s.create_tag(&actor, &name, &color)?).into_response())
    })
    .await
}

/// Answer to a tag change that would delete comments (ADR 0046): `409` with `code: "comments"`
/// and the counters `targets`/`comments` for the prompt.
fn tag_change_response(change: TagChange) -> Response {
    match change {
        TagChange::Done | TagChange::Set { .. } => StatusCode::NO_CONTENT.into_response(),
        TagChange::CommentsAttached { targets, comments } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Comments are attached to the tag",
                "code": "comments",
                "targets": targets,
                "comments": comments,
            })),
        )
            .into_response(),
        // Deleting a tag still in use (annotate-09): the prompt names what goes with it. The
        // code stays "comments" when comments are lost (clients of ADR 0046 know it).
        TagChange::TagInUse {
            assignments,
            targets,
            comments,
        } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "The tag is still assigned",
                "code": if comments > 0 { "comments" } else { "assignments" },
                "assignments": assignments,
                "targets": targets,
                "comments": comments,
            })),
        )
            .into_response(),
    }
}

/// `DELETE /api/tags/{id}`: deletes the tag with all its assignments and their comments. A tag
/// that is still assigned is only deleted with `?confirm=true` (or `?deleteComments=true`,
/// canonical layer 3.5); otherwise `409` with `assignments`, `targets` and `comments` for the
/// prompt (annotate-09). An unused tag is deleted at once.
pub(crate) async fn delete_tag(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
    Query(p): Query<Params>,
) -> ApiResult<Response> {
    let yes = |k: &str| p.get(k).map(String::as_str) == Some("true");
    let confirmed = yes("confirm") || yes("deleteComments");
    with_store(&st, move |s| {
        Ok(tag_change_response(s.delete_tag(&actor, id, confirmed)?))
    })
    .await
}

/// Valid tag colour: `#` and up to 8 hex digits.
fn tag_color(c: &str) -> bool {
    c.starts_with('#')
        && c.len() <= 9
        && c.len() >= 4
        && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// `PATCH /api/tags/{id}` `{name?, color?}`: renames and/or recolours the tag (annotate-09).
/// Logged as `tag.rename` / `tag.recolor`; answers the tag. The bookmark and the comment tag
/// keep their names (they are found by name); a taken name is `400`.
pub(crate) async fn patch_tag(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
    Json(body): Json<J>,
) -> ApiResult<Json<J>> {
    let name = match body.get("name") {
        None | Some(J::Null) => None,
        Some(v) => {
            let n = v.as_str().map(str::trim).unwrap_or("");
            if n.is_empty() || n.chars().count() > 80 {
                return Err(ApiError::bad("Tag name is missing or too long"));
            }
            Some(n.to_string())
        }
    };
    let color = match body.get("color") {
        None | Some(J::Null) => None,
        Some(v) => match v.as_str() {
            Some(c) if tag_color(c) => Some(c.to_ascii_lowercase()),
            _ => return Err(ApiError::bad("Invalid colour")),
        },
    };
    if name.is_none() && color.is_none() {
        return Err(ApiError::bad("Nothing to change"));
    }
    with_store(&st, move |s| {
        Ok(Json(s.update_tag(
            &actor,
            id,
            name.as_deref(),
            color.as_deref(),
        )?))
    })
    .await
}

pub(crate) async fn notes_list(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let target = p.get("target").cloned().unwrap_or_default();
    with_store(&st, move |s| Ok(Json(s.notes(&target)?))).await
}

#[derive(Deserialize)]
pub(crate) struct NewNote {
    #[serde(default)]
    pub(crate) target: String,
    /// Several records at once (multi-selection): the same comment on each, in one transaction.
    /// Answer `{added: n}` instead of the note.
    #[serde(default)]
    pub(crate) targets: Option<Vec<String>>,
    pub(crate) text: String,
    /// Tag whose assignment the comment hangs on; if missing, "Kommentar" applies (ADR 0046).
    #[serde(default, rename = "tagId")]
    pub(crate) tag_id: Option<i64>,
}

/// Upper bound of targets per batch comment (one request, one transaction).
pub(crate) const MAX_NOTE_TARGETS: usize = 100_000;

pub(crate) async fn add_note(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Json(body): Json<NewNote>,
) -> ApiResult<Json<J>> {
    let text = body.text.trim().to_string();
    let tag_id = body.tag_id;
    if body
        .targets
        .as_ref()
        .is_some_and(|t| t.len() > MAX_NOTE_TARGETS)
    {
        return Err(ApiError::bad("Too many targets"));
    }
    if text.is_empty() {
        return Err(ApiError::bad("Target or text missing"));
    }
    if text.chars().count() > 20_000 {
        return Err(ApiError::bad("Note is too long"));
    }
    with_store(&st, move |s| {
        Ok(Json(match body.targets {
            // The same comment on many targets (multi-selection).
            Some(targets) => s.add_notes(&actor, targets, &text, tag_id)?,
            None => s.add_note(&actor, &body.target, &text, tag_id)?,
        }))
    })
    .await
}

pub(crate) async fn delete_note(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    with_store(&st, move |s| {
        s.delete_note(&actor, id)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(crate) async fn bookmarks(State(st): State<StoreRef>) -> ApiResult<Json<J>> {
    with_store(&st, |s| Ok(Json(s.bookmarks()?))).await
}

#[derive(Deserialize)]
pub(crate) struct SetBookmark {
    pub(crate) target: String,
    pub(crate) on: bool,
}

pub(crate) async fn set_bookmark(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Json(body): Json<SetBookmark>,
) -> ApiResult<StatusCode> {
    with_store(&st, move |s| {
        s.set_bookmark(&actor, &body.target, body.on)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ------------------------------------------------------------------ Unblur (sidecar setting)

pub(crate) const UNBLUR_KEY: &str = "unblur";
/// Images revealed one by one that are remembered at most; the oldest are forgotten (blurred
/// again). The setting is rewritten whole on every click.
const MAX_UNBLURRED: usize = 10_000;

/// Key of the setting: in the browser access (ADR 0079) per person, because blurring is a
/// choice of the one looking at the screen; one person's "show all" must not uncover the images
/// on everyone else's screen. At the machine itself the one setting of the case, as before.
fn unblur_key(personal: bool, actor: &str) -> String {
    if personal {
        format!("{UNBLUR_KEY}:{actor}")
    } else {
        UNBLUR_KEY.to_string()
    }
}

/// Stored as `{"session": <id>, "all": bool, "images": [sha256…]}`; valid only for the session
/// (server start) in which it was set. After that images are visible again (ADR 0015);
/// `all: false` means blurred, `images` are then the individually revealed ones.
pub(crate) fn read_unblur(n: &Notes, st: &AppState, key: &str) -> ApiResult<J> {
    let raw = n.setting(key)?;
    let v: J = raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(J::Null);
    if v["session"].as_str() != Some(st.session.as_str()) {
        return Ok(json!({ "session": st.session, "all": true, "images": [] }));
    }
    Ok(v)
}

pub(crate) async fn get_unblur(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    personal: Option<axum::Extension<Personal>>,
) -> ApiResult<Json<J>> {
    let key = unblur_key(personal.is_some(), &actor);
    with_notes(&st, move |n, s| {
        let v = read_unblur(n, s, &key)?;
        Ok(Json(
            json!({ "all": v["all"].as_bool().unwrap_or(false), "images": v["images"].clone() }),
        ))
    })
    .await
}

#[derive(Deserialize)]
pub(crate) struct SetUnblur {
    pub(crate) all: Option<bool>,
    pub(crate) image: Option<String>,
    pub(crate) on: Option<bool>,
}

pub(crate) async fn set_unblur(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    personal: Option<axum::Extension<Personal>>,
    Json(body): Json<SetUnblur>,
) -> ApiResult<Json<J>> {
    let key = unblur_key(personal.is_some(), &actor);
    // `with_notes_write`, not `with_notes_mut`: the setting is in no cached answer (the page
    // blurs), and a revision bump would discard the cached counts of everyone on the case per click.
    with_notes_write(&st, move |n, s| {
        let mut v = read_unblur(n, s, &key)?;
        if let Some(all) = body.all {
            v["all"] = json!(all);
        }
        if let Some(sha) = body.image {
            if !media::valid_sha(&sha) {
                return Err(ApiError::bad("Invalid SHA-256"));
            }
            let mut images: Vec<String> =
                serde_json::from_value(v["images"].clone()).unwrap_or_default();
            images.retain(|x| x != &sha);
            if body.on.unwrap_or(true) {
                images.push(sha);
            }
            if images.len() > MAX_UNBLURRED {
                images.drain(..images.len() - MAX_UNBLURRED);
            }
            v["images"] = json!(images);
        }
        v["session"] = json!(s.session);
        n.set_setting(&key, &v.to_string())?;
        Ok(Json(
            json!({ "all": v["all"].as_bool().unwrap_or(false), "images": v["images"].clone() }),
        ))
    })
    .await
}

// ------------------------------------------------------------------ Activity log, grouped

/// The run a headline entry of the log stands for (target `run:<id>`).
fn run_of(target: Option<&str>) -> Option<i64> {
    target?.strip_prefix("run:")?.parse().ok()
}

fn page_limit(p: &Params, default: usize) -> usize {
    p.get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
        .clamp(1, 5000)
}

/// `GET /api/activity/grouped?limit=&before=`: the log as a person reads it. The entries of a
/// bulk run (tagging all hits and its undo, possibly millions) are folded into the run's
/// headline entry; `runs` carries, per run on the page, what it did and its undo state. The
/// run's own entries come from `/api/activity/runs/{id}`. Paging as `/api/activity`.
pub(crate) async fn activity_grouped(
    State(st): State<AppRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let limit = page_limit(&p, 200);
    let before = p.get("before").and_then(|v| v.parse().ok());
    with_notes(&st, move |n, s| {
        let entries = n.activity_grouped(limit, before)?;
        let mut runs = serde_json::Map::new();
        for id in entries.iter().filter_map(|e| run_of(e.target.as_deref())) {
            if runs.contains_key(&id.to_string()) {
                continue;
            }
            if let Some(mut r) = n.tag_run(id)? {
                s.annotate_jobs.mark_live(&mut r);
                runs.insert(id.to_string(), serde_json::to_value(r).unwrap_or(J::Null));
            }
        }
        Ok(Json(json!({ "activity": entries, "runs": runs })))
    })
    .await
}

/// `GET /api/activity/runs/{id}?after=&limit=`: the entries of one bulk run in order (per
/// record, then its end), paged by entry ID (`after` = the last ID of the previous page).
pub(crate) async fn activity_of_run(
    State(st): State<AppRef>,
    Path(id): Path<i64>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let limit = page_limit(&p, 200);
    let after = p.get("after").and_then(|v| v.parse().ok());
    with_notes(&st, move |n, s| {
        let Some(mut run) = n.tag_run(id)? else {
            return Err(ApiError(StatusCode::NOT_FOUND, "Unknown run".into()));
        };
        s.annotate_jobs.mark_live(&mut run);
        Ok(Json(
            json!({ "activity": n.run_activity(id, after, limit)?, "run": run }),
        ))
    })
    .await
}

/// Entries read per page by the CSV export of the log.
const CSV_PAGE: usize = 5000;

/// ISO 8601 in UTC with milliseconds, as the browser writes it (`toISOString`).
fn iso_ms(ms: i64) -> String {
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    )
}

/// `GET /api/activity/export.csv`: the whole log, every line including those of bulk runs, as
/// CSV for Excel (`;`, BOM), newest first. Streamed: pages of [`CSV_PAGE`] entries are read one
/// after the other on a read connection of the sidecar, so a log of millions of lines needs
/// neither the memory of the browser nor of the server, and nobody's writes wait for the
/// download.
pub(crate) async fn activity_csv(State(st): State<AppRef>) -> ApiResult<Response> {
    let actor = crate::api::request_user().unwrap_or_else(|| st.default_author.clone());
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(4);
    let aborted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let a2 = aborted.clone();
    tokio::task::spawn_blocking(move || {
        let mut buf = String::from("\u{feff}Time (UTC);Author;Action;Target;Detail\r\n");
        let mut before: Option<i64> = None;
        loop {
            let page = flown6_case::notes::read_shared(&st.notes, |n| n.activity(CSV_PAGE, before));
            let page = match page {
                Ok(p) => p,
                Err(e) => {
                    aborted.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tx.try_send(Err(std::io::Error::other(e.to_string())));
                    return;
                }
            };
            for a in &page {
                let cells = [
                    iso_ms(a.at),
                    a.author.clone(),
                    a.action.clone(),
                    a.target.clone().unwrap_or_default(),
                    a.detail.clone().unwrap_or_default(),
                ];
                let line: Vec<String> = cells.iter().map(|c| csv_escape(c)).collect();
                buf.push_str(&line.join(";"));
                buf.push_str("\r\n");
                if buf.len() >= CSV_CHUNK
                    && !send(&tx, std::mem::take(&mut buf), &aborted, CSV_STALL)
                {
                    return;
                }
            }
            if page.len() < CSV_PAGE {
                break;
            }
            before = page.last().map(|a| a.id);
        }
        if !buf.is_empty() && !send(&tx, buf, &aborted, CSV_STALL) {
            return;
        }
        // Recorded once the log is read: the export is never part of its own file.
        crate::audit::exported(&st.notes, &actor, crate::audit::ACTIVITY_CSV, None, None);
    });
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"activity.csv\"",
            ),
        ],
        axum::body::Body::from_stream(LogStream(rx, a2)),
    )
        .into_response())
}

type Chunk = std::io::Result<axum::body::Bytes>;

/// Sends a chunk of the log export; `false` if the client discarded the response or has not
/// read for [`CSV_STALL`] (as the record export, which holds a thread while it streams). In the
/// second case the connection may still be open: `aborted` ends the response with an error.
fn send(
    tx: &tokio::sync::mpsc::Sender<Chunk>,
    chunk: String,
    aborted: &std::sync::atomic::AtomicBool,
    stall: std::time::Duration,
) -> bool {
    let sent = send_within(tx, axum::body::Bytes::from(chunk), stall);
    if matches!(sent, Sent::Stalled) {
        aborted.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    matches!(sent, Sent::Yes)
}

/// Chunks of the log export as response body; ends with an error if reading failed midway, so
/// an incomplete file does not pass for the whole log.
struct LogStream(
    tokio::sync::mpsc::Receiver<Chunk>,
    Arc<std::sync::atomic::AtomicBool>,
);

impl futures_core::Stream for LogStream {
    type Item = Chunk;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Chunk>> {
        match self.0.poll_recv(cx) {
            std::task::Poll::Ready(None)
                if self.1.swap(false, std::sync::atomic::Ordering::SeqCst) =>
            {
                std::task::Poll::Ready(Some(Err(std::io::Error::other("Export aborted"))))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod activity_tests {
    /// A client that stops reading gets an error at the end, never a log that looks complete.
    #[test]
    fn a_stalled_log_export_ends_with_an_error() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let aborted = std::sync::Arc::new(AtomicBool::new(false));
        let zero = std::time::Duration::ZERO;
        assert!(super::send(&tx, "first".into(), &aborted, zero));
        assert!(!super::send(&tx, "second".into(), &aborted, zero));
        assert!(aborted.load(Ordering::SeqCst));
        drop(tx);
        let mut s = super::LogStream(rx, aborted.clone());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut next = || futures_core::Stream::poll_next(std::pin::Pin::new(&mut s), &mut cx);
        assert!(matches!(next(), std::task::Poll::Ready(Some(Ok(_)))));
        assert!(matches!(next(), std::task::Poll::Ready(Some(Err(_)))));
        // A client that left is no error of the export.
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx);
        aborted.store(false, Ordering::SeqCst);
        assert!(!super::send(&tx, "x".into(), &aborted, zero));
        assert!(!aborted.load(Ordering::SeqCst));
    }

    #[test]
    fn iso_ms_matches_the_browser() {
        assert_eq!(super::iso_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::iso_ms(1_764_115_200_123), "2025-11-26T00:00:00.123Z");
        assert_eq!(super::iso_ms(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(super::iso_ms(-1), "1969-12-31T23:59:59.999Z");
    }
}
