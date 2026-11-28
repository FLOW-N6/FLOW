//! Local descriptions (ADR 0060) live in their own staging folder: a `binary` source
//! reads its `.ksy` from there, not from the official catalog.

#![allow(clippy::unwrap_used)]

use flown6_catalog::Catalog;
use flown6_catalog::local::{Entry, LocalCatalog, status, with_local};
use flown6_engine::{RunOptions, run};
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(from, to).unwrap();
}

#[test]
fn local_binary_description_reads_its_own_ksy() {
    let cat = repo().join("catalog");
    let tmp = tempfile::tempdir().unwrap();
    // Official catalog without the description and without the .ksy.
    let official = tmp.path().join("official");
    std::fs::create_dir_all(official.join("descriptions")).unwrap();
    // Staging folder with description and .ksy (as FLOW Identify writes them).
    let staging = tmp.path().join("fall/contrib/1");
    copy(
        &cat.join("descriptions/linux/utmp/wtmp.yaml"),
        &staging.join("descriptions/linux/utmp/wtmp.yaml"),
    );
    copy(
        &cat.join("formats/linux/glibc_utmp.ksy"),
        &staging.join("formats/linux/glibc_utmp.ksy"),
    );
    let mut catalog = Catalog::load(&official).unwrap();
    let mut lc = LocalCatalog::default();
    lc.upsert(Entry {
        root: staging.clone(),
        id: "linux/utmp/wtmp".into(),
        version: 1,
        sha256: String::new(),
        status: status::PENDING.into(),
        case: None,
        added_ms: 0,
    });
    let m = with_local(&mut catalog, &lc);
    assert_eq!(m.added, vec!["linux/utmp/wtmp".to_string()], "{m:?}");

    let image = flown6_image::open_image(&cat.join("fixtures/utmp/seed")).unwrap();
    let out = tmp.path().join("case.db");
    let opts = RunOptions {
        created_at: Some("2026-11-14T00:00:00Z".into()),
        image_label: "t".into(),
        any_platform: true,
        ..Default::default()
    };
    let report = run(&catalog, image.as_ref(), &out, &opts, &mut |_| {}).unwrap();
    let f = &report.results[0].files[0];
    assert!(f.error.is_none(), "{f:?}");
    let c = rusqlite::Connection::open(&out).unwrap();
    let n: i64 = c
        .query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))
        .unwrap();
    assert!(n > 0);
}
