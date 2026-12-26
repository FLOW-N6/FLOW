//! OneNote sections (ADR 0092): embedded files as files under `[onenote]/…`, and a lone section
//! or table of contents as the source.

use flown6_image::ImageSource;
use flown6_onenote::build::{self, PageSpec};
use std::io::Read;

fn read(img: &dyn ImageSource, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    img.open(path)
        .expect("open")
        .read_to_end(&mut v)
        .expect("read");
    v
}

fn section() -> Vec<u8> {
    build::section(&[
        PageSpec {
            title: "Notizen / Juni".into(),
            paragraphs: vec!["Text".into()],
            time: 1_796_652_522,
            attachment: Some((
                "vertrag.txt".into(),
                b"Vertragstext".to_vec(),
                ".txt".into(),
            )),
            ..PageSpec::default()
        },
        PageSpec {
            title: "Ohne Anhang".into(),
            paragraphs: vec!["Nur Text".into()],
            time: 1_796_652_600,
            ..PageSpec::default()
        },
    ])
}

#[test]
fn section_in_a_directory() {
    let dir = tempfile::tempdir().expect("tmp");
    std::fs::create_dir_all(
        dir.path()
            .join("Users/a/Documents/OneNote-Notizbücher/Arbeit"),
    )
    .expect("mkdir");
    std::fs::write(
        dir.path()
            .join("Users/a/Documents/OneNote-Notizbücher/Arbeit/Projekte.one"),
        section(),
    )
    .expect("write");
    let img = flown6_image::detect::open_image(dir.path()).expect("open");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    let want = "[onenote]/Users/a/Documents/OneNote-Notizbücher/Arbeit/Projekte.one/001 Notizen _ Juni/vertrag.txt";
    assert!(paths.contains(&want), "{paths:?}");
    assert_eq!(read(img.as_ref(), want), b"Vertragstext");
    let e = img.entry(want).expect("entry");
    assert_eq!(e.size, 12);
    assert_eq!(e.mtime, Some(1_796_652_582));
}

#[test]
fn lone_section_and_toc_as_source() {
    let dir = tempfile::tempdir().expect("tmp");
    let one = dir.path().join("Abschnitt.one");
    std::fs::write(&one, section()).expect("write");
    let img = flown6_image::detect::open_image(&one).expect("open");
    assert_eq!(img.kind(), "one");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"Abschnitt.one"), "{paths:?}");
    assert!(
        paths.contains(&"[onenote]/Abschnitt.one/001 Notizen _ Juni/vertrag.txt"),
        "{paths:?}"
    );
    // Renamed: the extension of the content is appended.
    let toc = dir.path().join("export.bin");
    std::fs::write(&toc, build::toc(&["Abschnitt.one"])).expect("write");
    let img = flown6_image::detect::open_image(&toc).expect("open");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["export.bin.onetoc2"]);
}

#[test]
fn damaged_section_lists_nothing_and_does_not_fail_the_image() {
    let dir = tempfile::tempdir().expect("tmp");
    let mut data = section();
    let root = u64::from_le_bytes(data[172..180].try_into().expect("8")) as usize;
    data[root] ^= 0xFF;
    std::fs::write(dir.path().join("kaputt.one"), &data).expect("write");
    let img = flown6_image::detect::open_image(dir.path()).expect("open");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["kaputt.one"]);
    assert!(
        img.warnings().iter().any(|w| w.contains("kaputt.one")),
        "{:?}",
        img.warnings()
    );
}
