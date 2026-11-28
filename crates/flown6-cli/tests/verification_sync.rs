//! `flowN6 verification sync|push|pull` against a hub on 127.0.0.1 in the test process (ADR 0024).

use flown6_case::verification::format::{
    Check, Device, Identity, Outcome, ResultEntry, Reviewer, SUBMISSION_FORMAT, Submission, Tool,
    random_uuid, utc_seconds,
};
use flown6_case::verification::reviewer;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn submission(r: &reviewer::ReviewerKey) -> Submission {
    let mut s = Submission {
        format: SUBMISSION_FORMAT.into(),
        id: random_uuid(),
        created_at: utc_seconds(1_794_000_000),
        tool: Tool {
            version: "0.1.0".into(),
            catalog_commit: String::new(),
            catalog_content_hash: String::new(),
        },
        device: Device {
            platform: "android".into(),
            os_version: "14".into(),
        },
        reviewer: Reviewer {
            alias: r.alias.clone(),
            public_key: String::new(),
            identity: r.identity.clone(),
        },
        results: vec![ResultEntry {
            check: Check::Record,
            description_id: Some("android/com.example.chat/messages".into()),
            description_version: Some(1),
            description_sha256: Some("c".repeat(64)),
            variant: None,
            app_version: Some("14.3.2".into()),
            outcome: Outcome::Ok,
            deviation: None,
            app_name: None,
        }],
        signature: None,
    };
    s.sign(&r.key);
    s
}

fn identity(name: &str) -> Identity {
    Identity {
        name: name.into(),
        organisation: String::new(),
        contact: String::new(),
    }
}

/// Hub on a free port; runs until the end of the test process.
fn start_hub(db: &Path) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    let conn = flown6_hub::open(db).expect("hub db");
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).expect("listener");
            flown6_hub::web::serve(
                l,
                conn,
                flown6_hub::web::Config::default(),
                std::future::pending(),
            )
            .await
            .expect("serve");
        });
    });
    format!("http://{addr}")
}

fn flown6(args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
    c.args(args)
        .env_remove("FLOWN6_VERIFICATION_SERVER")
        .env_remove("FLOWN6_CONFIG_DIR")
        .stdin(Stdio::null());
    c.output().expect("spawn")
}

fn one_json(o: &Output) -> Value {
    let out = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "exactly one line expected: {out}");
    serde_json::from_str(lines[0]).expect("json")
}

#[test]
fn sync_uploads_outbox_and_fetches_coverage() {
    let tmp = tempfile::tempdir().expect("tmp");
    let db = tmp.path().join("hub.db");
    // Another reviewer already holds the alias `lab-x`.
    let other = reviewer::save_reviewer(&tmp.path().join("other"), "lab-x", &identity("Andere"))
        .expect("other");
    let other_sub = submission(&other);
    {
        let mut c = flown6_hub::open(&db).expect("db");
        flown6_hub::submit(&mut c, other_sub.to_pretty().as_bytes()).expect("submit");
    }
    let server = start_hub(&db);

    let config = tmp.path().join("config");
    let dir = reviewer::dir(&config);
    let me = reviewer::save_reviewer(&dir, "lab-me", &identity("Ich")).expect("me");
    let good = submission(&me);
    reviewer::put_outbox(&dir, &good).expect("outbox");
    let clash =
        reviewer::save_reviewer(&tmp.path().join("clash"), "lab-x", &identity("X")).expect("clash");
    reviewer::put_outbox(&dir, &submission(&clash)).expect("outbox");
    std::fs::write(reviewer::outbox_dir(&dir).join("kaputt.json"), "{").expect("write");

    let cfg = config.display().to_string();
    let o = flown6(&[
        "verification",
        "sync",
        "--server",
        &server,
        "--config-dir",
        &cfg,
        "--json",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = one_json(&o);
    assert_eq!(v["uploaded"], 1, "{v}");
    let rejected = v["rejected"].as_array().expect("rejected");
    assert_eq!(rejected.len(), 1, "{v}");
    assert!(
        rejected[0]["file"]
            .as_str()
            .is_some_and(|f| f.ends_with(".json"))
    );
    assert!(
        rejected[0]["error"]
            .as_str()
            .is_some_and(|e| e.contains("409"))
    );
    assert_eq!(v["outboxErrors"].as_array().map(Vec::len), Some(1));
    assert_eq!(v["coverage"]["entries"], 1);
    assert!(v["coverage"]["generatedAt"].is_string());
    assert!(v["coverageError"].is_null());
    assert!(
        reviewer::sent_dir(&dir)
            .join(format!("{}.json", good.id))
            .is_file()
    );
    assert_eq!(reviewer::submission_state(&dir, &good.id), Some("sent"));
    let cov = reviewer::load_coverage(&dir).expect("coverage.json");
    assert_eq!(cov.entries[0].pending_reviewers, 2);

    // Again: nothing new to upload; the rejected file stays in the outbox.
    let o = flown6(&[
        "verification",
        "push",
        "--server",
        &server,
        "--config-dir",
        &cfg,
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0));
    let v = one_json(&o);
    assert_eq!(v["uploaded"], 0);
    assert_eq!(v["rejected"].as_array().map(Vec::len), Some(1));
    assert!(v["coverage"].is_null() && v["coverageError"].is_null());

    // Already stored submission again in the outbox: idempotent, back to sent/.
    std::fs::remove_file(reviewer::sent_dir(&dir).join(format!("{}.json", good.id))).expect("rm");
    reviewer::put_outbox(&dir, &good).expect("outbox");
    let o = flown6(&[
        "verification",
        "push",
        "--server",
        &server,
        "--config-dir",
        &cfg,
        "--json",
    ]);
    assert_eq!(one_json(&o)["uploaded"], 1);

    // Reopened session: same ID, new `created_at` replaces on the server.
    let mut newer = good.clone();
    newer.created_at = utc_seconds(1_794_000_600);
    newer.results[0].outcome = Outcome::NotCheckable;
    newer.sign(&me.key);
    reviewer::put_outbox(&dir, &newer).expect("outbox");
    // Same ID as another reviewer's submission: 409, stays in the outbox.
    let mut foreign = submission(&me);
    foreign.id = other_sub.id.clone();
    foreign.sign(&me.key);
    reviewer::put_outbox(&dir, &foreign).expect("outbox");
    let o = flown6(&[
        "verification",
        "sync",
        "--server",
        &server,
        "--config-dir",
        &cfg,
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0));
    let v = one_json(&o);
    assert_eq!(v["uploaded"], 1, "{v}");
    assert_eq!(reviewer::submission_state(&dir, &newer.id), Some("sent"));
    assert_eq!(
        reviewer::submission_state(&dir, &foreign.id),
        Some("outbox")
    );
    let rejected = v["rejected"].as_array().expect("rejected");
    assert_eq!(rejected.len(), 2, "{v}");
    let conflict = rejected
        .iter()
        .find(|r| r["file"] == format!("{}.json", foreign.id).as_str())
        .expect("409 for the foreign ID");
    assert!(
        conflict["error"]
            .as_str()
            .is_some_and(|e| e.contains("409") && e.contains("id_conflict"))
    );
    let cov = reviewer::load_coverage(&dir).expect("coverage.json");
    // Two reviewers: lab-x (other) and me; my first version no longer counts.
    assert_eq!(cov.entries[0].pending_reviewers, 2);
    assert_eq!((cov.entries[0].checks, cov.entries[0].ok), (2, 1));

    // Snapshot only, without --json.
    let o = flown6(&[
        "verification",
        "pull",
        "--server",
        &server,
        "--config-dir",
        &cfg,
    ]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Coverage: 1"));
}

#[test]
fn sync_input_errors_and_unreachable() {
    let tmp = tempfile::tempdir().expect("tmp");
    let cfg = tmp.path().display().to_string();
    let o = flown6(&["verification", "sync", "--config-dir", &cfg, "--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("FLOWN6_VERIFICATION_SERVER"));
    assert!(o.stdout.is_empty());

    let o = flown6(&[
        "verification",
        "sync",
        "--server",
        "http://hub.example.org",
        "--config-dir",
        &cfg,
    ]);
    assert_eq!(o.status.code(), Some(1));

    // Free port without a server: not reachable → 4.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("port")
        .port();
    let server = format!("http://127.0.0.1:{port}");
    let o = flown6(&[
        "verification",
        "pull",
        "--server",
        &server,
        "--config-dir",
        &cfg,
    ]);
    assert_eq!(o.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not reachable"));
}
