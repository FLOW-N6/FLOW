//! CLI contract (section 2) for `flowN6 export`: without a TTY, `--json` parseable, exit codes,
//! determinism of every format; plus the CASE check in `flowN6 validate`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn flown6(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args(args)
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        // Status files of the runs (ADR 0014) not in the user's config folder.
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn flowN6")
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn json(o: &Output) -> serde_json::Value {
    let s = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "exactly one JSON object: {s}");
    serde_json::from_str(lines[0]).expect("stdout is JSON")
}

fn p(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

/// Case file from the reference example.
fn example_case(dir: &Path) -> PathBuf {
    let out = dir.join("case.db");
    let o = flown6(&[
        "run",
        "--image",
        "catalog/fixtures/com.example.chat/14.3.2",
        "--catalog",
        "catalog",
        "--out",
        p(&out),
        "--only",
        "android/com.example.chat/messages",
        "--no-image-hash",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    out
}

fn export(case: &Path, format: &str, out: &Path) -> serde_json::Value {
    let o = flown6(&[
        "export",
        p(case),
        "--format",
        format,
        "--out",
        p(out),
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let v = json(&o);
    assert_eq!(v["flown6_json"]["kind"], "export");
    assert_eq!(v["format"], format);
    assert_eq!(v["artifacts"], 5);
    v
}

fn shas(v: &serde_json::Value) -> Vec<String> {
    v["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|f| f["sha256"].as_str().expect("sha").to_string())
        .collect()
}

#[test]
fn every_format_is_deterministic() {
    let tmp = tempfile::tempdir().expect("tmp");
    let case = example_case(tmp.path());
    for (format, a, b) in [
        ("jsonl", "a.jsonl", "b.jsonl"),
        ("case", "a.jsonld", "b.jsonld"),
        ("parquet", "pa", "pb"),
    ] {
        let va = export(&case, format, &tmp.path().join(a));
        let vb = export(&case, format, &tmp.path().join(b));
        assert_eq!(shas(&va), shas(&vb), "{format} not deterministic");
    }
    // Byte comparison in addition to the reported hash.
    assert_eq!(
        std::fs::read(tmp.path().join("a.jsonl")).expect("r"),
        std::fs::read(tmp.path().join("b.jsonl")).expect("r")
    );
    assert_eq!(
        std::fs::read(tmp.path().join("a.jsonld")).expect("r"),
        std::fs::read(tmp.path().join("b.jsonld")).expect("r")
    );
    let pq = |d: &str| {
        std::fs::read(
            tmp.path()
                .join(d)
                .join("android.com_example_chat.messages.parquet"),
        )
        .expect("r")
    };
    assert_eq!(pq("pa"), pq("pb"));

    // A second run (different created_at) changes only what depends on created_at: jsonl not at all.
    let tmp2 = tempfile::tempdir().expect("tmp");
    let case2 = example_case(tmp2.path());
    let vc = export(&case2, "jsonl", &tmp2.path().join("c.jsonl"));
    assert_eq!(
        shas(&vc),
        shas(&export(&case, "jsonl", &tmp.path().join("d.jsonl")))
    );

    let text = std::fs::read_to_string(tmp.path().join("a.jsonl")).expect("r");
    let first: serde_json::Value =
        serde_json::from_str(text.lines().next().expect("line")).expect("json");
    assert_eq!(first["description_id"], "android/com.example.chat/messages");
    assert_eq!(first["data"]["body"], "hallo");
    assert_eq!(
        first["provenance"]["path"],
        "data/data/com.example.chat/databases/msgstore.db"
    );
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("a.jsonld")).expect("r"))
            .expect("json");
    let issues = flown6_export::validate_case_light(&doc);
    assert!(issues.is_empty(), "{issues:#?}");
}

#[test]
fn human_output_and_directory_target() {
    let tmp = tempfile::tempdir().expect("tmp");
    let case = example_case(tmp.path());
    let dir = tmp.path().join("outdir");
    std::fs::create_dir(&dir).expect("mkdir");
    let o = flown6(&["export", p(&case), "--format", "case", "--out", p(&dir)]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("5 artifacts exported as case"));
    assert!(dir.join("case.jsonld").is_file());
}

#[test]
fn input_errors_exit_1() {
    let tmp = tempfile::tempdir().expect("tmp");
    let missing = tmp.path().join("missing.db");
    let o = flown6(&[
        "export",
        p(&missing),
        "--format",
        "jsonl",
        "--out",
        p(&tmp.path().join("x.jsonl")),
    ]);
    assert_eq!(code(&o), 1);
    let bogus = tmp.path().join("bogus.db");
    std::fs::write(&bogus, b"kein sqlite").expect("w");
    let o = flown6(&[
        "export",
        p(&bogus),
        "--format",
        "jsonl",
        "--out",
        p(&tmp.path().join("x.jsonl")),
        "--json",
    ]);
    assert_eq!(code(&o), 1, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(o.stdout.is_empty());
    let case = example_case(tmp.path());
    let o = flown6(&[
        "export",
        p(&case),
        "--format",
        "xml",
        "--out",
        p(&tmp.path().join("x")),
    ]);
    assert_eq!(code(&o), 1);
    let o = flown6(&[
        "export",
        p(&case),
        "--format",
        "jsonl",
        "--out",
        p(&tmp.path().join("x")),
        "--max-media-size",
        "viel",
    ]);
    assert_eq!(code(&o), 1);
    // Parquet into an existing file: input error.
    let file = tmp.path().join("file.txt");
    std::fs::write(&file, b"x").expect("w");
    let o = flown6(&["export", p(&case), "--format", "parquet", "--out", p(&file)]);
    assert_eq!(code(&o), 1);
}

#[test]
fn html_writes_static_viewer() {
    let tmp = tempfile::tempdir().expect("tmp");
    let case = example_case(tmp.path());
    let o = flown6(&[
        "export",
        p(&case),
        "--format",
        "html",
        "--out",
        p(&tmp.path().join("html")),
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let out = tmp.path().join("html");
    assert!(out.join("index.html").is_file());
    let original = std::fs::read(&case).expect("case");
    assert_eq!(
        std::fs::read(out.join("case.db")).expect("copy"),
        original,
        "case.db byte-identisch"
    );
    let index = std::fs::read_to_string(out.join("index.html")).expect("index");
    assert!(
        !index.contains("https://"),
        "no external requests in the HTML export"
    );
}

#[test]
fn validate_appends_case_check() {
    let o = flown6(&[
        "validate",
        "catalog/descriptions/android/com.example.chat/messages.yaml",
        "--json",
    ]);
    assert_eq!(
        code(&o),
        0,
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let v = json(&o);
    let checks = v["checks"].as_array().expect("checks");
    let case = checks
        .iter()
        .find(|c| c["check"] == "case")
        .expect("case check missing");
    assert_eq!(case["passed"], true, "{case}");
    assert_eq!(case["details"]["case_version"], "1.5.0");
    assert!(case["details"]["nodes"].as_u64().is_some_and(|n| n > 10));
}

/// `flowN6 portable` (ADR 0032): package with media from the image, checksums, `--json`, exit codes.
#[test]
fn portable_builds_a_package_and_refuses_a_used_folder() {
    let dir = tempfile::tempdir().expect("tmp");
    std::fs::create_dir_all(dir.path().join("Fall")).expect("dir");
    let case = dir.path().join("Fall/case.db");
    let o = flown6(&[
        "run",
        "--image",
        "catalog/fixtures/com.example.chat/14.3.2",
        "--catalog",
        "catalog",
        "--out",
        p(&case),
        "--no-image-hash",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let out = dir.path().join("paket");
    let args = [
        "portable",
        p(&case),
        "--out",
        p(&out),
        "--image",
        "catalog/fixtures/com.example.chat/14.3.2",
        "--catalog",
        "catalog",
        "--no-viewer",
        "--json",
    ];
    let o = flown6(&args);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let v = json(&o);
    assert_eq!(v["flown6_json"]["kind"], "portable");
    let m = &v["media"];
    assert!(m["total"].as_u64().expect("total") > 0);
    assert_eq!(m["included"], m["total"]);
    assert_eq!(m["fromImage"], m["total"]);
    assert_eq!(v["viewer"], serde_json::Value::Null);
    assert!(out.join("Fall/case.db").is_file());
    assert_eq!(
        std::fs::read(out.join("Fall/case.db")).expect("copy"),
        std::fs::read(&case).expect("case")
    );
    // The working case gets no media store.
    assert!(!dir.path().join("Fall/case.media").exists());
    let sums = std::fs::read_to_string(out.join("SHA256SUMS.txt")).expect("sums");
    assert_eq!(
        sums.lines().count() as u64,
        v["files"].as_u64().expect("files")
    );
    assert!(sums.contains("  Fall/case.db\n"));

    // Second run into the same folder: input error, nothing is overwritten.
    let o = flown6(&args);
    assert_eq!(code(&o), 1);
    assert!(String::from_utf8_lossy(&o.stderr).contains("not empty"));
    assert!(out.join("Fall/case.db").is_file());
}

#[test]
fn existing_target_needs_overwrite() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let case = example_case(tmp.path());
    for (format, name) in [
        ("jsonl", "a.jsonl"),
        ("case", "c.jsonld"),
        ("parquet", "pq"),
        ("html", "html"),
    ] {
        let out = tmp.path().join(name);
        let args = |extra: &[&'static str]| {
            let mut v = vec!["export", p(&case), "--format", format, "--out", p(&out)];
            v.extend_from_slice(extra);
            flown6(&v)
        };
        assert_eq!(code(&args(&[])), 0, "{format}: erster Export");
        // Marker in the target: stays untouched without --overwrite.
        let marker = if out.is_dir() {
            out.join("marker.txt")
        } else {
            out.clone()
        };
        std::fs::write(&marker, b"alt").expect("marker");
        let o = args(&[]);
        assert_eq!(code(&o), 1, "{format}: without --overwrite");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("--overwrite"),
            "{format}"
        );
        assert_eq!(std::fs::read(&marker).expect("marker"), b"alt", "{format}");
        assert_eq!(
            code(&args(&["--overwrite"])),
            0,
            "{format}: with --overwrite"
        );
    }
    // Existing directory as the target of a file: the file inside it is checked.
    let dir = tmp.path().join("dir");
    std::fs::create_dir(&dir).expect("dir");
    let run = || flown6(&["export", p(&case), "--format", "jsonl", "--out", p(&dir)]);
    assert_eq!(code(&run()), 0);
    assert_eq!(code(&run()), 1);
}

/// Activity entries `export.<format>` of `case`'s sidecar, newest first.
fn export_entries(sidecar: &Path) -> Vec<flown6_case::activity::Activity> {
    let n = flown6_case::notes::Notes::open_unbound(sidecar).expect("sidecar");
    n.activity(100, None)
        .expect("activity")
        .into_iter()
        .filter(|a| a.action.starts_with("export."))
        .collect()
}

/// Every CLI export is logged in the sidecar with output path and SHA-256 (annotate-14); a
/// read-only sidecar only costs a warning.
#[test]
fn exports_are_logged_in_the_sidecar() {
    let tmp = tempfile::tempdir().expect("tmp");
    let case = example_case(tmp.path());
    let sidecar = flown6_case::store::default_notes(&case);
    let v = export(&case, "jsonl", &tmp.path().join("x.jsonl"));
    let sha = shas(&v)[0].clone();
    export(&case, "parquet", &tmp.path().join("pq"));
    let e = export_entries(&sidecar);
    assert_eq!(e.len(), 2, "{e:?}");
    assert_eq!(e[0].action, "export.parquet");
    let sums = flown6_case::file_sha256(&tmp.path().join("pq/SHA256SUMS.txt")).expect("sha");
    assert!(
        e[0].detail.as_deref().is_some_and(|d| d.contains(&sums)),
        "{e:?}"
    );
    assert_eq!(e[1].action, "export.jsonl");
    let d = e[1].detail.as_deref().unwrap_or_default();
    assert!(d.contains(&sha) && d.contains("x.jsonl"), "{d}");
    assert!(
        e[1].target
            .as_deref()
            .is_some_and(|t| t.ends_with("x.jsonl"))
    );

    // Read-only sidecar: the export succeeds with a warning.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o444)).expect("chmod");
        let ro = std::fs::OpenOptions::new()
            .write(true)
            .open(&sidecar)
            .is_err();
        let o = flown6(&[
            "export",
            p(&case),
            "--format",
            "jsonl",
            "--out",
            p(&tmp.path().join("y.jsonl")),
        ]);
        std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
        if ro {
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(err.contains("not recorded in the activity log"), "{err}");
            assert_eq!(export_entries(&sidecar).len(), 2);
        }
    }
}

/// Examiner tags and comments go into the CASE bundle only with `--annotations`, as
/// `uco-core:Annotation` on the annotated record (annotate-15).
#[test]
fn case_annotations_only_on_request() {
    let tmp = tempfile::tempdir().expect("tmp");
    let case = example_case(tmp.path());
    let key: String = rusqlite::Connection::open(&case)
        .expect("case")
        .query_row(
            "SELECT record_key FROM artifacts ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("record_key");
    {
        let n = flown6_case::notes::Notes::open(
            &flown6_case::store::default_notes(&case),
            &flown6_case::file_sha256(&case).expect("sha"),
        )
        .expect("notes");
        let target = flown6_case::notes::record_target(&key);
        let tag = n.create_tag("Relevant", "#ff0000", "anna").expect("tag");
        n.set_tag(std::slice::from_ref(&target), tag.id, true, "anna")
            .expect("set");
        n.add_note(&target, "Treffpunkt erwähnt", "anna")
            .expect("note");
    }
    let doc = |name: &str| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(tmp.path().join(name)).expect("r")).expect("json")
    };
    let annotations = |d: &serde_json::Value| -> Vec<serde_json::Value> {
        d["@graph"]
            .as_array()
            .expect("graph")
            .iter()
            .filter(|n| n["@type"] == "uco-core:Annotation")
            .cloned()
            .collect()
    };
    let v = export(&case, "case", &tmp.path().join("plain.jsonld"));
    assert!(v.get("annotations").is_none(), "{v}");
    assert!(annotations(&doc("plain.jsonld")).is_empty());

    let o = flown6(&[
        "export",
        p(&case),
        "--format",
        "case",
        "--annotations",
        "--out",
        p(&tmp.path().join("ann.jsonld")),
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
    let v = json(&o);
    assert_eq!(v["annotations"]["annotations"], 1, "{v}");
    assert_eq!(v["annotations"]["comments"], 1);
    let d = doc("ann.jsonld");
    let a = annotations(&d);
    assert_eq!(a.len(), 1);
    let tags: Vec<&str> = a[0]["uco-core:tag"]
        .as_array()
        .expect("tags")
        .iter()
        .filter_map(|t| t.as_str())
        .collect();
    assert!(tags.contains(&"Relevant"), "{tags:?}");
    let st = a[0]["uco-core:statement"][0].as_str().expect("statement");
    assert!(st.starts_with("Treffpunkt erwähnt — anna, "), "{st}");
    // The annotation points at the record that carries its record_key.
    let target = a[0]["uco-core:object"][0]["@id"].as_str().expect("object");
    let record = d["@graph"]
        .as_array()
        .expect("graph")
        .iter()
        .find(|n| n["@id"] == target)
        .expect("annotated record in the bundle");
    assert!(
        record["uco-core:tag"]
            .as_array()
            .expect("tags")
            .iter()
            .any(|t| t.as_str() == Some(&format!("record_key:{key}"))),
        "{record}"
    );
    assert!(flown6_export::validate_case_light(&d).is_empty());
    // The bundle lists the annotation too.
    let bundle = d["@graph"]
        .as_array()
        .expect("graph")
        .iter()
        .find(|n| n["@type"] == "uco-core:Bundle")
        .expect("bundle");
    assert!(
        bundle["uco-core:object"]
            .as_array()
            .expect("objects")
            .iter()
            .any(|o| o["@id"] == a[0]["@id"])
    );
    // Only for CASE.
    let o = flown6(&[
        "export",
        p(&case),
        "--format",
        "jsonl",
        "--annotations",
        "--out",
        p(&tmp.path().join("z.jsonl")),
    ]);
    assert_eq!(code(&o), 1);
    // The activity log says the bundle carries examiner annotations.
    let e = export_entries(&flown6_case::store::default_notes(&case));
    assert!(
        e[0].detail
            .as_deref()
            .is_some_and(|d| d.contains("with tags and comments")),
        "{e:?}"
    );
}
