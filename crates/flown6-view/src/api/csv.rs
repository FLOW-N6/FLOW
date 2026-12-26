//! CSV export of the filtered rows, streamed.

use super::*;

/// Text of a table column for the CSV export (times as UTC ISO 8601; without `Z` when they are
/// local wall-clock time with an unknown zone, `local`).
pub(crate) fn cell_text(cat: &CaseCatalog, row: &J, local: &LocalTimes, key: &str) -> String {
    let s = |v: &J| match v {
        J::Null => String::new(),
        J::String(s) => s.clone(),
        other => other.to_string(),
    };
    match key {
        "ts" => row["ts"]
            .as_i64()
            .map(|ms| local.iso(ms))
            .unwrap_or_default(),
        "description" => row["descriptionId"]
            .as_str()
            .map(|d| {
                cat.get(d)
                    .map(|e| e.title())
                    .unwrap_or_else(|| d.to_string())
            })
            .unwrap_or_default(),
        "path" => s(&row["path"]),
        "sha256" => s(&row["sourceSha256"]),
        "sourceRef" => s(&row["sourceRef"]),
        "error" => s(&row["error"]),
        "id" => s(&row["id"]),
        "summary" => catalog::summary(
            row["descriptionId"].as_str().and_then(|d| cat.get(d)),
            &row["data"],
        ),
        k => match (k.strip_prefix("c."), k.strip_prefix("d.")) {
            // First non-empty of several fields (`c.a|b`), like `query::column`.
            (Some(list), _) => list
                .split('|')
                .map(|f| &row["data"][f])
                .find(|v| !v.is_null() && v.as_str() != Some(""))
                .map(s)
                .unwrap_or_default(),
            (_, Some(f)) => s(&row["data"][f]),
            _ => String::new(),
        },
    }
}

/// What the composed columns need to know of a medium of the record.
#[derive(Debug, Default, serde::Deserialize)]
struct CsvMedium {
    mime: Option<String>,
    path: Option<String>,
    size: Option<i64>,
}

/// Composed columns whose value comes from the media of the record.
fn needs_media(key: &str) -> bool {
    matches!(
        key,
        "p.audioName" | "p.audioFormat" | "p.audioSize" | "p.fileSize"
    )
}

/// A number in plain decimal notation, shortest form that reads back as the same value.
fn plain_number(v: f64) -> String {
    // "-0" says nothing more than "0".
    if v == 0.0 { "0".into() } else { v.to_string() }
}

/// Direction and outcome of a call in the words of web/src/calls.ts (`incoming, missed`); empty if
/// the source says neither.
fn call_direction(data: &J) -> String {
    let words = |names: &[&str]| {
        names
            .iter()
            .map(|n| data[*n].as_str().unwrap_or_default().to_lowercase())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let has = |s: &str, list: &[&str]| list.iter().any(|w| s.contains(w));
    const MISSED: [&str; 3] = ["miss", "unanswer", "verpasst"];
    const REJECTED: [&str; 3] = ["reject", "declin", "abgelehnt"];
    let kind = words(&["direction", "call_type"]);
    let all = format!(
        "{kind} {}",
        words(&["call_state", "call_result", "outcome"])
    );
    let flag = data["outgoing"]
        .as_bool()
        .or_else(|| data["originated"].as_bool());
    let direction = if has(&all, &["outgo", "dial", "ausgehend"]) || flag == Some(true) {
        "outgoing"
    } else if has(&all, &["incom", "receiv", "eingehend"])
        || flag == Some(false)
        || has(&kind, &MISSED)
        || has(&kind, &REJECTED)
    {
        "incoming"
    } else {
        ""
    };
    let outcome = if has(&all, &REJECTED) {
        "rejected"
    } else if has(&all, &MISSED)
        || (data["answered"].as_bool() == Some(false) && direction == "incoming")
    {
        "missed"
    } else {
        ""
    };
    [direction, outcome]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Seconds, if the field is a duration by its name (`duration_s`, `visit_duration_us`).
fn duration_field(name: &str, v: &J) -> Option<f64> {
    const NAMES: [&str; 7] = [
        "duration",
        "runtime",
        "elapsed",
        "uptime",
        "time_in_app",
        "screen_time",
        "usage_time",
    ];
    let v = v.as_f64()?;
    let padded = format!("_{name}_");
    if !NAMES.iter().any(|n| padded.contains(&format!("_{n}_"))) {
        return None;
    }
    [("_s", 1.0), ("_ms", 1e-3), ("_us", 1e-6), ("_ns", 1e-9)]
        .iter()
        .find(|(unit, _)| name.ends_with(unit))
        .map(|(_, f)| v * f)
}

/// Duration of a record in seconds: a duration field, otherwise end − start (web/src/fields.ts).
fn duration(data: &J) -> Option<f64> {
    let field = data
        .as_object()?
        .iter()
        .find_map(|(k, v)| duration_field(k, v));
    let ms = |k: &str| {
        let s = data[k].as_str()?.trim();
        // A date without a time of day gives no span.
        if s.len() < 16 {
            return None;
        }
        let (ns, offset) = flown6_engine::time::parse_iso(s).ok()?;
        Some(ns.div_euclid(1_000_000) as i64 - offset.unwrap_or(0) * 1000)
    };
    field.or_else(|| {
        [
            ("start", "end"),
            ("entry", "exit"),
            ("time_start", "time_end"),
        ]
        .into_iter()
        .find_map(|(a, b)| {
            let span = ms(b)? - ms(a)?;
            (span >= 0).then_some(span as f64 / 1000.0)
        })
    })
}

/// Name of a contact: first and last name, otherwise the first field that names it.
fn contact_name(data: &J) -> String {
    let first = |names: &[&str]| {
        names
            .iter()
            .map(|n| match &data[*n] {
                J::String(s) => s.trim().to_string(),
                J::Number(n) => n.as_f64().map(plain_number).unwrap_or_default(),
                J::Bool(b) => b.to_string(),
                _ => String::new(),
            })
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    let full = [
        first(&["first_name", "given_name"]),
        first(&["last_name", "family_name"]),
    ];
    let full = full
        .iter()
        .filter(|s| !s.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    if !full.is_empty() {
        return full;
    }
    first(&[
        "display_name",
        "name",
        "full_name",
        "nickname",
        "username",
        "user_name",
        "handle",
        "organization",
        "title",
    ])
}

/// Composed columns (`p.*`) of the picture, audio and file tables and of calls and contacts: put together from several
/// fields, or from the record's media. Stored values, not the display form: coordinates are not
/// rounded, sizes are in bytes. Same rules as `csvComposed` in web/src/adapter/sql.ts (HTML
/// export); both are checked against `csv_composed.json`.
fn composed_text(key: &str, data: &J, path: &str, media: &[CsvMedium]) -> String {
    let num = |k: &str| data[k].as_f64();
    let leaf = || path.rsplit('/').next().unwrap_or_default().to_string();
    let audio = || {
        media
            .iter()
            .find(|m| m.mime.as_deref().is_some_and(|m| m.starts_with("audio/")))
            .or(media.first())
    };
    let audio_name = || {
        audio()
            .and_then(|m| m.path.as_deref()?.rsplit(['/', '\\']).next())
            .filter(|n| !n.is_empty())
            .map_or_else(leaf, str::to_string)
    };
    let size = |m: Option<&CsvMedium>| {
        m.and_then(|m| m.size)
            .map(|n| n.to_string())
            .unwrap_or_default()
    };
    match key {
        "p.place" => match (num("latitude"), num("longitude")) {
            (Some(lat), Some(lon)) => format!("{}, {}", plain_number(lat), plain_number(lon)),
            _ => String::new(),
        },
        "p.pixels" => match (num("width"), num("height")) {
            (Some(w), Some(h)) if w != 0.0 && h != 0.0 => {
                format!("{} × {}", plain_number(w), plain_number(h))
            }
            _ => String::new(),
        },
        "p.fileName" => match data["name"].as_str() {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => leaf(),
        },
        "p.fileSize" => match num("size") {
            Some(n) => plain_number(n),
            None => size(media.first()),
        },
        "p.audioName" => audio_name(),
        "p.audioFormat" => audio_name()
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .filter(|e| (1..=5).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(str::to_ascii_uppercase)
            .unwrap_or_default(),
        "p.audioSize" => size(audio()),
        "p.callDirection" => call_direction(data),
        "p.duration" => duration(data).map(plain_number).unwrap_or_default(),
        "p.contactName" => contact_name(data),
        _ => String::new(),
    }
}

/// The media of a record in the order of the tables, with the path of the record's own copy
/// ([`own_media_path`]). Only facts about the files: whether a list blocks the content does not
/// matter here, no content leaves the case this way.
fn csv_media(
    c: &Connection,
    st: &mut rusqlite::Statement<'_>,
    row: &J,
    record_path: &str,
) -> ApiResult<Vec<CsvMedium>> {
    let mut out = Vec::new();
    let mut rows = st.query([row["id"].as_i64()])?;
    while let Some(r) = rows.next()? {
        let sha = text_lossy(r, 0).unwrap_or_default();
        let field = text_lossy(r, 1).unwrap_or_default();
        let stored = text_lossy(r, 4);
        let carved = r.get::<_, i64>(5).unwrap_or(0) == 1;
        let path = if carved {
            stored
        } else {
            let value = (!row["data"][&field].is_null()).then(|| row["data"][&field].to_string());
            own_media_path(
                c,
                &sha,
                value.as_deref(),
                Some(record_path),
                stored.as_deref(),
            )?
            .or(stored)
        };
        out.push(CsvMedium {
            mime: text_lossy(r, 2),
            path,
            size: opt_int_lossy(r, 3),
        });
    }
    Ok(out)
}

const CSV_MEDIA_SQL: &str = "SELECT am.media_sha256, am.field, m.mime, m.size, sm.path, m.offset IS NOT NULL \
     FROM artifact_media am LEFT JOIN media m ON m.sha256 = am.media_sha256 \
     LEFT JOIN source_files sm ON sm.id = m.source_file_id \
     WHERE am.artifact_id = ?1 ORDER BY am.rowid";

/// CSV cell for Excel (`;`, BOM). Cells that Excel would read as a formula (`=`, `+`, `-`, `@`,
/// tab, CR at the start) get a `'` prepended; plain numbers (e.g. `-12.5`) stay.
pub(crate) fn csv_escape(s: &str) -> String {
    let t = s.trim();
    let number = t.parse::<f64>().is_ok()
        && t.bytes()
            .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
    let formula = s.starts_with(['=', '+', '-', '@', '\t', '\r']) && !number;
    let s = if formula {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains([';', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

pub(crate) async fn artifacts_csv(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Query(p): Query<Params>,
) -> ApiResult<Response> {
    csv_response(st, actor, p).await
}

/// The same export with the parameters in the body (a form): the rows selected in a table
/// (`ids`) do not fit into an address.
pub(crate) async fn artifacts_csv_form(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    axum::extract::Form(p): axum::extract::Form<Params>,
) -> ApiResult<Response> {
    csv_response(st, actor, p).await
}

async fn csv_response(st: AppRef, actor: String, p: Params) -> ApiResult<Response> {
    let columns: Vec<String> = p
        .get("columns")
        .map(|c| {
            c.split(',')
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "ts".into(),
                "description".into(),
                "summary".into(),
                "path".into(),
            ]
        });
    let labels: Vec<String> = p
        .get("labels")
        .map(|c| c.split('\u{1f}').map(str::to_string).collect())
        .filter(|l: &Vec<String>| l.len() == columns.len())
        .unwrap_or_else(|| columns.clone());
    // Streamed (constant memory): a blocking thread reads row by row and sends chunks over a
    // small channel; the response starts as soon as the query has the first row.
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(4);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<ApiResult<()>>();
    let cancel = Arc::new(crate::pool::Cancel::default());
    let c2 = cancel.clone();
    let s2 = st.clone();
    let aborted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let a2 = aborted.clone();
    // A place like every query ([`with_conn`]); held while the export streams.
    let admitted = match tokio::time::timeout(
        QUERY_BUDGET,
        crate::pool::admission().admit(request_user().as_deref()),
    )
    .await
    {
        Ok(a) => a.map_err(ApiError::internal)?,
        Err(_) => {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "Query time limit exceeded".into(),
            ));
        }
    };
    tokio::task::spawn_blocking(move || {
        let _admitted = admitted;
        let mut ready = Some(ready_tx);
        let r = s2.pool.get().map_err(ApiError::internal).and_then(|conn| {
            let Some(_armed) = c2.arm(&conn) else {
                return Err(ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Query cancelled".into(),
                ));
            };
            write_csv(&conn, &s2, &actor, &p, &columns, &labels, &mut ready, &tx)
        });
        if let Err(e) = r {
            if e.1.starts_with(CORRUPT_PREFIX) {
                s2.note_corruption(&e.1);
            }
            match ready.take() {
                Some(r) => {
                    let _ = r.send(Err(e));
                }
                // In the middle of streaming: the response aborts (no incomplete file as finished).
                // Marked first: with a full channel (client not reading) the error does not fit,
                // and the stream ends with it when the channel closes.
                None => {
                    aborted.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tx.try_send(Err(std::io::Error::other(e.1)));
                }
            }
        }
    });
    // Until the first row the time limit of a query applies; if the future is dropped first,
    // the query is cancelled. After that streaming ends when the client discards the response.
    let guard = crate::pool::CancelOnDrop(Some(cancel));
    match tokio::time::timeout(QUERY_BUDGET, ready_rx).await {
        Ok(Ok(Ok(()))) => guard.done(),
        Ok(Ok(Err(e))) => {
            guard.done();
            return Err(e);
        }
        Ok(Err(_)) => {
            guard.done();
            return Err(ApiError::internal("CSV export cancelled"));
        }
        Err(_) => {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "Query time limit exceeded".into(),
            ));
        }
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"flown6-export.csv\"",
            ),
            // The export stops after this many rows (the UI says so when the view has more;
            // `flowN6 export` has no limit).
            (
                header::HeaderName::from_static("x-export-max-rows"),
                CSV_MAX_ROWS_TEXT,
            ),
        ],
        axum::body::Body::from_stream(ChunkStream(rx, a2)),
    )
        .into_response())
}

/// Chunk size when streaming the CSV export.
pub(crate) const CSV_CHUNK: usize = 64 * 1024;

/// A client that takes no data for this long is given up: the export holds a connection, a
/// blocking thread and a query place ([`crate::pool::admission`]) while it streams.
pub(crate) const CSV_STALL: std::time::Duration = std::time::Duration::from_secs(120);

pub(crate) enum Sent {
    Yes,
    /// The client discarded the response.
    Gone,
    /// The client has not read for [`CSV_STALL`].
    Stalled,
}

/// Sends a chunk, waiting at most [`CSV_STALL`] for the client to take data.
fn send_or_give_up(
    tx: &tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>,
    chunk: axum::body::Bytes,
) -> Sent {
    send_within(tx, chunk, CSV_STALL)
}

pub(crate) fn send_within(
    tx: &tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>,
    chunk: axum::body::Bytes,
    stall: std::time::Duration,
) -> Sent {
    use tokio::sync::mpsc::error::TrySendError;
    let until = std::time::Instant::now() + stall;
    let mut item = Ok(chunk);
    loop {
        match tx.try_send(item) {
            Ok(()) => return Sent::Yes,
            Err(TrySendError::Closed(_)) => return Sent::Gone,
            Err(TrySendError::Full(back)) => {
                if std::time::Instant::now() >= until {
                    return Sent::Stalled;
                }
                item = back;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

/// At most this many rows in the CSV export (also in web/src/views/RecordsView.tsx).
pub(crate) const CSV_MAX_ROWS: usize = 500_000;
/// [`CSV_MAX_ROWS`] as the value of the `X-Export-Max-Rows` response header.
const CSV_MAX_ROWS_TEXT: &str = "500000";

/// Chunks from the channel as response body.
/// The flag: the export failed after it started; the stream then ends with an error even if
/// the error itself did not fit into the channel.
pub(crate) struct ChunkStream(
    tokio::sync::mpsc::Receiver<std::io::Result<axum::body::Bytes>>,
    Arc<std::sync::atomic::AtomicBool>,
);

impl futures_core::Stream for ChunkStream {
    type Item = std::io::Result<axum::body::Bytes>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.0.poll_recv(cx) {
            std::task::Poll::Ready(None)
                if self.1.swap(false, std::sync::atomic::Ordering::SeqCst) =>
            {
                std::task::Poll::Ready(Some(Err(std::io::Error::other("CSV export aborted"))))
            }
            other => other,
        }
    }
}

/// Writes the CSV export row by row in chunks of about [`CSV_CHUNK`] bytes to `tx` (constant
/// memory, output as before in one piece). `ready` reports whether the query delivered the
/// first row; an error before that becomes a normal error response. The SHA-256 of the whole
/// file is in the activity log before the last chunk goes out. If the client discards the
/// response, reading ends (without log entry).
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_csv(
    c: &Connection,
    st: &AppState,
    actor: &str,
    p: &Params,
    columns: &[String],
    labels: &[String],
    ready: &mut Option<tokio::sync::oneshot::Sender<ApiResult<()>>>,
    tx: &tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>,
) -> ApiResult<()> {
    write_csv_limited(c, st, actor, p, columns, labels, ready, tx, CSV_MAX_ROWS)
}

/// Last line of an export that hit the row limit: the file must not pass for the complete result.
pub fn csv_truncated_line(max_rows: usize) -> String {
    format!(
        "# Export truncated: only the first {max_rows} rows of the filtered result are included."
    )
}

/// [`write_csv`] with an explicit row limit. More rows than `max_rows`: the file ends with
/// [`csv_truncated_line`], and the log entry says so. Public for the integration tests.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn write_csv_limited(
    c: &Connection,
    st: &AppState,
    actor: &str,
    p: &Params,
    columns: &[String],
    labels: &[String],
    ready: &mut Option<tokio::sync::oneshot::Sender<ApiResult<()>>>,
    tx: &tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>,
    max_rows: usize,
) -> ApiResult<()> {
    use sha2::{Digest, Sha256};
    time_filter_ok(st, p)?;
    let w = query::artifact_where(p, &st.catalog, query::ALL);
    let (order, ov) = query::order_by(p, false, &st.catalog);
    let mut values = w.values.clone();
    values.extend(ov);
    // One row more than the limit: tells whether the result was cut off.
    let mut stmt = c.prepare(&format!(
        "SELECT {ARTIFACT_COLS}, {} FROM {FROM} WHERE {} ORDER BY {order} LIMIT {}",
        local_time_cols(c),
        w.sql(),
        max_rows.saturating_add(1)
    ))?;
    let local_at = stmt.column_count() - 3;
    let mut rows = stmt.query(params_from_iter(values.iter()))?;
    // Column "duplicates" (ADR 0072): further records in the duplicate group.
    let mut dup = if st.catalog.dup_groups && columns.iter().any(|k| k == "duplicates") {
        Some(c.prepare("SELECT n - 1 FROM dup_groups WHERE artifact_id = ?1")?)
    } else {
        None
    };
    let mut media_st = if columns.iter().any(|k| needs_media(k)) {
        Some(c.prepare(CSV_MEDIA_SQL)?)
    } else {
        None
    };
    let mut hash = Sha256::new();
    let mut out = String::with_capacity(CSV_CHUNK + 4096);
    out.push('\u{feff}');
    out.push_str(
        &labels
            .iter()
            .map(|l| csv_escape(l))
            .collect::<Vec<_>>()
            .join(";"),
    );
    out.push_str("\r\n");
    let mut written = 0usize;
    let mut truncated = false;
    loop {
        let next = rows.next()?;
        if let Some(r) = ready.take()
            && r.send(Ok(())).is_err()
        {
            return Ok(());
        }
        let Some(r) = next else { break };
        if written == max_rows {
            truncated = true;
            break;
        }
        written += 1;
        let mut row = artifact_json(r, 0)?;
        let did = row["descriptionId"].as_str().unwrap_or_default();
        let local = LocalTimes::read(&st.catalog, did, r, local_at);
        local.strip(&mut row["data"]);
        let path = row["path"].as_str().unwrap_or_default();
        let media = match &mut media_st {
            Some(q) => csv_media(c, q, &row, path)?,
            None => Vec::new(),
        };
        for (i, k) in columns.iter().enumerate() {
            if i > 0 {
                out.push(';');
            }
            if k == "duplicates" {
                let n: Option<i64> = match (&mut dup, row["id"].as_i64()) {
                    (Some(q), Some(id)) => q.query_row([id], |r| r.get(0)).optional()?,
                    _ => None,
                };
                out.push_str(&n.map(|n| n.to_string()).unwrap_or_default());
                continue;
            }
            let text = if k.starts_with("p.") {
                composed_text(k, &row["data"], path, &media)
            } else {
                cell_text(&st.catalog, &row, &local, k)
            };
            out.push_str(&csv_escape(&text));
        }
        out.push_str("\r\n");
        if out.len() >= CSV_CHUNK {
            hash.update(out.as_bytes());
            let chunk = std::mem::replace(&mut out, String::with_capacity(CSV_CHUNK + 4096));
            match send_or_give_up(tx, chunk.into()) {
                Sent::Yes => {}
                Sent::Gone => return Ok(()),
                Sent::Stalled => {
                    return Err(ApiError(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "The client stopped reading the export".into(),
                    ));
                }
            }
        }
    }
    if truncated {
        out.push_str(&csv_escape(&csv_truncated_line(max_rows)));
        out.push_str("\r\n");
    }
    hash.update(out.as_bytes());
    // The query ends here: stopped at the limit, its read would otherwise still hold the sidecar
    // (attached to the connection) and, without a write-ahead log (network drive), block the
    // log entry below.
    drop(rows);
    drop(stmt);
    drop(dup);
    drop(media_st);
    // Rows, cut-off and the query behind the file: the log says what the exported file contains.
    let mut query: Vec<String> = p
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "columns" | "labels"))
        .map(|(k, v)| {
            let v: String = v.chars().take(200).collect();
            format!("{k}={v}")
        })
        .collect();
    query.sort();
    let query = query.join("&");
    let query: String = query.chars().take(2000).collect();
    let detail = format!(
        "CSV SHA-256 {} · {written} rows{} · {query}",
        flown6_catalog::hex(&hash.finalize()),
        if truncated { " (truncated)" } else { "" },
    );
    {
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        // The file is already on its way; a missing log entry must at least be visible.
        if let Err(e) = n.log(actor, "export.csv", None, Some(&detail)) {
            flown6_log::report_any!(e);
            flown6_log::error!(
                crate::diag::codes::ACTIVITY_LOG_FAILED,
                action = flown6_log::tech("export.csv")
            );
        }
    }
    match send_or_give_up(tx, out.into()) {
        Sent::Stalled => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "The client stopped reading the export".into(),
        )),
        Sent::Yes | Sent::Gone => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_text_reads_first_non_empty_field() {
        let conn = Connection::open_in_memory().expect("mem");
        let cat = CaseCatalog::load_lenient(&conn);
        let none = LocalTimes::default();
        let row = json!({ "data": { "a": "", "b": null, "c": "x", "n": 5 } });
        assert_eq!(cell_text(&cat, &row, &none, "c.a|b|c"), "x");
        assert_eq!(cell_text(&cat, &row, &none, "c.a|n|c"), "5");
        assert_eq!(cell_text(&cat, &row, &none, "c.a|b"), "");
        assert_eq!(cell_text(&cat, &row, &none, "d.c"), "x");
    }

    /// The same cases run against the HTML export (web/scripts/adapter-check.ts).
    #[test]
    fn composed_columns_match_the_shared_cases() {
        #[derive(serde::Deserialize)]
        struct Case {
            about: String,
            key: String,
            data: J,
            #[serde(default)]
            path: String,
            #[serde(default)]
            media: Vec<CsvMedium>,
            want: String,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("csv_composed.json")).expect("cases");
        assert!(cases.len() > 10);
        for c in cases {
            assert_eq!(
                composed_text(&c.key, &c.data, &c.path, &c.media),
                c.want,
                "{}",
                c.about
            );
        }
    }

    #[test]
    fn csv_escape_guards_formulas() {
        assert_eq!(csv_escape("=1+1"), "'=1+1");
        assert_eq!(csv_escape("-12.5"), "-12.5");
        // Southern latitude in the composed column: not a plain number.
        assert_eq!(csv_escape("-33.9, 18.4"), "'-33.9, 18.4");
        assert_eq!(csv_escape("a;b"), "\"a;b\"");
    }
}

#[cfg(test)]
mod limit_tests {
    #[test]
    fn max_rows_header_matches_limit() {
        assert_eq!(super::CSV_MAX_ROWS_TEXT, super::CSV_MAX_ROWS.to_string());
    }
}
