//! Mail containers (ADR 0085): attachments of PST/MSG files as files under `[mail]/…`, and a
//! lone PST/MSG as the source.

use flown6_image::ImageSource;
use std::io::Read;
use std::path::PathBuf;

fn read(img: &dyn ImageSource, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    img.open(path)
        .expect("open")
        .read_to_end(&mut v)
        .expect("read");
    v
}

fn outlook_fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../catalog/fixtures/com.microsoft.Outlook/seed")
        .join(rel)
}

#[test]
fn msg_in_a_directory() {
    let dir = tempfile::tempdir().expect("tmp");
    let data = flown6_mail::msg::build::message(
        "Report",
        "Hello",
        ("report.txt", b"numbers"),
        Some("Inner"),
        132_223_104_000_000_000,
    )
    .expect("build");
    std::fs::create_dir_all(dir.path().join("Users/a/Desktop")).expect("mkdir");
    std::fs::write(dir.path().join("Users/a/Desktop/q.msg"), &data).expect("write");
    let img = flown6_image::detect::open_image(dir.path()).expect("open");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"Users/a/Desktop/q.msg"), "{paths:?}");
    assert!(
        paths.contains(&"[mail]/Users/a/Desktop/q.msg/report.txt"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"[mail]/Users/a/Desktop/q.msg/forwarded.msg/inner.txt"),
        "{paths:?}"
    );
    assert_eq!(
        read(img.as_ref(), "[mail]/Users/a/Desktop/q.msg/report.txt"),
        b"numbers"
    );
    // Twice in a row (cache) and alternating.
    assert_eq!(
        read(img.as_ref(), "[mail]/Users/a/Desktop/q.msg/report.txt"),
        b"numbers"
    );
    assert_eq!(
        read(
            img.as_ref(),
            "[mail]/Users/a/Desktop/q.msg/forwarded.msg/inner.txt"
        ),
        b"inner"
    );
    let e = img
        .entry("[mail]/Users/a/Desktop/q.msg/report.txt")
        .expect("entry");
    assert_eq!(e.size, 7);
    let h = img
        .hash("[mail]/Users/a/Desktop/q.msg/report.txt")
        .expect("hash");
    assert_eq!(h.size, 7);
}

#[test]
fn lone_pst_as_source() {
    let pst = outlook_fixture("Users/quorvin/Documents/Outlook-Dateien/quorvin.pst");
    let img = flown6_image::detect::open_image(&pst).expect("open");
    assert_eq!(img.kind(), "pst");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"quorvin.pst"), "{paths:?}");
    let txt = paths
        .iter()
        .find(|p| p.starts_with("[mail]/quorvin.pst/") && p.ends_with("/bericht.txt"))
        .expect("attachment");
    assert_eq!(read(img.as_ref(), txt), b"Umsatz Q3: 42\n");
    let png = paths
        .iter()
        .find(|p| p.ends_with("/logo.png"))
        .expect("png");
    assert!(read(img.as_ref(), png).starts_with(b"\x89PNG"));
    assert!(img.image_hash().expect("hash").len() == 64);
}

#[test]
fn renamed_store_gets_its_extension() {
    let dir = tempfile::tempdir().expect("tmp");
    let src = outlook_fixture("Users/quorvin/Documents/Outlook-Dateien/quorvin.pst");
    let dst = dir.path().join("export.bin");
    std::fs::copy(src, &dst).expect("copy");
    let img = flown6_image::detect::open_image(&dst).expect("open");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"export.bin.pst"), "{paths:?}");
    assert!(
        paths
            .iter()
            .any(|p| p.starts_with("[mail]/export.bin.pst/")),
        "{paths:?}"
    );
}

/// Walking a large store takes seconds per GB: a cancellation stops it instead of waiting for
/// the whole walk, and nothing half-listed is reported as a damaged container.
#[test]
fn cancelled_mail_walk_stops_quietly() {
    let pst = outlook_fixture("Users/quorvin/Documents/Outlook-Dateien/quorvin.pst");
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let opts = flown6_image::OpenOptions {
        cancel: Some(cancel),
        ..Default::default()
    };
    let img = flown6_image::open_image_opts(&pst, &opts, &mut |_| {}).expect("open");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        ["quorvin.pst"],
        "no attachments after a cancellation"
    );
    assert!(img.warnings().is_empty(), "{:?}", img.warnings());

    // Without a cancellation the attachments are listed.
    let img = flown6_image::detect::open_image(&pst).expect("open");
    assert!(img.entries().len() > 1);
}
