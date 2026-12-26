//! `flowN6 image`: create, verify, detect mismatch, JSON output, exit codes.
#![allow(clippy::unwrap_used)]

use std::process::{Command, Output};

fn flown6(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args(args)
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .env("FLOWN6_NO_RUN_STATUS", "1")
        .output()
        .unwrap()
}

/// Options without effect in the chosen kind of acquisition are refused, not ignored.
#[test]
fn create_refuses_options_without_effect() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    let file = src.join("a.txt");
    let out = dir.path().join("x");
    let run = |src: &std::path::Path, extra: &[&str]| {
        let mut args = vec![
            "image",
            "create",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        flown6(&args)
    };
    for extra in [
        &["--write-block"][..],
        &["--resume"],
        &["--verify-source"],
        &["--keep-rescue-image"],
        &["--decrypt", "both"],
        &["--repair", "off"],
        &["--retries", "3"],
        &["--give-up", "5"],
        &["--device-wait", "5"],
        &["--segment-size", "1G"],
        &["--compression", "best"],
    ] {
        let mut args = vec!["--select", "a.txt"];
        args.extend_from_slice(extra);
        let o = run(&src, &args);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(1), "{extra:?}: {err}");
        assert!(err.contains(extra[0]), "{extra:?}: {err}");
    }
    for extra in [
        &["--only-current"][..],
        &["--read-mode", "raw"],
        &["--mount", "x"],
    ] {
        let o = run(&file, extra);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert_eq!(o.status.code(), Some(1), "{extra:?}: {err}");
        assert!(err.contains(extra[0]), "{extra:?}: {err}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    // The environment applies generally and is not an option of this call.
    let o = Command::new(env!("CARGO_BIN_EXE_flowN6"))
        .args([
            "image",
            "create",
            src.to_str().unwrap(),
            "--select",
            "a.txt",
        ])
        .args(["-o", out.to_str().unwrap()])
        .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
        .env("FLOWN6_NO_RUN_STATUS", "1")
        .env("FLOWN6_GIVE_UP_SECS", "100")
        .env("FLOWN6_DEVICE_WAIT_SECS", "5")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn create_verify_and_detect_tampering() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    let data: Vec<u8> = (0..3u32 << 20).map(|i| (i % 253) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    for fmt in ["e01", "aff4", "raw"] {
        let out = dir.path().join(format!("img-{fmt}"));
        let o = flown6(&[
            "--json",
            "image",
            "create",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--format",
            fmt,
            "--case-number",
            "K-1",
            "--examiner",
            "Test",
            "--hash",
            "md5,sha1",
        ]);
        assert!(
            o.status.success(),
            "{fmt}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["state"], "done", "{fmt}");
        assert_eq!(v["verification"]["ok"], true, "{fmt}");
        assert_eq!(v["flown6_json"]["kind"], "image");
        let first = v["target"]["files"][0].as_str().unwrap().to_string();
        // verify reads the acquisition report next to the image.
        let o = flown6(&["image", "verify", &first]);
        assert!(
            o.status.success(),
            "{fmt} verify: {}",
            String::from_utf8_lossy(&o.stdout)
        );
        assert!(String::from_utf8_lossy(&o.stdout).contains(" match"));
        // wrong expected value → exit 2
        let o = flown6(&["image", "verify", &first, "--sha256", &"0".repeat(64)]);
        assert_eq!(o.status.code(), Some(2), "{fmt}");
    }
    // Target already exists → input error (1)
    let o = flown6(&[
        "image",
        "create",
        src.to_str().unwrap(),
        "-o",
        dir.path().join("img-e01").to_str().unwrap(),
    ]);
    assert_eq!(
        o.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Without an acquisition report, `image verify` compares the hashes stored in the image
/// (E01 `hash`/`digest`, AFF4 `aff4:hash`); a modified image is a mismatch.
#[test]
fn verify_uses_hashes_stored_in_the_image() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    let data: Vec<u8> = (0..1u32 << 20).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    for (fmt, n) in [("e01", 2), ("aff4", 3)] {
        let out = dir.path().join(format!("s-{fmt}"));
        let o = flown6(&[
            "--json",
            "image",
            "create",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--format",
            fmt,
            "--hash",
            "md5,sha1",
        ]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let first = v["target"]["files"][0].as_str().unwrap().to_string();
        for e in std::fs::read_dir(dir.path()).unwrap() {
            let p = e.unwrap().path();
            if p.to_string_lossy().ends_with(".acquire.json") {
                std::fs::remove_file(p).unwrap();
            }
        }
        let o = flown6(&["--json", "image", "verify", &first]);
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert!(o.status.success(), "{fmt}: {v}");
        assert_eq!(v["ok"], true, "{fmt}: {v}");
        assert_eq!(v["report"], serde_json::Value::Null, "{fmt}");
        assert_eq!(v["compared"].as_array().unwrap().len(), n, "{fmt}: {v}");
        assert!(v["stored"]["md5"].is_string(), "{fmt}: {v}");
        // A wrong expected value given explicitly still wins over the stored one.
        let o = flown6(&["image", "verify", &first, "--md5", &"0".repeat(32)]);
        assert_eq!(o.status.code(), Some(2), "{fmt}");
    }
}

#[test]
fn devices_lists_json() {
    let o = flown6(&["--json", "image", "devices"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(v["path"].is_string() && v["size"].is_number());
    }
}

/// `image verify` also finds the report next to a raw image with its own extension
/// (`disk.bin` → `disk.bin.acquire.json`).
#[test]
fn verify_finds_report_of_raw_image_with_other_extension() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.dat");
    std::fs::write(&src, vec![7u8; 1 << 20]).unwrap();
    let out = dir.path().join("disk.bin");
    let o = flown6(&[
        "image",
        "create",
        src.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--format",
        "raw",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(dir.path().join("disk.bin.acquire.json").is_file());
    let o = flown6(&["--json", "image", "verify", out.to_str().unwrap()]);
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["compared"].as_array().unwrap().len(), 3);
}

/// `image scan`: a key that does not fit is exit 2 with and without `--json`; the value
/// appears in no output.
#[test]
fn scan_exit_code_is_independent_of_json() {
    let img = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../flown6-image/tests/data/crypt/luks1.img.gz"
    );
    for json in [false, true] {
        let mut wrong = vec![
            "image",
            "scan",
            img,
            "--unlock",
            "password:ganz-falsch-4711",
        ];
        let mut right = vec!["image", "scan", img, "--unlock", "password:buddler-test"];
        if json {
            wrong.insert(0, "--json");
            right.insert(0, "--json");
        }
        let o = flown6(&wrong);
        assert_eq!(
            o.status.code(),
            Some(2),
            "json={json}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(!all.contains("ganz-falsch-4711"), "{all}");
        let o = flown6(&right);
        assert_eq!(o.status.code(), Some(0), "json={json}");
        assert!(!String::from_utf8_lossy(&o.stdout).contains("buddler-test"));
    }
    // Without a key: only detect.
    assert_eq!(flown6(&["image", "scan", img]).status.code(), Some(0));
}

/// Keys without the command line (process list): `FLOWN6_UNLOCK` (one spec per line) and
/// `password:-` (one line of stdin).
#[test]
fn unlock_via_env_and_stdin() {
    use std::io::Write;
    use std::process::Stdio;
    let img = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../flown6-image/tests/data/crypt/luks1.img.gz"
    );
    let scan = |env: Option<&str>, unlock: Option<&str>, stdin: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
        c.args(["image", "scan", img])
            .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
            .env("FLOWN6_NO_RUN_STATUS", "1")
            .env_remove("FLOWN6_UNLOCK")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(e) = env {
            c.env("FLOWN6_UNLOCK", e);
        }
        if let Some(u) = unlock {
            c.args(["--unlock", u]);
        }
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let o = child.wait_with_output().unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(
            !all.contains("buddler-test") && !all.contains("falsch"),
            "{all}"
        );
        o.status.code()
    };
    // Environment: blank lines and CRLF are fine; a wrong key alone fails.
    assert_eq!(
        scan(Some("\r\npassword:buddler-test\r\n"), None, ""),
        Some(0)
    );
    assert_eq!(scan(Some("password:falsch"), None, ""), Some(2));
    // stdin, also from the environment.
    assert_eq!(scan(None, Some("password:-"), "buddler-test\n"), Some(0));
    assert_eq!(scan(None, Some("password:-"), "falsch\n"), Some(2));
    assert_eq!(scan(Some("password:-"), None, "buddler-test\r\n"), Some(0));
    // stdin ends before the key: input error.
    assert_eq!(scan(None, Some("password:-"), ""), Some(1));
}

/// If a pipeline step fails, the acquisition report says so; the image stays valid.
#[test]
fn failed_pipeline_step_is_recorded_in_report() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    std::fs::write(&src, vec![1u8; 1 << 20]).unwrap();
    let o = flown6(&[
        "image",
        "create",
        src.to_str().unwrap(),
        "-o",
        dir.path().join("p").to_str().unwrap(),
        "--then-run",
        dir.path().join("fall").to_str().unwrap(),
        "--catalog",
        dir.path().join("kein-katalog").to_str().unwrap(),
    ]);
    assert_eq!(
        o.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("p.acquire.json")).unwrap()).unwrap();
    assert_eq!(v["state"], "done");
    assert!(
        v["pipeline"][0]
            .as_str()
            .unwrap()
            .starts_with("Processing failed"),
        "{v}"
    );
}

/// `--then-run` on an existing case file: exit 1 before the acquisition, nothing is written.
#[test]
fn then_run_refuses_existing_case_before_imaging() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    std::fs::write(&src, vec![1u8; 1 << 20]).unwrap();
    let fall = dir.path().join("fall");
    std::fs::create_dir_all(&fall).unwrap();
    std::fs::write(fall.join("case.db"), b"alt").unwrap();
    let o = flown6(&[
        "image",
        "create",
        src.to_str().unwrap(),
        "-o",
        dir.path().join("p").to_str().unwrap(),
        "--then-run",
        fall.to_str().unwrap(),
        "--catalog",
        "catalog",
    ]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(std::fs::read(fall.join("case.db")).unwrap(), b"alt");
    assert!(
        !dir.path().join("p.acquire.json").exists(),
        "no acquisition"
    );
    assert!(!dir.path().join("p.E01").exists(), "no image");
}

/// `--then-run --json`: exactly one JSON object on stdout, `{ "image": …, "run": … }`, both with
/// the supervised child process and in-process.
#[test]
fn then_run_json_is_one_object() {
    use std::io::Read;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(
        std::fs::File::open(root.join("crates/flown6-image/tests/data/fs/deleted-fat12.img.gz"))
            .unwrap(),
    )
    .read_to_end(&mut raw)
    .unwrap();
    for isolated in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("q.img");
        std::fs::write(&src, &raw).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_flowN6"));
        cmd.args(["--json", "image", "create"])
            .arg(&src)
            .arg("-o")
            .arg(dir.path().join("p"))
            .arg("--then-run")
            .arg(dir.path().join("fall"))
            .arg("--catalog")
            .arg(root.join("catalog"))
            .args(["--platform", "android"])
            .env("FLOWN6_CONFIG_DIR", env!("CARGO_TARGET_TMPDIR"))
            .env("FLOWN6_NO_RUN_STATUS", "1")
            .env_remove("FLOWN6_CATALOG")
            .stdin(std::process::Stdio::null());
        if isolated {
            cmd.env_remove("FLOWN6_NO_ISOLATION");
        } else {
            cmd.env("FLOWN6_NO_ISOLATION", "1");
        }
        let o = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&o.stdout);
        assert_eq!(
            o.status.code(),
            Some(0),
            "isolated={isolated}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1, "isolated={isolated}: {stdout}");
        let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v["flown6_json"]["kind"], "image-run", "{v}");
        assert_eq!(v["image"]["state"], "done", "{v}");
        assert!(v["run"].is_object(), "isolated={isolated}: {v}");
        assert!(v["run"].get("flown6_json").is_none(), "{v}");
        assert!(
            !dir.path().join("fall/.flown6-run-stdout.tmp").exists(),
            "captured output removed"
        );
    }
}

/// IMG-5: logical containers (AFF4-L, ZIP) are re-verified file by file; an AFF4-L container
/// also without its `.files.csv` (hashes stored inside it), and a missing file fails.
#[test]
fn verify_logical_containers() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("o")).unwrap();
    std::fs::write(src.join("o/a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("o/b.txt"), b"beta").unwrap();
    for fmt in ["aff4l", "zip"] {
        let out = dir.path().join(format!("l-{fmt}"));
        let o = flown6(&[
            "--json",
            "image",
            "create",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--select",
            "o",
            "--format",
            fmt,
        ]);
        assert!(
            o.status.success(),
            "{fmt}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let first = v["target"]["files"][0].as_str().unwrap().to_string();
        let o = flown6(&["--json", "image", "verify", &first]);
        assert!(
            o.status.success(),
            "{fmt}: {}",
            String::from_utf8_lossy(&o.stdout)
        );
        let r: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["overall_match"], true, "{r}");
        assert_eq!(r["logical"]["matched"], 2, "{r}");
        // Without the hash list next to it: the hashes inside the container (AFF4-L) or the
        // list inside the zip still compare every file.
        let csv = std::path::Path::new(&first).with_extension("files.csv");
        std::fs::remove_file(&csv).unwrap();
        let o = flown6(&["--json", "image", "verify", &first]);
        let r: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert!(o.status.success(), "{fmt}: {r}");
        assert_eq!(r["logical"]["matched"], 2, "{r}");
        // A list naming a file the container does not hold: exit 2, the file named.
        std::fs::write(
            &csv,
            format!(
                "path,sha256\no/a.txt,{}\nmissing.txt,{}\n",
                "0".repeat(64),
                "1".repeat(64)
            ),
        )
        .unwrap();
        let o = flown6(&["image", "verify", &first]);
        assert_eq!(o.status.code(), Some(2), "{fmt}");
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(
            text.contains("missing: missing.txt")
                && text.contains("differs: o/a.txt")
                && text.contains("not listed: o/b.txt"),
            "{text}"
        );
    }
}

/// The acquisition report is sealed (ADR 0091 phase 7): `flowN6 audit acquisition` accepts it as
/// written and refuses it after a change.
#[test]
fn acquisition_report_is_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    std::fs::write(&src, vec![7u8; 1 << 20]).unwrap();
    let out = dir.path().join("img");
    let o = flown6(&[
        "--json",
        "image",
        "create",
        src.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--format",
        "raw",
        "--examiner",
        "Test",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let report = v["reportFile"].as_str().unwrap().to_string();
    let o = flown6(&["audit", "acquisition", "--report", &report]);
    assert!(
        o.status.success(),
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("intact"));
    let text = std::fs::read_to_string(&report).unwrap();
    std::fs::write(&report, text.replace("\"Test\"", "\"Someone else\"")).unwrap();
    let o = flown6(&["audit", "acquisition", "--report", &report]);
    assert_eq!(o.status.code(), Some(2));
}
