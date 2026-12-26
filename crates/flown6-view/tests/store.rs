//! The routes of the read API and of annotations depend only on the storage interface
//! (`flown6_view::store::CaseStore`): here they run on an implementation without any database.

#![allow(clippy::unwrap_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use flown6_view::api::{Actor, ApiError, ApiResult};
use flown6_view::query::Params;
use flown6_view::store::{CaseStore, StoreRef, TagAssignment, TagChange};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// Answers every query with its own name and arguments and records the changes.
#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<String>>,
}

impl Recorder {
    fn say(&self, what: String) -> ApiResult<Value> {
        self.calls.lock().unwrap().push(what.clone());
        Ok(json!({ "call": what }))
    }
}

fn q(p: &Params) -> String {
    let mut v: Vec<_> = p.iter().map(|(k, v)| format!("{k}={v}")).collect();
    v.sort();
    v.join("&")
}

impl CaseStore for Recorder {
    fn meta(&self, actor: &str) -> ApiResult<Value> {
        self.say(format!("meta {actor}"))
    }
    fn tree(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("tree {}", q(p)))
    }
    fn artifacts(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("artifacts {}", q(p)))
    }
    fn artifact_values(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("values {}", q(p)))
    }
    fn artifact_histogram(&self, p: &Params, buckets: i64) -> ApiResult<Value> {
        self.say(format!("histogram {buckets} {}", q(p)))
    }
    fn artifact(&self, id: i64) -> ApiResult<Value> {
        if id == 404 {
            return Err(ApiError(StatusCode::NOT_FOUND, "Not found".into()));
        }
        self.say(format!("artifact {id}"))
    }
    fn artifact_raw(&self, id: i64) -> ApiResult<Value> {
        self.say(format!("raw {id}"))
    }
    fn artifact_duplicates(&self, id: i64, limit: i64) -> ApiResult<Value> {
        self.say(format!("duplicates {id} {limit}"))
    }
    fn record_id(&self, key: &str) -> ApiResult<Option<i64>> {
        self.calls.lock().unwrap().push(format!("record_id {key}"));
        Ok((key == "known").then_some(7))
    }
    fn threads(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("threads {}", q(p)))
    }
    fn thread(&self, d: &str, t: &str) -> ApiResult<Value> {
        self.say(format!("thread {d} / {t}"))
    }
    fn thread_messages(&self, d: &str, t: &str, _: &Params) -> ApiResult<Value> {
        self.say(format!("messages {d} / {t}"))
    }
    fn thread_attachments(&self, d: &str, t: &str, _: &Params) -> ApiResult<Value> {
        self.say(format!("attachments {d} / {t}"))
    }
    fn locations(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("locations {}", q(p)))
    }
    fn timeline(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("timeline {}", q(p)))
    }
    fn timeline_events(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("events {}", q(p)))
    }
    fn timeline_lanes(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("lanes {}", q(p)))
    }
    fn files(&self, q: &flown6_view::files::ListQuery) -> ApiResult<Value> {
        self.say(format!(
            "files {}",
            format!("{q:?}").contains("dir: \"data/app\"")
        ))
    }
    fn file_versions(&self, path: &str) -> ApiResult<Value> {
        self.say(format!("versions {path}"))
    }
    fn folder_counts(&self, p: &Params) -> ApiResult<Value> {
        self.say(format!("folders {}", q(p)))
    }
    fn relations(&self, p: &Params, r: &flown6_view::relations::Request) -> ApiResult<Value> {
        self.say(format!("relations {} {}", r.mode, q(p)))
    }
    fn relation_evidence(
        &self,
        _: &Params,
        r: &flown6_view::relations::Request,
    ) -> ApiResult<Value> {
        self.say(format!("evidence {}", r.ids.join(" ")))
    }
    fn relation_curation(&self) -> ApiResult<Value> {
        self.say("curation".into())
    }
    fn curate_relations(&self, actor: &str, change: &Value) -> ApiResult<Value> {
        self.say(format!("curate {actor} {}", change["op"]))
    }
    fn activity(&self, limit: usize, before: Option<i64>) -> ApiResult<Value> {
        self.say(format!("activity {limit} {before:?}"))
    }
    fn tags(&self) -> ApiResult<Value> {
        self.say("tags".into())
    }
    fn create_tag(&self, actor: &str, name: &str, color: &str) -> ApiResult<Value> {
        self.say(format!("create_tag {actor} {name} {color}"))
    }
    fn set_tag(&self, actor: &str, c: TagAssignment) -> ApiResult<TagChange> {
        self.say(format!(
            "set_tag {actor} {:?} {} on={} del={} dup={}",
            c.targets, c.tag_id, c.on, c.delete_comments, c.duplicates
        ))?;
        Ok(if !c.on && !c.delete_comments {
            TagChange::CommentsAttached {
                targets: 1,
                comments: 2,
            }
        } else {
            // Of several targets only the first one changes here.
            TagChange::Set {
                changed: (c.targets.len() > 1).then(|| c.targets[..1].to_vec()),
            }
        })
    }
    fn delete_tag(&self, actor: &str, id: i64, confirmed: bool) -> ApiResult<TagChange> {
        self.say(format!("delete_tag {actor} {id} del={confirmed}"))?;
        Ok(TagChange::Done)
    }
    fn update_tag(
        &self,
        actor: &str,
        id: i64,
        name: Option<&str>,
        color: Option<&str>,
    ) -> ApiResult<Value> {
        self.say(format!("update_tag {actor} {id} {name:?} {color:?}"))
    }
    fn notes(&self, target: &str) -> ApiResult<Value> {
        self.say(format!("notes {target}"))
    }
    fn add_note(
        &self,
        actor: &str,
        target: &str,
        text: &str,
        tag: Option<i64>,
    ) -> ApiResult<Value> {
        self.say(format!("add_note {actor} {target} {text} {tag:?}"))
    }
    fn add_notes(
        &self,
        actor: &str,
        targets: Vec<String>,
        text: &str,
        tag: Option<i64>,
    ) -> ApiResult<Value> {
        self.say(format!("add_notes {actor} {targets:?} {text} {tag:?}"))
    }
    fn delete_note(&self, actor: &str, id: i64) -> ApiResult<()> {
        self.say(format!("delete_note {actor} {id}")).map(|_| ())
    }
    fn bookmarks(&self) -> ApiResult<Value> {
        self.say("bookmarks".into())
    }
    fn set_bookmark(&self, actor: &str, target: &str, on: bool) -> ApiResult<()> {
        self.say(format!("set_bookmark {actor} {target} {on}"))
            .map(|_| ())
    }
}

async fn send(r: &axum::Router, mut req: Request<Body>) -> (StatusCode, Value) {
    req.extensions_mut().insert(Actor("anna@lab".into()));
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn get(r: &axum::Router, uri: &str) -> (StatusCode, Value) {
    send(r, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn post(r: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    send(
        r,
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

/// Undo in the viewer reverts only what a tag change altered: the answer names it on request;
/// other clients keep their `204`.
#[tokio::test]
async fn tag_change_names_what_changed_on_request() {
    let r = flown6_view::api::store_router(Arc::new(Recorder::default()));
    let set = |targets: Value, changed: bool| json!({ "targets": targets, "tagId": 3, "on": true, "changed": changed });
    let (s, v) = post(&r, "/api/tags", set(json!(["r:a", "r:b"]), true)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({ "all": false, "changed": ["r:a"] }));
    let (s, v) = post(&r, "/api/tags", set(json!(["r:a"]), true)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({ "all": true, "changed": null }));
    let (s, _) = post(&r, "/api/tags", set(json!(["r:a", "r:b"]), false)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn read_api_and_annotations_run_on_any_store() {
    let rec = Arc::new(Recorder::default());
    let store: StoreRef = rec.clone();
    let r = flown6_view::api::store_router(store);

    for (uri, call) in [
        ("/api/meta", "meta anna@lab"),
        ("/api/tree?q=berg", "tree q=berg"),
        ("/api/artifacts?limit=5&q=x", "artifacts limit=5&q=x"),
        (
            "/api/artifacts/values?column=d.kind",
            "values column=d.kind",
        ),
        (
            "/api/artifacts/histogram?buckets=9999",
            "histogram 400 buckets=9999",
        ),
        ("/api/artifacts/7", "artifact 7"),
        ("/api/artifacts/7/raw", "raw 7"),
        ("/api/artifacts/7/duplicates?limit=3", "duplicates 7 3"),
        ("/api/threads", "threads "),
        ("/api/files?dir=data/app", "files true"),
        ("/api/files/versions?path=/a/b.txt", "versions /a/b.txt"),
        ("/api/folders/counts?parent=data", "folders parent=data"),
        ("/api/relations?mode=top&q=x", "relations top q=x"),
        ("/api/relations/curation", "curation"),
        (
            "/api/activity?limit=99999&before=7",
            "activity 5000 Some(7)",
        ),
        ("/api/thread?key=chat%7CBergtour", "thread chat / Bergtour"),
        (
            "/api/thread/messages?key=chat%7CBergtour",
            "messages chat / Bergtour",
        ),
        (
            "/api/thread/attachments?key=chat%7CBergtour",
            "attachments chat / Bergtour",
        ),
        ("/api/locations", "locations "),
        ("/api/timeline?bucket=day", "timeline bucket=day"),
        ("/api/timeline/events", "events "),
        ("/api/timeline/lanes", "lanes "),
        ("/api/tags", "tags"),
        ("/api/notes?target=r:abc", "notes r:abc"),
        ("/api/bookmarks", "bookmarks"),
    ] {
        let (s, v) = get(&r, uri).await;
        assert_eq!(s, StatusCode::OK, "{uri}: {v}");
        assert_eq!(v["call"], call, "{uri}");
    }

    // Errors of the store reach the client in the API's error shape.
    let (s, v) = get(&r, "/api/artifacts/404").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["code"], "not_found", "{v}");
    // Form errors are settled before the store is asked.
    let (s, _) = get(&r, "/api/thread?key=ohne-trenner").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = post(&r, "/api/notes", json!({ "target": "r:abc", "text": "  " })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, _) = post(
        &r,
        "/api/tags",
        json!({ "targets": ["r:abc"], "tagId": 3, "on": true, "duplicates": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Comments hang on the assignment: 409 with the counters, as the UI expects.
    let (s, v) = post(
        &r,
        "/api/tags",
        json!({ "targets": ["r:abc"], "tagId": 3, "on": false }),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        (
            v["code"].as_str(),
            v["targets"].as_i64(),
            v["comments"].as_i64()
        ),
        (Some("comments"), Some(1), Some(2))
    );
    let (s, _) = post(
        &r,
        "/api/tags",
        json!({ "name": " Wichtig ", "color": "#00ff00" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = post(
        &r,
        "/api/notes",
        json!({ "target": "r:abc", "text": " prüfen ", "tagId": 3 }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = post(
        &r,
        "/api/notes",
        json!({ "targets": ["r:a", "r:b"], "text": "beide" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = post(
        &r,
        "/api/bookmarks",
        json!({ "target": "r:abc", "on": true }),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    let calls = rec.calls.lock().unwrap().clone();
    let changes: Vec<&str> = calls
        .iter()
        .map(String::as_str)
        .filter(|c| c.starts_with("set_") || c.starts_with("create_") || c.starts_with("add_"))
        .collect();
    assert_eq!(
        changes,
        [
            r#"set_tag anna@lab ["r:abc"] 3 on=true del=false dup=true"#,
            r#"set_tag anna@lab ["r:abc"] 3 on=false del=false dup=false"#,
            "create_tag anna@lab Wichtig #00ff00",
            "add_note anna@lab r:abc prüfen Some(3)",
            r#"add_notes anna@lab ["r:a", "r:b"] beide None"#,
            "set_bookmark anna@lab r:abc true",
        ]
    );
}
