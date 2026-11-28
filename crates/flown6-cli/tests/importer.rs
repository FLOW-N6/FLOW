//! ADR 0089: own importers. `importer test` on the documented examples, `importer list`, and a
//! run that loads them from `FLOWN6_IMPORTERS` and marks them in the case.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn flown6(args: &[&str], importers: Option<&Path>, config: &Path) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_flowN6"));
    c.args(args)
        .current_dir(repo())
        .env_remove("FLOWN6_CATALOG")
        .env_remove("FLOWN6_IMPORTERS")
        .env("FLOWN6_CONFIG_DIR", config)
        .stdin(Stdio::null());
    if let Some(i) = importers {
        c.env("FLOWN6_IMPORTERS", i);
    }
    c.output().expect("spawn flowN6")
}

#[test]
fn test_command_on_the_examples() {
    let tmp = tempfile::tempdir().expect("tmp");
    let ex = "docs/examples/importer";
    for (importer, expect) in [
        ("zeiterfassung", "person=Müller"),
        ("rechnungen", "kunde=Müller & Söhne"),
        ("zutritt", "ergebnis=refused"),
        ("telefonanlage", "von=+999 30 1234567"),
    ] {
        let o = flown6(
            &[
                "importer",
                "test",
                &format!("{ex}/{importer}.yaml"),
                &format!("{ex}/data"),
            ],
            None,
            tmp.path(),
        );
        let out = String::from_utf8_lossy(&o.stdout);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{importer}: {out}{}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(out.contains(expect), "{importer}: {out}");
        assert!(out.contains("0 conversion error(s)"), "{importer}: {out}");
    }
}

#[test]
fn run_loads_and_marks_importers() {
    let tmp = tempfile::tempdir().expect("tmp");
    let imp = tmp.path().join("importer/Firma");
    std::fs::create_dir_all(&imp).expect("mkdir");
    std::fs::copy(
        repo().join("docs/examples/importer/zutritt.yaml"),
        imp.join("zutritt.yaml"),
    )
    .expect("copy");
    std::fs::write(imp.join("kaputt.yaml"), "source: { kind: nope }\n").expect("write");
    let importers = tmp.path().join("importer");
    let cfg = tmp.path().join("cfg");

    let o = flown6(&["importer", "list", "--json"], Some(&importers), &cfg);
    let v: serde_json::Value = serde_json::from_str(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .next()
            .expect("line"),
    )
    .expect("json");
    assert_eq!(v["loaded"][0]["id"], "windows/custom.firma/zutritt");
    assert_eq!(v["errors"].as_array().map(Vec::len), Some(1));

    let out = tmp.path().join("case.db");
    let o = flown6(
        &[
            "run",
            "--catalog",
            "catalog",
            "--image",
            "docs/examples/importer/data",
            "--out",
            out.to_str().expect("p"),
            "--only",
            "windows/custom.firma/zutritt",
        ],
        Some(&importers),
        &cfg,
    );
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(
        err.contains("Own importers: windows/custom.firma/zutritt"),
        "{err}"
    );
    assert!(err.contains("kaputt.yaml not loaded"), "{err}");
    let c = rusqlite::Connection::open(&out).expect("case");
    let n: i64 = c
        .query_row(
            "SELECT count(*) FROM artifacts WHERE description_id = 'windows/custom.firma/zutritt'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(n, 2);
    let local: String = c
        .query_row(
            "SELECT value FROM meta WHERE key = 'local_descriptions'",
            [],
            |r| r.get(0),
        )
        .expect("meta");
    assert!(local.contains("\"status\":\"custom\""), "{local}");

    // `--no-importers` leaves them out.
    let o = flown6(
        &[
            "run",
            "--catalog",
            "catalog",
            "--image",
            "docs/examples/importer/data",
            "--out",
            tmp.path().join("b.db").to_str().expect("p"),
            "--no-importers",
            "--only",
            "windows/custom.firma/zutritt",
        ],
        Some(&importers),
        &cfg,
    );
    assert_ne!(
        o.status.code(),
        Some(0),
        "--only names an importer that is not loaded"
    );
}
