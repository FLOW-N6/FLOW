//! CSV export of the filtered rows, streamed.

use super::*;

/// Text of a table column for the CSV export (times as UTC ISO 8601).
pub fn cell_text(cat: &CaseCatalog, row: &J, key: &str) -> String {
    let s = |v: &J| match v {
        J::Null => String::new(),
        J::String(s) => s.clone(),
        other => other.to_string(),
    };
    match key {
        "ts" => row["ts"]
            .as_i64()
            .map(time::iso_from_ms)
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

enum Sent {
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
    use tokio::sync::mpsc::error::TrySendError;
    let until = std::time::Instant::now() + CSV_STALL;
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
    let w = query::artifact_where(p, &st.catalog, query::ALL);
    let (order, ov) = query::order_by(p, false, &st.catalog);
    let mut values = w.values.clone();
    values.extend(ov);
    // One row more than the limit: tells whether the result was cut off.
    let mut stmt = c.prepare(&format!(
        "SELECT {ARTIFACT_COLS} FROM {FROM} WHERE {} ORDER BY {order} LIMIT {}",
        w.sql(),
        max_rows.saturating_add(1)
    ))?;
    let mut rows = stmt.query(params_from_iter(values.iter()))?;
    // Column "duplicates" (ADR 0072): further records in the duplicate group.
    let mut dup = if st.catalog.dup_groups && columns.iter().any(|k| k == "duplicates") {
        Some(c.prepare("SELECT n - 1 FROM dup_groups WHERE artifact_id = ?1")?)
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
        let row = artifact_json(r, 0)?;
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
            out.push_str(&csv_escape(&cell_text(&st.catalog, &row, k)));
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
        let row = json!({ "data": { "a": "", "b": null, "c": "x", "n": 5 } });
        assert_eq!(cell_text(&cat, &row, "c.a|b|c"), "x");
        assert_eq!(cell_text(&cat, &row, "c.a|n|c"), "5");
        assert_eq!(cell_text(&cat, &row, "c.a|b"), "");
        assert_eq!(cell_text(&cat, &row, "d.c"), "x");
    }

    #[test]
    fn csv_escape_guards_formulas() {
        assert_eq!(csv_escape("=1+1"), "'=1+1");
        assert_eq!(csv_escape("-12.5"), "-12.5");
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
