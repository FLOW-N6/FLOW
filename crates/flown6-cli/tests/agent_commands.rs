//! CLI contract (section 2) for inspect, sample, synthesize, share, verify, truth, mcp, pr,
//! contribute: without a TTY, `--json` parseable, exit codes; `share`/`pr`/`contribute`/`truth extract`
//! abort with 3 without input. Plus rule 5 (`pr`: no `--yes`, no env bypass, no git/gh
//! before `yes`) and rule 2 (no network code in run/view/export).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const EX: &str = "catalog/fixtures/com.example.chat/14.3.2";
const DB: &str = "data/data/com.example.chat/databases/msgstore.db";
const YAML: &str = "catalog/descriptions/android/com.example.chat/messages.yaml";
const TRUTH: &str = "catalog/truth/com.example.chat/14.3.2/truth.jsonl";
const KEY_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "FLOWN6_BASE_URL",
    "FLOWN6_PROVIDER",
    "FLOWN6_MODEL",
    "FLOWN6_API_KEY",
];

fn repo() -> PathBuf {
    flown6_case::store::canonical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn cmd(args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
    c.args(args)
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        .env("NO_COLOR", "1");
    for k in KEY_VARS {
        c.env_remove(k);
    }
    c
}

fn run(args: &[&str]) -> Output {
    cmd(args).stdin(Stdio::null()).output().expect("spawn")
}

fn run_with(mut c: Command, input: &str) -> Output {
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    if let Some(mut s) = child.stdin.take() {
        let _ = s.write_all(input.as_bytes());
    }
    child.wait_with_output().expect("wait")
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn json(o: &Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&o.stdout);
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_else(|| panic!("no output; stderr: {}", String::from_utf8_lossy(&o.stderr)));
    serde_json::from_str(line).expect("stdout is JSON")
}

fn s(p: &Path) -> String {
    p.display().to_string()
}

/// staging/ as after an agent run (description, synthetic fixture, rewritten truth).
fn staging(tmp: &Path) -> PathBuf {
    let st = tmp.join("staging");
    let d = st.join("descriptions/android/com.example.chat");
    std::fs::create_dir_all(&d).expect("mkdir");
    std::fs::copy(repo().join(YAML), d.join("messages.yaml")).expect("yaml");
    std::fs::create_dir_all(st.join("private")).expect("mkdir");
    std::fs::copy(repo().join(TRUTH), st.join("private/truth.jsonl")).expect("truth");
    std::fs::write(
        st.join("session.json"),
        serde_json::json!({"image": s(&repo().join(EX)), "catalog": s(&repo().join("catalog"))})
            .to_string(),
    )
    .expect("session");
    let out = st.join("fixtures/com.example.chat/14.3.2").join(DB);
    std::fs::create_dir_all(out.parent().expect("p")).expect("mkdir");
    let truth_out = st.join("truth/com.example.chat/14.3.2/truth.jsonl");
    std::fs::create_dir_all(truth_out.parent().expect("p")).expect("mkdir");
    let o = run(&[
        "synthesize",
        "--image",
        EX,
        "--file",
        DB,
        "--out",
        &s(&out),
        "--truth",
        TRUTH,
        "--truth-out",
        &s(&truth_out),
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    st
}

#[test]
fn inspect_contract() {
    let o = run(&["inspect", "--image", EX, "--file", DB, "--json"]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let v = json(&o);
    assert_eq!(v["flown6_json"]["kind"], "inspect");
    let tables = v["files"][0]["sqlite"]["tables"]
        .as_array()
        .expect("tables");
    assert!(
        tables
            .iter()
            .any(|t| t["name"] == "messages" && t["row_count"].as_u64().is_some())
    );
    assert!(
        !String::from_utf8_lossy(&o.stdout).contains("hallo"),
        "no row contents"
    );
    let o = run(&[
        "inspect",
        "--image",
        EX,
        "--package",
        "com.example.chat",
        "--json",
    ]);
    assert_eq!(code(&o), 0);
    assert_eq!(code(&run(&["inspect", "--image", EX])), 1);
    assert_eq!(
        code(&run(&[
            "inspect",
            "--image",
            "/nonexistent/image",
            "--file",
            "x"
        ])),
        1
    );
    assert_eq!(
        code(&run(&[
            "inspect", "--image", EX, "--file", "nope.db", "--json"
        ])),
        1
    );
}

#[test]
fn sample_contract() {
    let o = run(&[
        "sample", "--image", EX, "--file", DB, "-n", "3", "--redact", "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let v = json(&o);
    assert_eq!(v["redacted"], true);
    assert_eq!(v["redactor_version"], flown6_engine_redactor());
    let text = String::from_utf8_lossy(&o.stdout);
    for leak in ["hallo", "Bergtour", "zorbak@chat.example.org"] {
        assert!(!text.contains(leak), "{leak}");
    }
    let raw = run(&["sample", "--image", EX, "--file", DB, "--json"]);
    assert_eq!(code(&raw), 0);
    assert!(String::from_utf8_lossy(&raw.stdout).contains("hallo"));
    assert_eq!(
        code(&run(&[
            "sample",
            "--image",
            EX,
            "--file",
            "missing.db",
            "--redact"
        ])),
        1
    );
}

fn flown6_engine_redactor() -> &'static str {
    "3"
}

#[test]
fn synthesize_contract() {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = tmp.path().join("f/msgstore.db");
    std::fs::create_dir_all(out.parent().expect("p")).expect("mkdir");
    let o = run(&[
        "synthesize",
        "--image",
        EX,
        "--file",
        DB,
        "--out",
        &s(&out),
        "--truth",
        TRUTH,
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let v = json(&o);
    assert_ne!(v["report"]["out_sha256"], v["report"]["source_sha256"]);
    assert_eq!(v["report"]["pii_hits"], 0);
    let truth = std::fs::read_to_string(tmp.path().join("f/truth.jsonl")).expect("truth");
    assert!(!truth.contains("\"hallo\""));
    assert_eq!(
        code(&run(&[
            "synthesize",
            "--image",
            EX,
            "--file",
            "nope",
            "--out",
            &s(&out),
            "--overwrite"
        ])),
        1
    );
    // An existing target is not replaced silently.
    let before = std::fs::read(&out).expect("fixture");
    let o = s(&out);
    let again = |extra: &[&str]| {
        let mut args = vec!["synthesize", "--image", EX, "--file", DB, "--out", &o];
        args.extend_from_slice(extra);
        code(&run(&args))
    };
    assert_eq!(again(&[]), 1);
    assert_eq!(std::fs::read(&out).expect("fixture"), before, "unchanged");
    assert_eq!(again(&["--overwrite"]), 0);
}

#[test]
fn share_and_verify_contract() {
    let tmp = tempfile::tempdir().expect("tmp");
    let st = staging(tmp.path());
    // Without input: cancel.
    let o = run(&["share", "--staging", &s(&st), "--level", "1"]);
    assert_eq!(code(&o), 3, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains("These files become part of the public repo. This cannot be undone.")
    );
    // Enter = do not share.
    let o = run_with(
        cmd(&["share", "--staging", &s(&st), "--level", "1", "--json"]),
        "\n",
    );
    assert_eq!(code(&o), 0);
    assert_eq!(json(&o)["shared"], false);
    let o = run_with(
        cmd(&["share", "--staging", &s(&st), "--level", "1", "--json"]),
        "1\n",
    );
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(json(&o)["shared"], true);
    assert_ne!(
        code(&run(&["share", "--staging", &s(&st), "--level", "3"])),
        0
    );
    let pkg = st.join("verification/com.example.chat/14.3.2");
    let o = run(&[
        "verify",
        YAML,
        "--against",
        &s(&pkg),
        "--by",
        "tester",
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stdout));
    let v = json(&o);
    assert_eq!(v["passed"], true);
    assert_eq!(v["meta"]["verified_by"]["by"], "tester");
    std::fs::write(pkg.join("truth.jsonl"), r#"{"artifact":"android/com.example.chat/messages","match":{"id":"1"},"expect":{"sender":"niemand@example.org"}}"#).expect("w");
    assert_eq!(
        code(&run(&["verify", YAML, "--against", &s(&pkg), "--json"])),
        2
    );
    assert_eq!(
        code(&run(&["verify", YAML, "--against", "/nonexistent"])),
        1
    );
}

#[test]
fn mcp_speaks_json_rpc_over_stdio() {
    let tmp = tempfile::tempdir().expect("tmp");
    let msgs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"flown6_sample","arguments":{"file":"data/data/com.example.chat/databases/msgstore.db"}}}"#,
        "kein json",
    ];
    let input = msgs.join("\n") + "\n";
    let o = run_with(
        cmd(&[
            "mcp",
            "--image",
            EX,
            "--catalog",
            "catalog",
            "--staging",
            &s(&tmp.path().join("staging")),
        ]),
        &input,
    );
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("json-rpc"))
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "flown6");
    assert_eq!(
        lines[1]["result"]["tools"].as_array().expect("tools").len(),
        11
    );
    assert_eq!(lines[2]["result"]["isError"], false);
    assert!(!lines[2].to_string().contains("hallo"));
    assert_eq!(lines[3]["error"]["code"], -32700);
}

#[test]
fn truth_extract_contract() {
    let tmp = tempfile::tempdir().expect("tmp");
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).expect("mkdir");
    let out = tmp.path().join("truth.jsonl");
    let o = run(&[
        "truth",
        "extract",
        "--in",
        &s(&empty),
        "--out",
        &s(&out),
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(json(&o)["status"], "draft");
    assert_eq!(json(&o)["flown6_json"]["kind"], "truth");
    // Mistyped path: input error, `--out` stays untouched.
    std::fs::write(&out, "bestehend\n").expect("w");
    let o = run(&[
        "truth",
        "extract",
        "--in",
        &s(&tmp.path().join("gibtsnicht")),
        "--out",
        &s(&out),
    ]);
    assert_eq!(code(&o), 1);
    assert_eq!(std::fs::read_to_string(&out).expect("out"), "bestehend\n");
    let mat = tmp.path().join("truth");
    std::fs::create_dir_all(&mat).expect("mkdir");
    std::fs::write(mat.join("notiz.txt"), "14:03 hallo an Max").expect("w");
    // Without a model: input error with instructions.
    let o = run(&["truth", "extract", "--in", &s(&mat), "--out", &s(&out)]);
    assert_eq!(code(&o), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("agent/README.md"));
    // With a model, but without confirmation: cancel before sending (the endpoint is never contacted).
    let mut c = cmd(&["truth", "extract", "--in", &s(&mat), "--out", &s(&out)]);
    c.env("FLOWN6_BASE_URL", "http://127.0.0.1:9/v1")
        .env("FLOWN6_MODEL", "test")
        .env("FLOWN6_API_KEY", "sk-local-SECRET999");
    let o = c.stdin(Stdio::null()).output().expect("spawn");
    assert_eq!(code(&o), 3);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("These files are sent to local model test (http://127.0.0.1:9/v1). They stay local and do not go into the repo."), "{err}");
    assert!(
        !err.contains("SECRET999") && !String::from_utf8_lossy(&o.stdout).contains("SECRET999")
    );
}

#[cfg(unix)]
fn fake_bin(dir: &Path, log: &Path) -> String {
    std::fs::create_dir_all(dir).expect("mkdir");
    for name in ["gh", "git"] {
        let p = dir.join(name);
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho \"{name} $*\" >> '{}'\ncase \"$1 $2\" in\n  \"api user\") echo tester ;;\n  \"pr create\") echo https://github.com/FLOW-N6/FLOW/pull/7 ;;\n  \"issue create\") echo https://github.com/FLOW-N6/FLOW/issues/8 ;;\nesac\nexit 0\n",
                log.display()
            ),
        )
        .expect("w");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }
    format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[cfg(unix)]
#[test]
fn pr_requires_literal_yes_without_bypass() {
    let tmp = tempfile::tempdir().expect("tmp");
    let st = staging(tmp.path());
    let log = tmp.path().join("calls.log");
    let path = fake_bin(&tmp.path().join("bin"), &log);
    let pr = |extra: &[&str]| {
        let mut owned: Vec<String> = vec!["pr".into(), "--staging".into(), s(&st)];
        owned.extend(extra.iter().map(|x| x.to_string()));
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut c = cmd(&refs);
        c.env("PATH", &path);
        c
    };
    // No TTY, no input → 3, no git/gh.
    let o = pr(&[]).stdin(Stdio::null()).output().expect("spawn");
    assert_eq!(code(&o), 3, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(
            "These files will become public. The fixture is synthetic, the check passed."
        )
    );
    // There is no --yes.
    let o = pr(&["--yes"]).stdin(Stdio::null()).output().expect("spawn");
    assert_ne!(code(&o), 0);
    // No environment variable bypass.
    let mut c = pr(&[]);
    for k in [
        "YES",
        "FLOWN6_YES",
        "FLOWN6_PR_YES",
        "FLOWN6_ASSUME_YES",
        "CI",
        "GH_PROMPT_DISABLED",
        "FLOWN6_NONINTERACTIVE",
    ] {
        c.env(k, "1");
    }
    assert_eq!(code(&c.stdin(Stdio::null()).output().expect("spawn")), 3);
    for answer in ["y\n", "YES\n", "ja\n", "no\n", "\n"] {
        assert_eq!(code(&run_with(pr(&[]), answer)), 3, "{answer:?}");
    }
    assert!(
        !log.exists(),
        "git/gh called before yes: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    // With a literal yes: fork branch and PR via gh.
    let o = run_with(pr(&["--json"]), "yes\n");
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(json(&o)["url"], "https://github.com/FLOW-N6/FLOW/pull/7");
    let calls = std::fs::read_to_string(&log).expect("log");
    assert!(calls.contains("gh repo fork FLOW-N6/FLOW --clone=false"));
    assert!(calls.contains("git commit -m catalog(com.example.chat): messages v1"));
    assert!(calls.contains("gh pr create"));
}

#[cfg(unix)]
#[test]
fn contribute_contract() {
    let tmp = tempfile::tempdir().expect("tmp");
    let st = tmp.path().join("staging");
    let truth = tmp.path().join("truth");
    std::fs::create_dir_all(&truth).expect("mkdir");
    // Without a model, step 1 ends with the instructions (exit 1).
    let o = run(&[
        "contribute",
        "--image",
        EX,
        "--catalog",
        "catalog",
        "--staging",
        &s(&st),
        "--truth",
        &s(&truth),
    ]);
    assert_eq!(code(&o), 1, "{}", String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("[1/7] Start") && err.contains("agent/README.md"),
        "{err}"
    );
    // With a model and fake runner, but without input: cancel (3) at the first question.
    let script = tmp.path().join("runner.sh");
    std::fs::write(&script, "#!/bin/sh\ncat > /dev/null\necho '{\"ok\":true,\"summary\":\"\",\"data\":{\"proposals\":[{\"package\":\"com.example.chat\",\"file_type\":\"sqlite\",\"reason\":\"test\"}]}}'\n").expect("w");
    let runner = format!("sh {}", script.display());
    let mut c = cmd(&[
        "contribute",
        "--image",
        EX,
        "--catalog",
        "catalog",
        "--staging",
        &s(&st),
        "--truth",
        &s(&truth),
        "--agent-runner",
        &runner,
    ]);
    c.env("ANTHROPIC_API_KEY", "sk-ant-test-SECRET777");
    let o = c.stdin(Stdio::null()).output().expect("spawn");
    assert_eq!(code(&o), 3, "{}", String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr);
    for step in ["[1/7] Start", "[2/7] Run", "[3/7] Selection"] {
        assert!(err.contains(step), "{step}: {err}");
    }
    assert!(err.contains("[1] com.example.chat (sqlite) – test"));
    assert!(!err.contains("SECRET777"));
    // Only staging/ was created; the key appears nowhere in it.
    for f in walk(&st) {
        let data = std::fs::read(&f).unwrap_or_default();
        assert!(
            !data.windows(9).any(|w| w == b"SECRET777"),
            "{}",
            f.display()
        );
    }
}

#[cfg(unix)]
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            v.extend(walk(&p))
        } else {
            v.push(p)
        }
    }
    v
}

/// Rule 2: run/export reach no network code. The HTTP client of the contribution layer lives only
/// in `flown6-contrib`; engine, case, export, image and catalog depend on no network crate.
/// Since ADR 0034 (network mode) `flown6-view` may use `flown6-net` and its HTTP/TLS
/// underpinnings, but only optionally via the feature `net`; it is executed only in network mode
/// (test `network_mode_is_off_by_default` in crates/flown6-view/tests/net.rs). The agent search of the
/// viewer (ADR 0045) uses `flown6_net::llm` and connects only when it is switched on
/// (test `off_by_default_and_no_connection` in crates/flown6-view/tests/agent.rs).
#[test]
fn rule2_no_network_code_reachable_from_case_commands() {
    let root = repo();
    let net_deps = [
        "flown6-contrib",
        "flown6-hub",
        "flown6-net",
        "ureq",
        "reqwest",
        "hyper",
        "hyper-util",
        "tokio-rustls",
        "rustls",
        "isahc",
        "curl",
    ];
    for krate in [
        "flown6-engine",
        "flown6-case",
        "flown6-export",
        "flown6-image",
        "flown6-catalog",
    ] {
        let toml = std::fs::read_to_string(root.join("crates").join(krate).join("Cargo.toml"))
            .unwrap_or_default();
        for dep in net_deps {
            assert!(
                !toml
                    .lines()
                    .any(|l| l.trim_start().starts_with(&format!("{dep} "))
                        || l.trim_start().starts_with(&format!("{dep}."))),
                "{krate} depends on {dep}"
            );
        }
    }
    // flown6-view: network crates only optional (feature `net`), never the contribution layer.
    let view =
        std::fs::read_to_string(root.join("crates/flown6-view/Cargo.toml")).unwrap_or_default();
    let deps = view.split("[dev-dependencies]").next().unwrap_or("");
    for dep in net_deps {
        for l in deps.lines().filter(|l| {
            let l = l.trim_start();
            l.starts_with(&format!("{dep} ")) || l.starts_with(&format!("{dep}."))
        }) {
            assert!(
                !dep.starts_with("flown6-contrib")
                    && !dep.starts_with("flown6-hub")
                    && !matches!(dep, "ureq" | "reqwest" | "isahc" | "curl"),
                "flown6-view depends on {dep}"
            );
            assert!(
                l.contains("optional = true"),
                "flown6-view: {dep} not optional: {l}"
            );
        }
    }
    assert!(
        view.contains("net = [\"dep:flown6-net\""),
        "feature `net` missing"
    );
    for f in ["run.rs", "view.rs", "export.rs", "extract.rs"] {
        let src = std::fs::read_to_string(root.join("crates/flown6-cli/src/cmd").join(f))
            .unwrap_or_default();
        assert!(
            !src.contains("flown6_contrib") && !src.contains("ureq") && !src.contains("flown6_net"),
            "{f} erreicht Netzwerkcode"
        );
    }
    let contrib =
        std::fs::read_to_string(root.join("crates/flown6-contrib/src/lib.rs")).unwrap_or_default();
    assert!(contrib.contains("pub mod model;"));
    assert!(contrib.contains("pub mod verification_sync;"));
    // Only model.rs and verification_sync.rs (ADR 0024) use the HTTP client.
    for e in std::fs::read_dir(root.join("crates/flown6-contrib/src"))
        .expect("rd")
        .flatten()
    {
        let name = e.file_name().to_string_lossy().to_string();
        let src = std::fs::read_to_string(e.path()).unwrap_or_default();
        if name != "model.rs" && name != "verification_sync.rs" {
            assert!(!src.contains("ureq::"), "{name} uses ureq");
        }
    }
}

/// PII gate for findings (`flowN6 findings --check`).
#[test]
fn findings_pii_gate() {
    let tmp = tempfile::tempdir().expect("tmp");
    let cat = tmp.path().join("catalog");
    let f = cat.join("findings/android/com.x.y");
    std::fs::create_dir_all(&f).expect("mkdir");
    std::fs::write(f.join("1.0.jsonl"), r#"{"kind":"caveat","path":"db","detail":"Spalte z ist Protobuf","evidence":{"fixture_sha256":"00","app_version":"1.0"},"by":"tester"}"#.to_string() + "\n").expect("w");
    let o = run(&[
        "findings",
        "--catalog",
        &s(&cat),
        "--package",
        "com.x.y",
        "--check",
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(f.join("1.1.jsonl"), r#"{"kind":"caveat","path":"db","detail":"gesehen bei hans.meier@mailbox.zz","evidence":{"fixture_sha256":"00","app_version":"1.1"},"by":"tester"}"#.to_string() + "\n").expect("w");
    let o = run(&[
        "findings",
        "--catalog",
        &s(&cat),
        "--package",
        "com.x.y",
        "--check",
        "--json",
    ]);
    assert_eq!(code(&o), 2);
}

/// ADR 0081: with a model on this machine the runner starts in its own network namespace (Linux,
/// where user namespaces are allowed) and gets the bridge to the model's port; with
/// `FLOWN6_NET_SANDBOX=0` it starts as before.
#[cfg(target_os = "linux")]
#[test]
fn contribute_runner_runs_in_network_namespace_with_local_model() {
    let ok = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--net",
            "--",
            "sh",
            "-c",
            "ip link set lo up",
        ])
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipped: no user/network namespace here");
        return;
    }
    let tmp = tempfile::tempdir().expect("tmp");
    let truth = tmp.path().join("truth");
    std::fs::create_dir_all(&truth).expect("mkdir");
    // A port nobody listens on: the model is never asked in this test.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("port")
        .port();
    let log = tmp.path().join("runner.log");
    let script = tmp.path().join("runner.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncat > /dev/null\n{{ echo \"bridge=$FLOWN6_NET_BRIDGE\"; echo \"netns=$(readlink /proc/self/ns/net)\"; }} >> {}\necho '{{\"ok\":false,\"summary\":\"stop\",\"data\":{{}}}}'\n",
            log.display()
        ),
    )
    .expect("w");
    let start = |sandbox: Option<&str>| {
        let _ = std::fs::remove_file(&log);
        let mut c = cmd(&[
            "contribute",
            "--image",
            EX,
            "--catalog",
            "catalog",
            "--staging",
            &s(&tmp.path().join("staging")),
            "--truth",
            &s(&truth),
            "--net",
            "local",
            "--agent-runner",
            &format!("sh {}", script.display()),
        ]);
        c.env("FLOWN6_PROVIDER", "local")
            .env("FLOWN6_BASE_URL", format!("http://127.0.0.1:{port}/v1"))
            .env("FLOWN6_MODEL", "test");
        if let Some(v) = sandbox {
            c.env("FLOWN6_NET_SANDBOX", v);
        }
        let o = c.stdin(Stdio::null()).output().expect("spawn");
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        (o, text)
    };
    let own_ns = std::fs::read_link("/proc/self/ns/net").expect("ns");
    let (o, text) = start(None);
    assert!(
        text.contains(&format!("|{port}")),
        "{text}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        !text.contains(&format!("netns={}", own_ns.display())),
        "{text}"
    );
    let (o, text) = start(Some("0"));
    assert!(
        text.contains("bridge=\n"),
        "{text}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        text.contains(&format!("netns={}", own_ns.display())),
        "{text}"
    );
}

/// A cloud embedding service without the consent of the case: refused before any connection (and,
/// for `run --embed`, before the run), with the option that gives it. `.invalid` never resolves.
#[test]
fn embed_names_the_option_for_the_consent_of_the_case() {
    let tmp = tempfile::tempdir().expect("tmp");
    let cfg = tmp.path().join("cfg");
    let mut ai = flown6_ai::settings::AiSettings::default();
    ai.merge_from_ui(&serde_json::json!({
        "enabled": true,
        "embeddings": { "provider": "endpoint", "endpoint": { "baseUrl": "https://a.invalid/v1", "model": "m" } },
    }))
    .expect("settings");
    ai.set_consent("a.invalid", true, "admin");
    std::fs::create_dir_all(&cfg).expect("cfg");
    ai.write(&cfg).expect("write");
    let case = tmp.path().join("case.db");
    let image = tmp.path().join("image");
    std::fs::create_dir_all(&image).expect("image");
    let (case_s, cfg_s) = (s(&case), s(&cfg));
    let stderr = |o: &Output| String::from_utf8_lossy(&o.stderr).into_owned();

    let embed = ["embed", &case_s, "--config-dir", &cfg_s];
    for args in [
        embed.to_vec(),
        vec![
            "run",
            "--image",
            &s(&image),
            "--catalog",
            "catalog",
            "--out",
            &case_s,
            "--embed",
            "--config-dir",
            &cfg_s,
        ],
    ] {
        let o = run(&args);
        let e = stderr(&o);
        assert_eq!(code(&o), 1, "{e}");
        assert!(
            e.contains("a.invalid") && e.contains("--approve-cloud"),
            "{e}"
        );
        assert!(!case.exists(), "nothing was started");
        assert!(!flown6_case::store::default_notes(&case).exists());
    }

    // Given: recorded for the case; what fails now is the connection. Not asked for again.
    let o = run(&[&embed[..], &["--approve-cloud"]].concat());
    assert!(
        stderr(&o).contains("Consent for this case recorded"),
        "{}",
        stderr(&o)
    );
    let o = run(&embed);
    assert!(!stderr(&o).contains("--approve-cloud"), "{}", stderr(&o));
}
