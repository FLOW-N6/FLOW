//! API sweep against a real (copied) case, in-process (no socket). Ignored by default:
//!
//!     FLOWN6_BENCH_CASE=/path/to/copy/case.db \
//!       cargo test --release -p flown6-view --test real_case -- --ignored --nocapture
//!
//! `FLOWN6_BENCH_CASE` may also be a case folder with several exhibits. The case is opened like
//! the viewer does (the sidecar `case.notes.db` is written), so always point it at a copy.
//! Prints status, first and warm time per request (like `tools/perfgen/bench-real.mjs`) and
//! fails on any 5xx, on malformed input answered with anything but 4xx, and on paging
//! inconsistencies.
#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use std::time::Instant;
use tower::ServiceExt;

const T1: &str = "password";
const T3: &str = "zzzqqxx";

async fn call(r: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>, f64) {
    let t = Instant::now();
    let resp = r
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, body, t.elapsed().as_secs_f64() * 1000.0)
}

async fn json(r: &axum::Router, uri: &str) -> Value {
    let (s, b, _) = call(r, uri).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {}", String::from_utf8_lossy(&b));
    serde_json::from_slice(&b).unwrap()
}

async fn send(r: &axum::Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let resp = r
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(if body.is_null() {
                    Body::empty()
                } else {
                    Body::from(body.to_string())
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn info(b: &[u8]) -> String {
    match serde_json::from_slice::<Value>(b) {
        Ok(j) => {
            for k in [
                "total", "rows", "points", "lat", "messages", "entries", "nodes",
            ] {
                match j.get(k) {
                    Some(Value::Array(a)) => return format!("{k}={}", a.len()),
                    Some(v @ Value::Number(_)) => return format!("{k}={v}"),
                    _ => {}
                }
            }
            format!("{} KB", b.len() / 1024)
        }
        Err(_) => format!("{} B", b.len()),
    }
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs FLOWN6_BENCH_CASE (a copy of a real case)"]
async fn sweep() {
    let Ok(case) = std::env::var("FLOWN6_BENCH_CASE") else {
        eprintln!("FLOWN6_BENCH_CASE not set");
        return;
    };
    let filter = std::env::var("FLOWN6_BENCH_ONLY").ok();
    let t = Instant::now();
    let st = flown6_view::prepare(&flown6_view::ViewOptions::new(&case)).unwrap();
    let r = flown6_view::router(st);
    eprintln!("open: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    let meta = json(&r, "/api/meta").await;
    let total = meta["totals"]["artifacts"].as_i64().unwrap_or(0);
    let mut descs: Vec<&Value> = meta["descriptions"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    descs.sort_by_key(|d| -d["count"].as_i64().unwrap_or(0));
    let big = descs
        .first()
        .map(|d| d["id"].as_str().unwrap_or("").to_string());
    let big_n = descs
        .first()
        .map(|d| d["count"].as_i64().unwrap_or(0))
        .unwrap_or(0);
    let mid = match (meta["timeMin"].as_i64(), meta["timeMax"].as_i64()) {
        (Some(a), Some(b)) => Some((a + b) / 2),
        _ => None,
    };
    let exhibits: Vec<String> = meta["fall"]["exhibits"]
        .as_array()
        .or(meta["sources"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    e["id"]
                        .as_str()
                        .or(e["prefix"].as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    let threads = json(&r, "/api/threads?sort=messages.desc&limit=1").await;
    let thread = threads["rows"][0]["key"].as_str().map(enc);
    let field = json(
        &r,
        &format!(
            "/api/artifacts?limit=1&description={}",
            enc(big.as_deref().unwrap_or(""))
        ),
    )
    .await["rows"][0]["data"]
        .as_object()
        .and_then(|o| o.keys().next().cloned());
    eprintln!(
        "case: {total} records, {} descriptions, {} exhibits, largest {big:?} ({big_n}), field {field:?}",
        descs.len(),
        exhibits.len()
    );
    let half = total / 2;
    let mut cases: Vec<(String, String)> = vec![
        ("meta".into(), "/api/meta".into()),
        ("tree".into(), "/api/tree".into()),
        ("tree q".into(), format!("/api/tree?q={T1}")),
        ("list p1".into(), "/api/artifacts?limit=200".into()),
        (
            "list off 50%".into(),
            format!("/api/artifacts?limit=200&offset={half}"),
        ),
        (
            "list off 99%".into(),
            format!("/api/artifacts?limit=200&offset={}", total * 99 / 100),
        ),
        (
            "list defaults".into(),
            "/api/artifacts?limit=200&dedupe=1&fileOnce=1".into(),
        ),
        (
            "list defaults off 25%".into(),
            format!(
                "/api/artifacts?limit=200&dedupe=1&fileOnce=1&offset={}",
                total / 4
            ),
        ),
        (
            "list ts.asc".into(),
            "/api/artifacts?limit=200&sort=ts.asc".into(),
        ),
        (
            "list ts.desc off 50%".into(),
            format!("/api/artifacts?limit=200&sort=ts.desc&offset={half}"),
        ),
        (
            "sort type".into(),
            "/api/artifacts?limit=200&sort=description.asc".into(),
        ),
        (
            "sort path".into(),
            "/api/artifacts?limit=200&sort=path.asc".into(),
        ),
        (
            "sort path off 50%".into(),
            format!("/api/artifacts?limit=200&sort=path.desc&offset={half}"),
        ),
        (
            "sort sha".into(),
            "/api/artifacts?limit=200&sort=sha256.asc".into(),
        ),
        (
            "sort summary".into(),
            "/api/artifacts?limit=200&sort=summary.asc".into(),
        ),
        (
            "group comm".into(),
            "/api/artifacts?limit=200&group=communication".into(),
        ),
        (
            "cat media".into(),
            "/api/artifacts?limit=200&category=media".into(),
        ),
        (
            "hasMedia".into(),
            "/api/artifacts?limit=200&hasMedia=1".into(),
        ),
        (
            "deleted only".into(),
            "/api/artifacts?limit=200&deleted=only".into(),
        ),
        (
            "errors only".into(),
            "/api/artifacts?limit=200&errors=only".into(),
        ),
        (
            "tag none".into(),
            "/api/artifacts?limit=200&tagMode=none".into(),
        ),
        ("fts".into(), format!("/api/artifacts?limit=200&q={T1}")),
        (
            "fts defaults".into(),
            format!("/api/artifacts?limit=200&q={T1}&dedupe=1&fileOnce=1"),
        ),
        (
            "fts none".into(),
            format!("/api/artifacts?limit=200&q={T3}"),
        ),
        (
            "fts sort path".into(),
            format!("/api/artifacts?limit=200&q={T1}&sort=path.asc"),
        ),
        (
            "content".into(),
            format!("/api/artifacts?limit=200&f.summary={T1}&dedupe=1&fileOnce=1"),
        ),
        (
            "content none".into(),
            format!("/api/artifacts?limit=200&f.summary={T3}"),
        ),
        (
            "path filter".into(),
            "/api/artifacts?limit=200&f.path=Users".into(),
        ),
        ("hist".into(), "/api/artifacts/histogram?buckets=36".into()),
        (
            "hist defaults".into(),
            "/api/artifacts/histogram?buckets=36&dedupe=1&fileOnce=1".into(),
        ),
        (
            "hist fts".into(),
            format!("/api/artifacts/histogram?buckets=36&q={T1}"),
        ),
        ("threads".into(), "/api/threads?limit=200".into()),
        (
            "threads participants".into(),
            "/api/threads?limit=200&sort=participants.asc".into(),
        ),
        (
            "threads fts".into(),
            format!("/api/threads?limit=200&q={T1}"),
        ),
        ("tl p1".into(), "/api/timeline/events?limit=200".into()),
        (
            "tl off 50%".into(),
            format!("/api/timeline/events?limit=200&offset={half}"),
        ),
        (
            "tl ts.asc".into(),
            "/api/timeline/events?limit=200&sort=ts.asc".into(),
        ),
        (
            "tl field".into(),
            "/api/timeline/events?limit=200&sort=field.asc".into(),
        ),
        (
            "tl fts".into(),
            format!("/api/timeline/events?limit=200&q={T1}"),
        ),
        (
            "tl defaults".into(),
            "/api/timeline/events?limit=200&dedupe=1&fileOnce=1".into(),
        ),
        ("lanes".into(), "/api/timeline/lanes?buckets=140".into()),
        (
            "lanes fts".into(),
            format!("/api/timeline/lanes?buckets=140&q={T1}"),
        ),
        ("per day".into(), "/api/timeline?bucket=day".into()),
        ("map".into(), "/api/locations".into()),
        ("files root".into(), "/api/files".into()),
        (
            "files search".into(),
            format!("/api/files?q={T1}&recursive=true&limit=200"),
        ),
        ("folder counts".into(), "/api/folders/counts".into()),
        ("relations".into(), "/api/relations".into()),
        (
            "relations top".into(),
            "/api/relations?mode=top&level=identifier".into(),
        ),
        ("stacks".into(), "/api/stacks".into()),
        ("record mid".into(), format!("/api/artifacts/{half}")),
        ("record raw".into(), format!("/api/artifacts/{half}/raw")),
        (
            "record dups".into(),
            format!("/api/artifacts/{half}/duplicates"),
        ),
        ("tags".into(), "/api/tags".into()),
        ("notes".into(), "/api/notes".into()),
        ("bookmarks".into(), "/api/bookmarks".into()),
        ("reports".into(), "/api/reports".into()),
        ("activity".into(), "/api/activity".into()),
        ("lists".into(), "/api/lists".into()),
        ("similarity".into(), "/api/similarity".into()),
        ("map config".into(), "/api/map/config".into()),
        ("map status".into(), "/api/map/status".into()),
        ("verification".into(), "/api/verification".into()),
        (
            "csv export fts".into(),
            format!("/api/artifacts/export.csv?q={T1}"),
        ),
    ];
    if let Some(b) = &big {
        let b = enc(b);
        cases.push((
            "list largest".into(),
            format!("/api/artifacts?limit=200&description={b}"),
        ));
        cases.push((
            "list largest off 90%".into(),
            format!(
                "/api/artifacts?limit=200&description={b}&offset={}",
                big_n * 9 / 10
            ),
        ));
        cases.push((
            "tl largest".into(),
            format!("/api/timeline/events?limit=200&description={b}"),
        ));
        if let Some(f) = &field {
            let f = enc(f);
            cases.push((
                "sort d.field".into(),
                format!("/api/artifacts?limit=200&description={b}&sort=d.{f}.asc"),
            ));
            cases.push((
                "sort d.field off 50%".into(),
                format!(
                    "/api/artifacts?limit=200&description={b}&sort=d.{f}.desc&offset={}",
                    big_n / 2
                ),
            ));
            cases.push((
                "sort all d.field".into(),
                format!("/api/artifacts?limit=200&sort=d.{f}.asc"),
            ));
        }
    }
    if let Some(m) = mid {
        let d = 15 * 86_400_000;
        cases.push((
            "period 30d".into(),
            format!("/api/artifacts?limit=200&from={}&to={}", m - d, m + d),
        ));
        cases.push((
            "tl period".into(),
            format!("/api/timeline/events?limit=200&from={}&to={}", m - d, m + d),
        ));
    }
    if let Some(th) = &thread {
        cases.push(("thread".into(), format!("/api/thread?key={th}")));
        cases.push((
            "thread msgs".into(),
            format!("/api/thread/messages?key={th}"),
        ));
        cases.push((
            "thread att".into(),
            format!("/api/thread/attachments?key={th}"),
        ));
    }
    if let Some(e) = exhibits.get(exhibits.len() / 2) {
        let e = enc(e);
        cases.push((
            "exhibit".into(),
            format!("/api/artifacts?limit=200&sources={e}"),
        ));
        cases.push(("exhibit tree".into(), format!("/api/tree?sources={e}")));
        cases.push(("exhibit files".into(), format!("/api/files?dir={e}")));
    }
    // Deep page of a data-field sort: page 1 starts the full order in the background, so a later
    // deep page (after the user has looked at page 1 for a moment) reads it from the cache.
    if let (Some(b), Some(f)) = (&big, &field)
        && filter.as_deref().is_none_or(|x| "bg sort".contains(x))
    {
        // The case hash settling changes the revision (and with it every cache key): wait for it.
        for _ in 0..600 {
            if json(&r, "/api/meta").await["caseSha256Pending"] != Value::Bool(true) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        let base = format!(
            "/api/artifacts?limit=200&description={}&sort=d.{}.asc",
            enc(b),
            enc(f)
        );
        let (_, _, p1) = call(&r, &base).await;
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        let (s, _, deep) = call(&r, &format!("{base}&offset={}", big_n / 2)).await;
        eprintln!(
            "bg sort: page 1 {p1:.0} ms, deep page 8 s later {} {deep:.0} ms",
            s.as_u16()
        );
        // A deep page soon after page 1 waits for the running pass instead of sorting again.
        let base = base.replace(".asc", ".desc");
        let (_, _, p1) = call(&r, &base).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let (s, _, deep) = call(&r, &format!("{base}&offset={}", big_n / 2)).await;
        eprintln!(
            "bg sort: page 1 {p1:.0} ms, deep page 0.5 s later {} {deep:.0} ms",
            s.as_u16()
        );
    }
    let mut failures = Vec::new();
    for (name, uri) in &cases {
        if filter.as_deref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let mut runs = Vec::new();
        let mut last = (StatusCode::OK, Vec::new());
        for _ in 0..3 {
            let (s, b, ms) = call(&r, uri).await;
            runs.push(ms);
            last = (s, b);
        }
        let mut warm = runs[1..].to_vec();
        warm.sort_by(f64::total_cmp);
        let flag = if runs[0] > 1000.0 {
            " !!"
        } else if runs[0] > 300.0 {
            " !"
        } else {
            ""
        };
        let detail = if last.0.is_success() {
            info(&last.1)
        } else {
            String::from_utf8_lossy(&last.1).chars().take(120).collect()
        };
        eprintln!(
            "{name:<24} {:>4} {:>9.1} ms {:>9.1} ms  {detail}{flag}",
            last.0.as_u16(),
            runs[0],
            warm[0]
        );
        if last.0.is_server_error() {
            failures.push(format!("{name}: {} {uri}", last.0));
        }
    }

    // Media: thumbnail and a byte range of the first record with media.
    let with_media = json(&r, "/api/artifacts?limit=1&hasMedia=1").await;
    if let Some(sha) = with_media["rows"][0]["media"][0]["sha256"].as_str() {
        let (s, b, ms) = call(&r, &format!("/media/{sha}/thumb")).await;
        eprintln!("media thumb: {} {} B {ms:.1} ms", s.as_u16(), b.len());
        let resp = r
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/media/{sha}"))
                    .header("range", "bytes=0-99")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let (status, range) = (resp.status(), resp.headers().get("content-range").cloned());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        eprintln!(
            "media range: {} {range:?} {} B",
            status.as_u16(),
            body.len()
        );
        if status == StatusCode::PARTIAL_CONTENT && body.len() != 100 {
            failures.push(format!("media range returned {} bytes", body.len()));
        }
        if s.is_server_error() || status.is_server_error() {
            failures.push(format!("media: {s} / {status}"));
        }
    }

    // A slow request (full order of an uncached sort) must not hold up small ones.
    let slow_uri = format!("/api/artifacts?limit=200&sort=d.url.desc&offset={half}");
    let slow = {
        let r = r.clone();
        tokio::spawn(async move { call(&r, &slow_uri).await.2 })
    };
    let mut small = Vec::new();
    for uri in [
        "/api/tags",
        "/api/artifacts?limit=50",
        "/api/tree",
        "/api/artifacts/1",
    ] {
        for _ in 0..3 {
            small.push(call(&r, uri).await.2);
        }
    }
    let slow_ms = slow.await.unwrap();
    let worst = small.iter().cloned().fold(0.0, f64::max);
    eprintln!("concurrency: slow request {slow_ms:.0} ms, small ones at most {worst:.1} ms");
    if worst > 1000.0 {
        failures.push(format!(
            "small requests blocked by a slow one: {worst:.0} ms"
        ));
    }

    // Paging: consecutive pages must not overlap, and the count must not depend on the page.
    for base in [
        "/api/artifacts?limit=50&sort=path.asc".to_string(),
        "/api/artifacts?limit=50&sort=ts.asc".to_string(),
        "/api/artifacts?limit=50&dedupe=1&fileOnce=1".to_string(),
        format!("/api/artifacts?limit=50&q={T1}"),
        "/api/timeline/events?limit=50".to_string(),
    ] {
        let a = json(&r, &base).await;
        let b = json(&r, &format!("{base}&offset=50")).await;
        let ids = |v: &Value| -> Vec<String> {
            v["rows"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| format!("{}|{}", x["id"], x["field"]))
                        .collect()
                })
                .unwrap_or_default()
        };
        let (ia, ib) = (ids(&a), ids(&b));
        if ia.iter().any(|x| ib.contains(x)) {
            failures.push(format!("pages overlap: {base}"));
        }
        if a.get("total").is_some() && a["total"] != b["total"] {
            failures.push(format!("total differs between pages: {base}"));
        }
    }

    // Writes: tag, assign, filter, comment, unassign, delete (sidecar of the copy).
    let name = format!("sweep-{}", std::process::id());
    let tag = send(&r, "POST", "/api/tags", serde_json::json!({ "name": name })).await;
    let tag_id = tag.1["id"].as_i64().unwrap();
    let target = format!("a:{half}");
    let s = send(
        &r,
        "POST",
        "/api/tags",
        serde_json::json!({ "targets": [target], "tagId": tag_id }),
    )
    .await;
    assert_eq!(s.0, StatusCode::NO_CONTENT, "{:?}", s.1);
    let t = Instant::now();
    let tagged = json(
        &r,
        &format!("/api/artifacts?limit=5&tagMode=with&tags={tag_id}"),
    )
    .await;
    eprintln!(
        "tag filter: {:.1} ms total={}",
        t.elapsed().as_secs_f64() * 1000.0,
        tagged["total"]
    );
    assert_eq!(tagged["total"], 1, "{tagged}");
    let n = send(
        &r,
        "POST",
        "/api/notes",
        serde_json::json!({ "target": target, "text": "sweep", "tagId": tag_id }),
    )
    .await;
    assert!(n.0.is_success(), "{:?}", n.1);
    let notes = json(&r, &format!("/api/notes?target={}", enc(&target))).await;
    assert!(!notes["notes"].as_array().unwrap().is_empty(), "{notes}");
    let s = send(
        &r,
        "POST",
        "/api/tags",
        serde_json::json!({ "targets": [target], "tagId": tag_id, "on": false }),
    )
    .await;
    assert_eq!(
        s.0,
        StatusCode::CONFLICT,
        "comment hangs on the tag: {:?}",
        s.1
    );
    // Deleting the whole tag would delete the comment too: only with confirmation.
    let s = send(&r, "DELETE", &format!("/api/tags/{tag_id}"), Value::Null).await;
    assert_eq!(s.0, StatusCode::CONFLICT, "{:?}", s.1);
    assert_eq!(s.1["code"], "comments", "{:?}", s.1);
    let s = send(
        &r,
        "DELETE",
        &format!("/api/tags/{tag_id}?deleteComments=true"),
        Value::Null,
    )
    .await;
    assert_eq!(s.0, StatusCode::NO_CONTENT, "{:?}", s.1);
    let after = json(
        &r,
        &format!("/api/artifacts?limit=5&tagMode=with&tags={tag_id}"),
    )
    .await;
    assert_eq!(after["total"], 0, "{after}");
    for (m, uri, body) in [
        ("POST", "/api/tags", serde_json::json!({ "name": "" })),
        (
            "POST",
            "/api/tags",
            serde_json::json!({ "targets": ["x"], "tagId": 1 }),
        ),
        (
            "POST",
            "/api/tags",
            serde_json::json!({ "targets": ["a:-1"], "tagId": 1 }),
        ),
        (
            "POST",
            "/api/notes",
            serde_json::json!({ "target": "a:1", "text": "" }),
        ),
        (
            "POST",
            "/api/bookmarks",
            serde_json::json!({ "target": "zz" }),
        ),
        ("POST", "/api/reports", serde_json::json!({ "tagIds": [] })),
        ("DELETE", "/api/tags/999999999", Value::Null),
        ("DELETE", "/api/notes/999999999", Value::Null),
        (
            "POST",
            "/api/agent/sql",
            serde_json::json!({ "sql": "DELETE FROM artifacts" }),
        ),
        (
            "POST",
            "/api/agent/sql",
            serde_json::json!({ "sql": "SELECT 1; DELETE FROM artifacts" }),
        ),
        (
            "POST",
            "/api/agent/sql",
            serde_json::json!({ "sql": "WITH x AS (SELECT 1) DELETE FROM artifacts" }),
        ),
        (
            "POST",
            "/api/agent/sql",
            serde_json::json!({ "sql": "SELECT * FROM notes.tags" }),
        ),
    ] {
        let s = send(&r, m, uri, body.clone()).await;
        eprintln!(
            "write probe {m} {uri} {body}: {} {}",
            s.0.as_u16(),
            s.1.to_string().chars().take(90).collect::<String>()
        );
        if s.0.is_server_error() {
            failures.push(format!("write probe {m} {uri} {body}: {}", s.0));
        }
    }

    // Malformed input: never a 5xx.
    for uri in [
        "/api/artifacts?limit=-1",
        "/api/artifacts?limit=abc",
        "/api/artifacts?offset=-5",
        "/api/artifacts?offset=99999999999999999999",
        "/api/artifacts?sort=d.%5C.asc",
        "/api/artifacts?sort=nonsense.desc",
        "/api/artifacts?sort=d.x%22%29%3B--.asc",
        "/api/artifacts?q=%22",
        "/api/artifacts?q=NEAR(",
        "/api/artifacts?q=a%20OR",
        "/api/artifacts?q=*",
        "/api/artifacts?f.summary=%25",
        "/api/artifacts?f.d.x%5C=1",
        "/api/artifacts?from=abc&to=1",
        "/api/artifacts?from=@1..x",
        "/api/artifacts?tags=a,b",
        "/api/artifacts?lists=x",
        "/api/artifacts/histogram?buckets=0",
        "/api/artifacts/histogram?buckets=100000000",
        "/api/timeline/lanes?buckets=-3",
        "/api/timeline/lanes?buckets=100000000",
        "/api/timeline?bucket=century",
        "/api/artifacts/0",
        "/api/artifacts/-1",
        "/api/artifacts/abc",
        "/api/artifacts/99999999999/raw",
        "/api/thread?key=",
        "/api/thread?key=a%7Cb",
        "/api/thread/messages?key=nokey",
        "/api/files?dir=../../etc",
        "/api/files/content?path=../../../../etc/passwd",
        "/api/files/versions?path=",
        "/media/zz",
        "/media/../../etc/passwd",
        "/media/0000000000000000000000000000000000000000000000000000000000000000",
        "/media/0000000000000000000000000000000000000000000000000000000000000000/thumb",
        "/media/0000000000000000000000000000000000000000000000000000000000000000/frame/-1",
        "/api/map/local/99/1/1",
        "/api/map/local/1/9/9",
        "/api/relations/evidence?a=x&b=y",
        "/api/reports/999999/file",
        "/api/folders/counts?paths=%00",
    ] {
        let (s, b, ms) = call(&r, uri).await;
        eprintln!(
            "probe {uri:<60} {} {:.0} ms {}",
            s.as_u16(),
            ms,
            String::from_utf8_lossy(&b)
                .chars()
                .take(90)
                .collect::<String>()
        );
        if s.is_server_error() {
            failures.push(format!("probe {uri}: {s} {}", String::from_utf8_lossy(&b)));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
