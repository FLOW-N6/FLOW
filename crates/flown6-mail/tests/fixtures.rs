//! The synthetic Outlook fixtures of the catalog (ADR 0085): a PST written by an independent
//! writer (pstsmith, MIT, generator kept outside the repo) and an MSG from `msg::build`.

use flown6_mail::{Format, Item, mapi};
use std::path::PathBuf;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../catalog/fixtures/com.microsoft.Outlook/seed")
        .join(rel)
}

const PST: &str = "Users/quorvin/Documents/Outlook-Dateien/quorvin.pst";
const MSG: &str = "Users/quorvin/Desktop/Quartalsbericht.msg";

fn items(path: &PathBuf) -> (Vec<Item>, flown6_mail::Summary) {
    let mut f = std::fs::File::open(path).expect("fixture");
    let format = flown6_mail::detect(&mut f).expect("format");
    let mut out = Vec::new();
    let sum = flown6_mail::walk(Box::new(f), format, &mut |i| {
        out.push(i);
        true
    })
    .expect("walk");
    (out, sum)
}

#[test]
fn pst_items_folders_attachments() {
    let path = fixture(PST);
    let (items, sum) = items(&path);
    assert_eq!(sum.error_count, 0, "{:?}", sum.errors);
    let subjects: Vec<String> = items
        .iter()
        .map(|i| i.props.text(mapi::SUBJECT).unwrap_or_default())
        .collect();
    assert!(
        subjects.contains(&"Quartalsbericht".to_string()),
        "{subjects:?}"
    );
    assert!(subjects.contains(&"Entwurf ohne Anhang".to_string()));
    assert!(subjects.contains(&"Re: Quartalsbericht".to_string()));
    assert!(subjects.contains(&"Weitergeleitet: Termin".to_string()));

    let main = items
        .iter()
        .find(|i| i.props.text(mapi::SUBJECT).as_deref() == Some("Quartalsbericht"))
        .expect("main");
    assert!(main.id.starts_with("nid:0x"), "{}", main.id);
    assert_eq!(
        main.props.body_text().as_deref(),
        Some("Hallo Ann,\r\nanbei der Bericht. Grüße")
    );
    assert!(main.props.body_html().is_some_and(|h| h.contains("Grüße")));
    assert_eq!(
        main.props.unix_time(mapi::CLIENT_SUBMIT_TIME),
        Some(1_792_396_800)
    );
    assert_eq!(main.recipients.len(), 2);
    let names: Vec<&str> = main
        .attachments
        .iter()
        .map(|a| a.file_name.as_str())
        .collect();
    assert_eq!(names, ["bericht.txt", "logo.png", "termin.msg"]);
    let txt = &main.attachments[0];
    assert_eq!(txt.size, Some(14));
    assert!(txt.path.ends_with("/bericht.txt"), "{}", txt.path);
    assert!(main.attachments[2].embedded);

    let data = flown6_mail::attachment_data(
        Box::new(std::fs::File::open(&path).expect("open")),
        txt.locator.as_ref().expect("locator"),
    )
    .expect("data");
    assert_eq!(data, b"Umsatz Q3: 42\n");

    let inner = items
        .iter()
        .find(|i| i.embedded_in.as_deref() == Some(main.id.as_str()))
        .expect("embedded");
    assert_eq!(inner.dir, main.attachments[2].path);

    let draft = items
        .iter()
        .find(|i| i.props.text(mapi::SUBJECT).as_deref() == Some("Entwurf ohne Anhang"))
        .expect("draft");
    assert!(draft.folder.ends_with("Projekte/2026"), "{}", draft.folder);
    let flags = draft.props.int(mapi::MESSAGE_FLAGS).unwrap_or(0);
    assert!(
        flags & mapi::MSGFLAG_UNSENT != 0 && flags & mapi::MSGFLAG_READ == 0,
        "{flags:x}"
    );
}

#[test]
fn msg_fixture_matches_builder() {
    let path = fixture(MSG);
    let (items, sum) = items(&path);
    assert_eq!(sum.error_count, 0);
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0].props.text(mapi::SUBJECT).as_deref(),
        Some("Quartalsbericht")
    );
    let mut f = std::fs::File::open(&path).expect("open");
    assert_eq!(flown6_mail::detect(&mut f), Some(Format::Msg));
}

/// Writes the MSG fixture: `cargo test -p flown6-mail --test fixtures -- --ignored write_msg`.
#[test]
#[ignore]
fn write_msg_fixture() {
    let data = flown6_mail::msg::build::message(
        "Quartalsbericht",
        "Hallo Ann, anbei der Bericht.",
        ("bericht.txt", b"Umsatz Q3: 42\n"),
        Some("Weitergeleitet: Termin"),
        // 2026-10-19T08:00:00Z
        (1_792_396_800 + 11_644_473_600) * 10_000_000,
    )
    .expect("build");
    let path = fixture(MSG);
    std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
    std::fs::write(path, data).expect("write");
}

#[test]
#[ignore]
fn dump_pst() {
    let (items, sum) = items(&fixture(PST));
    eprintln!("{sum:?}");
    for i in &items {
        eprintln!(
            "{} | {} | {:?} | {:?}",
            i.id,
            i.folder,
            i.props.text(mapi::SUBJECT),
            i.embedded_in
        );
        for a in &i.attachments {
            eprintln!(
                "   att {} {:?} emb={} method={:?} size={:?} props={:?}",
                a.path,
                a.locator,
                a.embedded,
                a.method(),
                a.size,
                a.props
                    .map
                    .keys()
                    .map(|k| format!("{k:04X}"))
                    .collect::<Vec<_>>()
            );
        }
    }
}

/// Reading back one record: only the wanted message and the ones embedded in it, with the same
/// content as in the full walk.
#[test]
fn pst_walk_of_one_message() {
    let path = fixture(PST);
    let (all, _) = items(&path);
    let main = all
        .iter()
        .find(|i| i.props.text(mapi::SUBJECT).as_deref() == Some("Quartalsbericht"))
        .expect("main");
    let nid = flown6_mail::item_nid(&main.id).expect("nid");
    assert_eq!(
        flown6_mail::item_nid(&format!("{}/att:3", main.id)),
        Some(nid)
    );
    assert_eq!(flown6_mail::item_nid("msg"), None);
    let mut f = std::fs::File::open(&path).expect("fixture");
    let mut got = Vec::new();
    flown6_mail::walk_message_borrowed(&mut f, Format::Pst, nid, &mut |i| {
        got.push(i);
        true
    })
    .expect("walk");
    let ids: Vec<&str> = got.iter().map(|i| i.id.as_str()).collect();
    let expected: Vec<&str> = all
        .iter()
        .filter(|i| i.id == main.id || i.embedded_in.as_deref() == Some(main.id.as_str()))
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(ids, expected);
    assert_eq!(got[0].folder, main.folder);
    assert_eq!(got[0].attachments.len(), main.attachments.len());
}

/// A crash while one item is converted costs this item; the others are still delivered.
#[test]
fn crash_on_one_item_is_counted() {
    let path = fixture(PST);
    let (all, _) = items(&path);
    let bad = all[0].id.clone();
    let mut got = Vec::new();
    let sum = flown6_mail::walk(
        Box::new(std::fs::File::open(&path).expect("open")),
        Format::Pst,
        &mut |i| {
            assert_ne!(i.id, bad, "test crash");
            got.push(i.id);
            true
        },
    )
    .expect("walk");
    assert_eq!(got.len(), all.len() - 1);
    assert_eq!((sum.items, sum.error_count), (all.len() - 1, 1));
    assert!(sum.errors[0].starts_with(&bad), "{:?}", sum.errors);
}
