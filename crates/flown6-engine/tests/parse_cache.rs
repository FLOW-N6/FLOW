//! Shared preliminary work per source file (`extract::shared`) must not change the result: whether the
//! descriptions of an event log, a registry hive, an ESE database or a
//! plist each read the file themselves, share it, or run out of room midway – the case file
//! is the same, with one thread as with many.

use flown6_catalog::Catalog;
use std::path::{Path, PathBuf};

fn repo_catalog() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../catalog")
}

fn copy_tree(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).expect("read_dir") {
        let e = e.expect("entry");
        let dst = to.join(e.file_name());
        if e.file_type().expect("type").is_dir() {
            std::fs::create_dir_all(&dst).expect("mkdir");
            copy_tree(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), &dst).expect("copy");
        }
    }
}

#[test]
fn sharing_parsed_files_does_not_change_the_case_file() {
    let dir = tempfile::tempdir().expect("tmp");
    let img_root = dir.path().join("img");
    std::fs::create_dir_all(&img_root).expect("img");
    let fixtures = repo_catalog().join("fixtures");
    // Files read by several descriptions: Security/System.evtx (up to nine), SYSTEM with
    // transaction log (registry and shimcache), NTUSER.DAT (registry and shellbags), SRUDB.dat and
    // WebCacheV01.dat (two each, with lookup tables), plus plists.
    for seed in [
        "Microsoft.Windows.EventLog/seed",
        "Microsoft.Windows.Registry/seed",
        "Microsoft.Windows.Shellbags/seed",
        "Microsoft.Windows.SRUM/seed",
        "Microsoft.Windows.WebCache/seed",
        "com.apple.wifi/seed",
        "com.apple.commcenter/seed",
    ] {
        copy_tree(&fixtures.join(seed), &img_root);
    }
    // A second SYSTEM hive with AppCompatCache (same path in the seed, hence next to it).
    let second = img_root.join("Windows.old");
    std::fs::create_dir_all(&second).expect("mkdir");
    copy_tree(&fixtures.join("Microsoft.Windows.Shimcache/seed"), &second);
    let catalog = Catalog::load(&repo_catalog()).expect("catalog");
    let image = flown6_image::open_image(&img_root).expect("image");
    let mut reports = Vec::new();
    // Share nothing (every job reads for itself, as before the cache); share with one and with
    // many threads; a budget that runs out after a few rows (collecting is aborted, the
    // job reads as a stream); many threads with a tiny result buffer (back pressure).
    for (name, threads, cache, pending) in [
        ("off", 1, Some(0), None),
        ("on-1", 1, None, None),
        ("on-8", 8, None, None),
        ("tiny-8", 8, Some(20_000), None),
        ("on-8-backpressure", 8, None, Some(1)),
    ] {
        let out = dir.path().join(format!("{name}/case.db"));
        let opts = flown6_engine::RunOptions {
            created_at: Some("2026-11-15T00:00:00Z".into()),
            threads,
            parse_cache_limit: cache,
            pending_limit: pending,
            // Windows and iOS files in the same folder.
            any_platform: true,
            ..Default::default()
        };
        let r =
            flown6_engine::run(&catalog, image.as_ref(), &out, &opts, &mut |_| {}).expect("run");
        reports.push((name, r));
    }
    let (_, a) = &reports[0];
    let rows = |kind: &str| -> u64 {
        a.results
            .iter()
            .filter(|r| {
                catalog
                    .descriptions
                    .iter()
                    .any(|d| d.desc.id == r.id && d.desc.source.kind.as_str() == kind)
            })
            .map(|r| r.rows)
            .sum()
    };
    for kind in ["evtx", "registry", "shimcache", "shellbags", "ese", "plist"] {
        assert!(rows(kind) > 0, "no rows from {kind}");
    }
    for (name, b) in &reports[1..] {
        assert_eq!(a.totals, b.totals, "{name}");
        assert_eq!(a.results, b.results, "{name}");
        assert_eq!(
            a.case.sha256, b.case.sha256,
            "case file depends on sharing the preliminary work ({name})"
        );
    }
}
