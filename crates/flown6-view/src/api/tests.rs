//! Unit tests of the API helpers.

use super::csv_escape;

/// ADR 0078: skipped descriptions of the case file and of all exhibits of a case index, each
/// `(id, sha256)` once, sorted by id.
#[test]
fn skipped_descriptions_are_merged_over_exhibits() {
    let c = rusqlite::Connection::open_in_memory().expect("db");
    c.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT)")
        .expect("meta");
    assert_eq!(super::skipped_descriptions(&c), serde_json::json!([]));
    let a = serde_json::json!({"id": "ios/b/x", "requires": 2, "sha256": "aa"});
    let b = serde_json::json!({"id": "android/a/y", "requires": 3, "sha256": "bb"});
    c.execute(
        "INSERT INTO meta VALUES ('skipped_descriptions', ?1)",
        [serde_json::json!([a]).to_string()],
    )
    .expect("insert");
    c.execute(
        "INSERT INTO meta VALUES ('sources', ?1)",
        [serde_json::json!([
            {"name": "1", "skippedDescriptions": [a, b]},
            {"name": "2", "skippedDescriptions": null},
            {"name": "3"}
        ])
        .to_string()],
    )
    .expect("insert");
    assert_eq!(super::skipped_descriptions(&c), serde_json::json!([b, a]));
}

/// Hardening: a panic in the handler becomes `500`, the next request runs normally.
#[tokio::test]
async fn panic_in_handler_becomes_500() {
    use tower::ServiceExt;
    async fn boom() -> &'static str {
        let v: Vec<u8> = vec![];
        // Index out of "data": panic.
        let i = v.len() + 3;
        if v[i] == 0 { "x" } else { "y" }
    }
    let app = axum::Router::new()
        .route("/boom", axum::routing::get(boom))
        .route("/ok", axum::routing::get(|| async { "ok" }))
        .layer(axum::middleware::from_fn(super::catch_panic));
    let req = |p: &str| {
        axum::http::Request::builder()
            .uri(p)
            .body(axum::body::Body::empty())
            .expect("req")
    };
    let r = app.clone().oneshot(req("/boom")).await.expect("resp");
    assert_eq!(r.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    let r = app.oneshot(req("/ok")).await.expect("resp");
    assert_eq!(r.status(), axum::http::StatusCode::OK);
}

/// [`super::data_order`] orders like SQLite: mixed types, case-insensitive only in ASCII,
/// empty values last, equal values by ID descending.
#[test]
fn data_order_matches_sqlite() {
    use super::SortVal;
    let c = rusqlite::Connection::open_in_memory().expect("mem");
    c.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v)")
        .expect("table");
    let values = [
        "NULL",
        "''",
        "'abc'",
        "'ABC'",
        "'Abd'",
        "CAST(x'61007a' AS TEXT)",
        "CAST(x'410061' AS TEXT)",
        "CAST(x'6100' AS TEXT)",
        "CAST(x'0078' AS TEXT)",
        "CAST(x'0061' AS TEXT)",
        "'ab'",
        "'äbc'",
        "'Äbc'",
        "'zz'",
        "'10'",
        "'9'",
        "9",
        "10",
        "9.5",
        "10.0",
        "-3",
        "-3.25",
        "9007199254740993",
        "9007199254740992.0",
        "9223372036854775807",
        "9.3e18",
        "-1e300",
        "'{\"a\":1}'",
        "' leer'",
        "x'00ff'",
        "x''",
        "0",
        "0.0",
        "'abc'",
        "NULL",
        "''",
    ];
    for v in values {
        c.execute(&format!("INSERT INTO t (v) VALUES ({v})"), [])
            .expect("insert");
    }
    let mut rows: Vec<(SortVal, i64)> = c
        .prepare("SELECT v, id FROM t")
        .expect("prepare")
        .query_map([], |r| {
            Ok((SortVal::read(r.get_ref(0)?).into_owned(), r.get(1)?))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    for (dir, desc) in [("ASC", false), ("DESC", true)] {
        let want: Vec<i64> = c
            .prepare(&format!(
                "SELECT id FROM t ORDER BY (v IS NULL OR v = ''), v COLLATE NOCASE {dir}, id DESC"
            ))
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("ids");
        rows.sort_by(|a, b| super::data_order(a, b, desc));
        let got: Vec<i64> = rows.iter().map(|r| r.1).collect();
        assert_eq!(got, want, "{dir}");
    }
}

#[test]
fn data_json_is_lenient() {
    assert_eq!(super::data_json("{\"a\":1}".into())["a"], 1);
    // Not a JSON object: the text under `_raw` (like the frontend's `normData`).
    assert_eq!(
        super::data_json("{kaputt".into()),
        serde_json::json!({ "_raw": "{kaputt" })
    );
    assert_eq!(
        super::data_json("\u{0}nul".into()),
        serde_json::json!({ "_raw": "\u{0}nul" })
    );
    assert_eq!(
        super::data_json("[1,2]".into()),
        serde_json::json!({ "_raw": "[1,2]" })
    );
    assert_eq!(super::data_json(String::new()), serde_json::json!({}));
    assert_eq!(super::data_json("null".into()), serde_json::json!({}));
    let big = "ä".repeat(20 << 20);
    let j = super::data_json(big);
    assert!(j["_raw"].as_str().is_some_and(|s| s.ends_with("bytes]")));
}

/// Regression: after the time limit ran out the query kept running (the guard was released
/// before the cancellation) and held its connection.
#[tokio::test]
async fn budget_interrupts_running_query() {
    use crate::pool::Cancel;
    use std::sync::Arc;
    let cancel = Arc::new(Cancel::default());
    let (c2, c3) = (cancel.clone(), cancel.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    let task = tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_in_memory().map_err(super::ApiError::internal)?;
        let _armed = c2.arm(&conn);
        let r = conn.query_row(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n",
            [],
            |r| r.get::<_, i64>(0),
        );
        let _ = tx.send(r.is_err());
        Ok(r?)
    });
    let task = async move { task.await.map_err(super::ApiError::internal)? };
    let out = super::within_budget(std::time::Duration::from_millis(100), cancel, task).await;
    assert_eq!(
        out.err().map(|e| e.0),
        Some(axum::http::StatusCode::SERVICE_UNAVAILABLE)
    );
    let interrupted =
        tokio::task::spawn_blocking(move || rx.recv_timeout(std::time::Duration::from_secs(5)))
            .await
            .expect("join");
    // So that the test fails on a regression instead of hanging on shutdown.
    c3.cancel();
    assert_eq!(
        interrupted,
        Ok(true),
        "Query keeps running past the time limit"
    );
}

#[test]
fn csv_escape_neutralises_formulas() {
    assert_eq!(
        csv_escape("=HYPERLINK(\"x\")"),
        "\"'=HYPERLINK(\"\"x\"\")\""
    );
    assert_eq!(csv_escape("+1+cmd"), "'+1+cmd");
    assert_eq!(csv_escape("@SUM(A1)"), "'@SUM(A1)");
    assert_eq!(csv_escape("\tx"), "'\tx");
    assert_eq!(csv_escape("-12.5"), "-12.5");
    assert_eq!(csv_escape("+41 79 123"), "'+41 79 123");
    assert_eq!(csv_escape("a;b"), "\"a;b\"");
    assert_eq!(csv_escape("normal"), "normal");
}

/// Combined data columns (`c.<a>|<b>`) take the data-field sort path (cached full order for deep
/// pages) like single fields; indexed columns do not.
#[test]
fn combined_columns_sort_like_data_fields() {
    use super::scan::data_sort_key;
    assert!(data_sort_key("d.body"));
    assert!(data_sort_key("c.body|text"));
    // The content column is filter-only (decision R2).
    assert!(!data_sort_key("summary"));
    assert!(!data_sort_key("ts"));
    assert!(!data_sort_key("path"));
}

/// Time ascending, equal times by ID descending: every page equals the slice of the full
/// order, also for pages inside and across large groups of equal times.
#[test]
#[allow(clippy::unwrap_used)]
fn events_ts_asc_pages_match_full_order() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    c.execute_batch(
        "CREATE TABLE events(t INTEGER, artifact_id INTEGER, f INTEGER, \
         PRIMARY KEY(t, artifact_id, f)) WITHOUT ROWID;",
    )
    .unwrap();
    let mut all = vec![];
    for id in 1..=40i64 {
        for f in 0..(id % 3 + 1) {
            // Many events at time 0, a few groups after it.
            let t = if id % 4 == 0 { id / 8 } else { 0 };
            c.execute(
                "INSERT INTO events VALUES (?1, ?2, ?3)",
                rusqlite::params![t, id, f],
            )
            .unwrap();
            all.push((id, f, t));
        }
    }
    all.sort_by(|a, b| a.2.cmp(&b.2).then(b.0.cmp(&a.0)).then(a.1.cmp(&b.1)));
    let n = all.len() as i64;
    for take in [1i64, 3, 7, 50] {
        for offset in 0..=n {
            let got =
                super::timeline::events_ts_asc(&c, "events e", "1", &[], offset, take).unwrap();
            let want: Vec<_> = all
                .iter()
                .skip(offset as usize)
                .take(take as usize)
                .copied()
                .collect();
            assert_eq!(got, want, "offset {offset} take {take}");
        }
    }
}

/// Outliers at the edges of the histogram, same rule as `histogramOutliers` in the frontend: a
/// lone bar at the start separated by a long gap is cut off, a dense histogram stays.
#[test]
#[allow(clippy::unwrap_used)]
fn histogram_outliers_cut_lone_edges() {
    use super::artifacts::histogram_outliers;
    let mut counts = vec![0i64; 40];
    counts[0] = 1;
    for c in counts.iter_mut().skip(20) {
        *c = 10;
    }
    // min 0, max 3999: 100 ms per bar.
    let (from, to, before, after) = histogram_outliers(Some(0), Some(3999), &counts).unwrap();
    assert_eq!((from, to, before, after), (2000, 4000, 1, 0));
    // Mirrored: the lone bar at the end.
    counts.reverse();
    let (from, to, before, after) = histogram_outliers(Some(0), Some(3999), &counts).unwrap();
    assert_eq!((from, to, before, after), (0, 2000, 0, 1));
    // No gap, too few bars or no times: nothing to cut.
    assert!(histogram_outliers(Some(0), Some(3999), &[5; 40]).is_none());
    assert!(histogram_outliers(Some(0), Some(10), &[1, 0, 0, 0, 0, 0, 9]).is_none());
    assert!(histogram_outliers(None, None, &[0; 40]).is_none());
}

/// `POST /api/reports` names the characters its PDF could not show (ADR 0068 addendum); a
/// report without such characters answers as before.
#[test]
fn report_result_names_uncovered_characters() {
    let none = crate::report::Uncovered::default();
    assert_eq!(
        super::report_result(7, &none),
        serde_json::json!({ "id": 7 })
    );
    let mut missing = crate::report::Uncovered::default();
    for c in "证据证".chars() {
        missing.add(c);
    }
    assert_eq!(
        super::report_result(8, &missing),
        serde_json::json!({
            "id": 8,
            "uncoveredChars": 3,
            "uncoveredSample": "证据",
            "uncoveredCodePoints": "U+8BC1, U+636E",
        })
    );
}
