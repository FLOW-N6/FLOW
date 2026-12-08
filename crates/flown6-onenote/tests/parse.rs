//! The reader against files of the synthetic writer, and against damaged data.
#![allow(clippy::unwrap_used)]

use flown6_onenote::build::{self, PageSpec};
use flown6_onenote::{Kind, Storage, detect, parse};

const T: i64 = 1_796_652_522;

fn sample() -> Vec<u8> {
    build::section(&[
        PageSpec {
            title: "Einkaufsliste".into(),
            paragraphs: vec![
                "Brot und Käse".into(),
                "Treffpunkt Bahnhof 14:00 – Gleis 3".into(),
                "Siehe https://example.org/plan".into(),
            ],
            time: T,
            attachment: Some(("plan.txt".into(), b"Plan: alles".to_vec(), ".txt".into())),
            earlier: Some("Treffpunkt Hafen".into()),
        },
        PageSpec {
            title: "Zweite Seite".into(),
            paragraphs: vec!["Nur ein Satz.".into()],
            time: T + 3600,
            ..PageSpec::default()
        },
    ])
}

#[test]
fn section_pages_text_times_and_authors() {
    let data = sample();
    assert_eq!(detect(&data), Some((Kind::Section, false)));
    let doc = parse(&data).unwrap();
    assert_eq!(doc.kind, Kind::Section);
    assert_eq!(doc.expected_len, data.len() as u64);
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
    assert_eq!(doc.pages.len(), 2);
    let p = &doc.pages[0];
    assert_eq!(p.number, 1);
    assert!(p.linked);
    assert_eq!(p.title.as_deref(), Some("Einkaufsliste"));
    assert_eq!(p.title_lines, vec!["Einkaufsliste"]);
    assert_eq!(p.created, Some(T));
    assert_eq!(p.modified, Some(T + 60));
    assert_eq!(p.authors, vec!["Quorvin Testperson"]);
    let texts: Vec<&str> = p.paragraphs.iter().map(|x| x.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "Brot und Käse",
            "Treffpunkt Bahnhof 14:00 – Gleis 3",
            "Siehe https://example.org/plan"
        ]
    );
    assert_eq!(p.paragraphs[0].modified, Some(T + 30));
    assert_eq!(
        p.paragraphs[0].author.as_deref(),
        Some("Quorvin Testperson")
    );
    assert_eq!(p.links, vec!["https://example.org/plan"]);
    assert_eq!(p.revisions, 2);
    // The text the current revision replaced.
    assert_eq!(p.history.len(), 1);
    assert_eq!(p.history[0].text, "Treffpunkt Hafen");
    assert_eq!(doc.pages[1].title.as_deref(), Some("Zweite Seite"));
    assert_eq!(doc.pages[1].text(), "Nur ein Satz.");
}

#[test]
fn embedded_file_is_located() {
    let data = sample();
    let doc = parse(&data).unwrap();
    assert_eq!(doc.files.len(), 1);
    let f = &doc.files[0];
    assert_eq!(f.name.as_deref(), Some("plan.txt"));
    assert_eq!(f.storage, Storage::Inline);
    assert_eq!(f.page, Some(1));
    assert_eq!(doc.pages[0].files, vec![0]);
    let (off, len) = (f.offset.unwrap() as usize, f.size.unwrap() as usize);
    assert_eq!(&data[off..off + len], b"Plan: alles");
    assert_eq!(f.file_name(), "plan.txt");
    assert_eq!(
        doc.file_paths(),
        vec![Some("001 Einkaufsliste/plan.txt".to_string())]
    );
}

#[test]
fn table_of_contents() {
    let data = build::toc(&["Alpha.one", "Beta.one"]);
    assert_eq!(detect(&data), Some((Kind::Toc, false)));
    let doc = parse(&data).unwrap();
    let names: Vec<&str> = doc.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["Alpha.one", "Beta.one"]);
    assert!(
        doc.sections
            .iter()
            .all(|s| s.current && s.file_guid.is_some())
    );
}

#[test]
fn other_files_are_not_onenote() {
    assert_eq!(detect(b"PK\x03\x04"), None);
    assert!(parse(&[0u8; 2048]).is_err());
    let mut packaged = sample();
    packaged[48..64].copy_from_slice(&flown6_onenote::store::GUID_PACKAGING.0);
    assert_eq!(detect(&packaged), Some((Kind::Section, true)));
    assert!(matches!(
        parse(&packaged),
        Err(flown6_onenote::Error::Unsupported(_))
    ));
}

/// Truncated and damaged files: never a panic, and what is intact is still read.
#[test]
fn damaged_data_does_not_panic() {
    let data = sample();
    for cut in (0..data.len()).step_by(97) {
        let _ = parse(&data[..cut]);
    }
    let mut x: u32 = 0x1234_5678;
    for _ in 0..400 {
        let mut d = data.clone();
        for _ in 0..8 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let i = 1024 + (x as usize) % (d.len() - 1024);
            d[i] = (x >> 8) as u8;
        }
        let _ = parse(&d);
    }
    // Header length larger than the data: warning, content still read.
    let doc = parse(&data[..data.len() - 8]).unwrap();
    assert!(!doc.warnings.is_empty());
}
