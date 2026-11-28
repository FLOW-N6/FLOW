//! Relations via the HTTP API (ADR 0030): excerpts, evidence and curation on an
//! invented case with messages, calls, e-mails, address book and locations.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/relations_demo.rs"]
mod relations_demo;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    router: axum::Router,
    state: flown6_view::AppRef,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let case = dir.path().join("case.db");
    relations_demo::build(&case);
    let mut opts = flown6_view::ViewOptions::new(&case);
    opts.author = Some("Prüferin".into());
    let state = flown6_view::prepare(&opts).unwrap();
    Fixture {
        _dir: dir,
        router: flown6_view::router(state.clone()),
        state,
    }
}

async fn send(r: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> Value {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, v) = send(r, req).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

fn node<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
    v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id)
}

fn edge<'a>(v: &'a Value, a: &str, b: &str) -> Option<&'a Value> {
    v["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| (e["a"] == a && e["b"] == b) || (e["a"] == b && e["b"] == a))
}

const ZEPH: &str = "person:mail:zephyrine@example.org";
const USER: &str = "person:nutzer";

#[tokio::test]
async fn focus_shows_device_user_persons_and_places() {
    let f = fixture();
    let v = post(&f.router, "/api/relations", json!({})).await;
    assert_eq!(v["level"], "person");
    assert_eq!(node(&v, "geraet").unwrap()["focus"], json!(["device"]));
    assert_eq!(node(&v, USER).unwrap()["enriched"], true);
    // Zephyrine: two numbers and an address from the address book are one person.
    let z = node(&v, ZEPH).expect("person from the address book");
    assert_eq!(z["label"], "Zephyrine Moss");
    assert_eq!(z["members"].as_array().unwrap().len(), 3);
    let e = edge(&v, ZEPH, USER).unwrap();
    // 46 direct, in the group 3 incoming and 3 outgoing (to each participant).
    assert_eq!(e["kinds"]["message"], 46 + 3 + 3);
    assert_eq!(e["kinds"]["call"], 7);
    // At most three places per device in focus; two neighbouring grid cells are one place.
    let places: Vec<&Value> = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["type"] == "place")
        .collect();
    assert_eq!(places.len(), 3, "{v}");
    assert_eq!(places[0]["weight"], 52);
    // Identifier level: numbers stay nodes and hang on the person.
    let k = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "neighbors", "level": "identifier", "ids": [ZEPH], "limit": 10 }),
    )
    .await;
    assert_eq!(k["more"], 3);
    // `kennung`: the identifier level as spelled by older viewers, still accepted.
    let old = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "neighbors", "level": "kennung", "ids": [ZEPH], "limit": 10 }),
    )
    .await;
    assert_eq!(old, k);
    assert_eq!(k["level"], "identifier");
    assert_eq!(
        node(&k, "tel:+9995550107").unwrap()["secondary"],
        "Zephyrine Moss"
    );
    // The same number in two entries with different names stays an identifier of its own.
    let s = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "search", "q": "0190" }),
    )
    .await;
    assert!(node(&s, "tel:+9995550190").is_some(), "{s}");
    // Country codes are not guessed.
    let n = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "search", "q": "ilvy" }),
    )
    .await;
    assert_eq!(n["nodes"][0]["members"][1]["id"], "tel:09995550155", "{n}");
}

#[tokio::test]
async fn filters_time_range_and_evidence() {
    let f = fixture();
    // Global filter: calls only.
    let calls = post(
        &f.router,
        "/api/relations",
        json!({ "query": { "category": "calls" }, "mode": "top" }),
    )
    .await;
    let e = edge(&calls, ZEPH, USER).unwrap();
    assert_eq!(e["kinds"], json!({ "call": 7 }));
    assert_eq!(e["backward"], 7, "outgoing: user → Zephyrine");
    // Time range of the view.
    let t = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "from": relations_demo::T0, "to": relations_demo::T0 + 3_600_000 }),
    )
    .await;
    assert_eq!(edge(&t, ZEPH, USER).unwrap()["total"], 2);
    // Evidence: paged, newest first, with the record.
    let ev = post(
        &f.router,
        "/api/relations/evidence",
        json!({ "ids": [USER, ZEPH], "limit": 5, "offset": 5 }),
    )
    .await;
    assert_eq!(ev["total"], 52 + 7);
    assert_eq!(ev["rows"].as_array().unwrap().len(), 5);
    assert!(ev["rows"][0]["ts"].as_i64() >= ev["rows"][1]["ts"].as_i64());
    assert!(ev["rows"][0]["data"].is_object());
    assert_eq!(ev["threads"][0]["count"], 46);
    let only = post(
        &f.router,
        "/api/relations/evidence",
        json!({ "ids": ["mail:quill@example.org", ZEPH], "kind": "email" }),
    )
    .await;
    assert_eq!(only["total"], 10);
    assert_eq!(only["rows"][0]["descriptionId"], relations_demo::MAIL);
}

#[tokio::test]
async fn curation_is_stored_logged_and_reversible() {
    let f = fixture();
    let cur = |body: Value| post(&f.router, "/api/relations/curation", body);
    cur(json!({ "op": "entity", "id": "tel:+9995550177", "label": "Unbekannter Anrufer", "note": "prüfen", "focus": "pin" })).await;
    let v = post(&f.router, "/api/relations", json!({})).await;
    let n = node(&v, "tel:+9995550177").expect("pinned is in focus");
    assert_eq!(n["customLabel"], "Unbekannter Anrufer");
    assert_eq!(n["focus"], json!(["pinned"]));
    // Merging: the ambiguous number belongs to Zephyrine.
    cur(json!({ "op": "merge", "member": "tel:+9995550190", "target": ZEPH })).await;
    let v = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "nodes", "ids": [ZEPH] }),
    )
    .await;
    assert_eq!(v["nodes"][0]["members"].as_array().unwrap().len(), 4);
    // Detach, hide, exclude.
    cur(json!({ "op": "detach", "member": "tel:+9995550108" })).await;
    cur(json!({ "op": "hide", "a": USER, "b": "tel:+9995550108" })).await;
    cur(json!({ "op": "entity", "id": "tel:+9995550166", "focus": "exclude" })).await;
    let v = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "limit": 200 }),
    )
    .await;
    assert!(edge(&v, USER, "tel:+9995550108").is_none());
    assert!(node(&v, "tel:+9995550166").is_none() && node(&v, "person:tel:+9995550166").is_none());
    assert_eq!(
        edge(&v, ZEPH, USER).unwrap()["kinds"].get("call"),
        Some(&json!(2))
    );
    // Everything back: initial state.
    cur(json!({ "op": "unmerge", "member": "tel:+9995550190" })).await;
    cur(json!({ "op": "unmerge", "member": "tel:+9995550108" })).await;
    cur(json!({ "op": "unhide", "a": USER, "b": "tel:+9995550108" })).await;
    cur(json!({ "op": "entity", "id": "tel:+9995550166", "focus": null })).await;
    let c = cur(json!({ "op": "entity", "id": "tel:+9995550177", "label": null, "note": "", "focus": null })).await;
    assert_eq!(c, json!({ "entities": [], "merges": [], "hidden": [] }));
    let v = post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "limit": 200 }),
    )
    .await;
    assert_eq!(edge(&v, ZEPH, USER).unwrap()["kinds"]["call"], 7);
    // Log and rejection of invalid input.
    let req = Request::get("/api/activity?limit=50")
        .body(Body::empty())
        .unwrap();
    let (_, log) = send(&f.router, req).await;
    let actions: Vec<&str> = log["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["action"].as_str().unwrap())
        .collect();
    for a in [
        "relation.label",
        "relation.pin",
        "relation.merge",
        "relation.detach",
        "relation.hide",
        "relation.exclude",
        "relation.unmerge",
        "relation.unhide",
        "relation.include",
    ] {
        assert!(actions.contains(&a), "{a} missing: {actions:?}");
    }
    let bad = Request::post("/api/relations/curation")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "op": "merge", "member": "geraet", "target": ZEPH }).to_string(),
        ))
        .unwrap();
    assert_eq!(send(&f.router, bad).await.0, StatusCode::BAD_REQUEST);
}

/// G11: warming up (on hovering the Relations entry) builds the facts in the background; the
/// view then reads nothing anew. A read-only POST answered with 202.
#[tokio::test]
async fn warm_up_builds_the_facts_before_the_view_asks() {
    let f = fixture();
    let read = || f.state.relations.rows_read();
    assert_eq!(read(), 0);
    let req = Request::post("/api/relations/warm")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "query": {} }).to_string()))
        .unwrap();
    assert_eq!(send(&f.router, req).await.0, StatusCode::ACCEPTED);
    let mut n = 0;
    for _ in 0..500 {
        n = read();
        if n > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(n > 0, "warm-up read nothing");
    // The view waits for a running warm-up and then takes its facts.
    post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "limit": 200 }),
    )
    .await;
    let after = read();
    post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "limit": 200 }),
    )
    .await;
    assert_eq!(read(), after);
    assert!(flown6_view::relations::chat_rows(&f.state).is_some_and(|n| n > 0));
}

/// A different scope or time range reads nothing anew: the facts come from the rows already read
/// per description – with the same answers as a viewer that reads only this selection.
#[tokio::test]
async fn scope_and_range_change_read_nothing_again() {
    let f = fixture();
    let read = || f.state.relations.rows_read();
    let t0 = relations_demo::T0;
    let day = 86_400_000i64;
    post(
        &f.router,
        "/api/relations",
        json!({ "mode": "top", "limit": 200 }),
    )
    .await;
    let all = read();
    assert!(all > 0);
    for query in [
        json!({ "description": relations_demo::SMS }),
        json!({ "category": "calls" }),
        json!({ "descriptions": format!("{},{}", relations_demo::MAIL, relations_demo::PLACES) }),
        json!({ "group": "communication" }),
        json!({ "from": t0 + day, "to": t0 + 2 * day }),
        json!({ "description": relations_demo::SMS, "from": t0, "to": t0 + day }),
        json!({ "to": t0 + 5 * 3_600_000 }),
    ] {
        let fresh = fixture();
        for level in ["person", "identifier"] {
            let body = json!({ "query": query, "mode": "top", "limit": 200, "level": level });
            let got = post(&f.router, "/api/relations", body.clone()).await;
            assert_eq!(read(), all, "read anew for {query}");
            assert_eq!(
                got,
                post(&fresh.router, "/api/relations", body).await,
                "{query} {level}"
            );
            for e in got["edges"].as_array().unwrap() {
                let body = json!({ "query": query, "ids": [e["a"], e["b"]], "level": level, "limit": 200 });
                assert_eq!(
                    post(&f.router, "/api/relations/evidence", body.clone()).await,
                    post(&fresh.router, "/api/relations/evidence", body).await,
                    "Belege {query} {level} {e}"
                );
            }
        }
        // The fresh viewer has only read what the selection needs (without a time range).
        assert!(fresh.state.relations.rows_read() <= all, "{query}");
    }
    assert_eq!(read(), all);
}

/// If the selection depends on the sidecar (filter by tags), the rows read expire with every
/// change to it: the answer follows the tags, in both directions.
#[tokio::test]
async fn tag_changes_invalidate_read_rows() {
    let f = fixture();
    let read = || f.state.relations.rows_read();
    let ask = || {
        post(
            &f.router,
            "/api/relations",
            json!({ "query": { "tagMode": "any" }, "mode": "top", "limit": 200 }),
        )
    };
    let tag = post(
        &f.router,
        "/api/tags",
        json!({ "name": "relevant", "color": "#3b82f6" }),
    )
    .await;
    let set = |on: bool| {
        let req = Request::post("/api/tags")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "targets": ["a:12", "a:118", "a:125", "a:140", "a:160"], "tagId": tag["id"], "on": on, "deleteComments": true })
                    .to_string(),
            ))
            .unwrap();
        send(&f.router, req)
    };
    let none = ask().await;
    assert_eq!(none["messages"], 0, "{none}");
    let before = read();
    // Unchanged sidecar: the same request and a different scope read nothing.
    ask().await;
    post(
        &f.router,
        "/api/relations",
        json!({ "query": { "tagMode": "any", "description": relations_demo::SMS } }),
    )
    .await;
    assert_eq!(read(), before);
    assert_eq!(set(true).await.0, StatusCode::NO_CONTENT);
    let tagged = ask().await;
    assert!(read() > before, "read anew after the change");
    assert_ne!(tagged, none);
    assert!(tagged["messages"].as_i64().unwrap() > 0, "{tagged}");
    assert_eq!(set(false).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ask().await, none);
}

// ── Fixed expectations over many request forms ──
//
// `support/relations_expected.txt` holds the SHA-256 of the response per request (keys sorted).
// Recorded with the version that held one fact per message and participant; every later
// version must return the same answers. Re-record (only for an intended change of the
// answers): `FLOWN6_RECORD_RELATIONS=1 cargo test -p flown6-view --test relations`.

fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                canonical(&o[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

struct Recorder<'a> {
    router: &'a axum::Router,
    lines: Vec<String>,
    /// Responses for inspection in case of a deviation.
    bodies: Vec<String>,
}

impl Recorder<'_> {
    async fn ask(&mut self, phase: &str, uri: &str, body: Value) -> Value {
        let v = post(self.router, uri, body.clone()).await;
        let mut text = String::new();
        canonical(&v, &mut text);
        let label = format!("{phase} {uri} {body}");
        self.lines.push(format!(
            "{} {label}",
            flown6_catalog::sha256_hex(text.as_bytes())
        ));
        self.bodies.push(text);
        v
    }

    /// Excerpts of all kinds, plus the evidence of every connection of the level.
    async fn sweep(&mut self, phase: &str, query: Value, range: Value) {
        let with = |mut body: Value| {
            body["query"] = query.clone();
            for k in ["from", "to"] {
                if !range[k].is_null() {
                    body[k] = range[k].clone();
                }
            }
            body
        };
        let other = "person:tel:+9995550111";
        for level in ["person", "identifier"] {
            let all = self
                .ask(
                    phase,
                    "/api/relations",
                    with(json!({ "mode": "top", "level": level, "limit": 200 })),
                )
                .await;
            for body in [
                json!({}),
                json!({ "mode": "focus" }),
                json!({ "mode": "top" }),
                json!({ "mode": "top", "limit": 3 }),
                json!({ "mode": "neighbors", "ids": [USER] }),
                json!({ "mode": "neighbors", "ids": [USER], "limit": 3, "offset": 2, "have": ["geraet", ZEPH] }),
                json!({ "mode": "neighbors", "ids": [ZEPH], "limit": 500 }),
                json!({ "mode": "neighbors", "ids": ["geraet"], "limit": 4, "offset": 1 }),
                json!({ "mode": "neighbors", "ids": ["tel:+9995550107"], "limit": 50 }),
                json!({ "mode": "neighbors", "ids": ["gibt-es-nicht"] }),
                json!({ "mode": "path", "ids": ["geraet", "mail:quill@example.org"] }),
                json!({ "mode": "path", "ids": ["mail:quill@example.org", other] }),
                json!({ "mode": "path", "ids": [ZEPH, "tel:+9995550177"] }),
                json!({ "mode": "path", "ids": [USER, "gibt-es-nicht"] }),
                json!({ "mode": "common", "ids": [USER, ZEPH] }),
                json!({ "mode": "common", "ids": [ZEPH, other, "person:tel:+9995550123"] }),
                json!({ "mode": "common", "ids": ["geraet", "mail:quill@example.org"] }),
                json!({ "mode": "nodes", "ids": [USER, "gibt-es-nicht", ZEPH, "geraet", "tel:+9995550190"] }),
                json!({ "mode": "search", "q": "moss" }),
                json!({ "mode": "search", "q": "999555" }),
                json!({ "mode": "search", "q": "example.org" }),
                json!({ "mode": "search", "q": "" }),
            ] {
                let mut body = with(body);
                body["level"] = json!(level);
                self.ask(phase, "/api/relations", body).await;
            }
            let edges = all["edges"].as_array().cloned().unwrap_or_default();
            for e in &edges {
                let pair = json!([e["a"], e["b"]]);
                let base = with(json!({ "ids": pair, "level": level }));
                let mut limit = base.clone();
                limit["limit"] = json!(200);
                self.ask(phase, "/api/relations/evidence", limit).await;
                let mut page = with(json!({ "ids": [e["b"], e["a"]], "level": level }));
                page["limit"] = json!(3);
                page["offset"] = json!(2);
                self.ask(phase, "/api/relations/evidence", page).await;
                for kind in e["kinds"]
                    .as_object()
                    .map(|k| k.keys())
                    .into_iter()
                    .flatten()
                {
                    let mut only = base.clone();
                    only["kind"] = json!(kind);
                    only["limit"] = json!(7);
                    self.ask(phase, "/api/relations/evidence", only).await;
                }
            }
            // No connection and unknown entity.
            for ids in [
                json!(["geraet", "mail:quill@example.org"]),
                json!([USER, "gibt-es-nicht"]),
            ] {
                self.ask(
                    phase,
                    "/api/relations/evidence",
                    with(json!({ "ids": ids, "level": level })),
                )
                .await;
            }
        }
    }
}

#[tokio::test]
async fn responses_match_recorded_expectations() {
    recorded(false).await;
    // The same answers when the facts are read in ID sections on several connections
    // (the rule for large cases; forced here).
    flown6_view::relations::set_split_min_rows(0);
    recorded(true).await;
    rebuilt_facts_keep_answers().await;
    flown6_view::relations::set_split_min_rows(20_000);
}

/// If the facts of a selection drop out of the cache and are created anew (read in sections,
/// so with different numbering), cached graphs no longer apply.
async fn rebuilt_facts_keep_answers() {
    let f = fixture();
    let t0 = relations_demo::T0;
    let asks = [
        (
            "/api/relations",
            json!({ "mode": "top", "limit": 200, "level": "identifier", "from": t0, "to": t0 + 2 * 86_400_000 }),
        ),
        (
            "/api/relations/evidence",
            json!({ "ids": [USER, ZEPH], "limit": 200, "from": t0, "to": t0 + 2 * 86_400_000 }),
        ),
        (
            "/api/relations/evidence",
            json!({ "ids": ["tel:+9995550111", USER], "level": "identifier", "limit": 200 }),
        ),
    ];
    let mut first = vec![];
    for (uri, body) in &asks {
        first.push(post(&f.router, uri, body.clone()).await);
    }
    for round in 0..4 {
        // Four other selections evict the facts of the first.
        for query in [
            json!({ "category": "calls" }),
            json!({ "description": relations_demo::SMS }),
            json!({ "q": "Bergtour" }),
            json!({ "description": relations_demo::MAIL }),
        ] {
            post(&f.router, "/api/relations", json!({ "query": query })).await;
        }
        for ((uri, body), want) in asks.iter().zip(&first) {
            assert_eq!(
                &post(&f.router, uri, body.clone()).await,
                want,
                "Runde {round}: {uri} {body}"
            );
        }
    }
}

async fn recorded(split: bool) {
    let f = fixture();
    let mut r = Recorder {
        router: &f.router,
        lines: vec![],
        bodies: vec![],
    };
    let t0 = relations_demo::T0;
    let day = 86_400_000i64;
    let none = json!({});
    r.sweep("alle", json!({}), none.clone()).await;
    for (name, range) in [
        ("stunde", json!({ "from": t0, "to": t0 + 3_600_000 })),
        (
            "gruppe-tag",
            json!({ "from": t0 + day, "to": t0 + 2 * day }),
        ),
        ("ab", json!({ "from": t0 + day + 1_800_000 })),
        ("bis", json!({ "to": t0 + 5 * 3_600_000 })),
        ("leer", json!({ "from": t0 - 10 * day, "to": t0 - 9 * day })),
    ] {
        r.sweep(name, json!({}), range).await;
    }
    for (name, query) in [
        ("anrufe", json!({ "category": "calls" })),
        ("sms", json!({ "description": relations_demo::SMS })),
        (
            "mail+orte",
            json!({ "descriptions": format!("{},{}", relations_demo::MAIL, relations_demo::PLACES) }),
        ),
        ("kommunikation", json!({ "group": "communication" })),
        ("volltext", json!({ "q": "Bergtour" })),
        (
            "filter-zeit",
            json!({ "from": t0 + day, "to": t0 + 2 * day }),
        ),
        (
            "filter-feld",
            json!({ "description": relations_demo::SMS, "f.d.sender": "0107" }),
        ),
    ] {
        r.sweep(name, query, none.clone()).await;
    }
    r.sweep(
        "filter+zeitraum",
        json!({ "description": relations_demo::SMS }),
        json!({ "from": t0 + day, "to": t0 + day + 3_600_000 }),
    )
    .await;

    // Curation and markings change persons, focus and connections.
    let cur = |body: Value| post(&f.router, "/api/relations/curation", body);
    cur(json!({ "op": "entity", "id": "tel:+9995550177", "label": "Unbekannter Anrufer", "note": "prüfen", "focus": "pin" })).await;
    cur(json!({ "op": "merge", "member": "tel:+9995550190", "target": ZEPH })).await;
    cur(json!({ "op": "merge", "member": "mail:quill@example.org", "target": "person:tel:+9995550111" })).await;
    cur(json!({ "op": "detach", "member": "tel:+9995550108" })).await;
    cur(json!({ "op": "hide", "a": USER, "b": "tel:+9995550108" })).await;
    cur(json!({ "op": "hide", "a": "person:tel:+9995550123", "b": USER })).await;
    cur(json!({ "op": "entity", "id": "tel:+9995550166", "focus": "exclude" })).await;
    let tag = post(
        &f.router,
        "/api/tags",
        json!({ "name": "relevant", "color": "#3b82f6" }),
    )
    .await;
    let req = Request::post("/api/tags")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "targets": ["a:12", "a:118", "a:125", "a:140", "a:160"], "tagId": tag["id"], "on": true }).to_string(),
        ))
        .unwrap();
    assert_eq!(send(&f.router, req).await.0, StatusCode::NO_CONTENT);
    r.sweep("kuratiert", json!({}), none.clone()).await;
    r.sweep(
        "kuratiert-tag",
        json!({}),
        json!({ "from": t0 + day, "to": t0 + 2 * day }),
    )
    .await;
    r.sweep(
        "kuratiert-sms",
        json!({ "description": relations_demo::SMS }),
        none,
    )
    .await;

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/support/relations_expected.txt");
    if std::env::var_os("FLOWN6_RECORD_RELATIONS").is_some() && !split {
        std::fs::write(&path, r.lines.join("\n") + "\n").unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).expect("relations_expected.txt");
    let expected: Vec<&str> = expected.lines().collect();
    assert_eq!(expected.len(), r.lines.len(), "number of requests");
    let mut wrong = 0;
    for (i, (want, got)) in expected.iter().zip(&r.lines).enumerate() {
        if want != got {
            wrong += 1;
            if wrong <= 5 {
                eprintln!(
                    "Abweichung:\n  erwartet {want}\n  erhalten {got}\n  Antwort  {}",
                    r.bodies[i]
                );
            }
        }
    }
    assert_eq!(wrong, 0, "{wrong} of {} responses differ", r.lines.len());
}

/// The warm-up after opening builds what the relations view asks for first (its default
/// selection, "merge duplicates" on): that request then reads no records, with the answer of a
/// viewer without warm-up.
#[tokio::test]
async fn warm_up_prepares_the_first_view() {
    let f = fixture();
    let c = f.state.pool.connect().unwrap();
    flown6_view::relations::warm_up(&c, &f.state);
    let read = f.state.relations.rows_read();
    assert!(read > 0, "the warm-up reads the messages");
    let body = json!({ "query": { "dedupe": "1" } });
    let got = post(&f.router, "/api/relations", body.clone()).await;
    assert_eq!(
        f.state.relations.rows_read(),
        read,
        "read again after the warm-up"
    );
    let fresh = fixture();
    assert_eq!(got, post(&fresh.router, "/api/relations", body).await);
}
