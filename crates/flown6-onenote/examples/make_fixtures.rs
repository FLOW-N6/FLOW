//! Writes the synthetic catalog fixtures of `com.microsoft.OneNote` (ADR 0092):
//! `cargo run -p flown6-onenote --example make_fixtures -- catalog/fixtures/com.microsoft.OneNote/seed`
use flown6_onenote::build::{self, PageSpec};
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("target directory"));
    let dir = root.join("Users/quorvin/Documents/OneNote Notebooks/Projekt Lanterne");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let section = build::section(&[
        PageSpec {
            title: "Besprechung Oktober".into(),
            paragraphs: vec![
                "Treffpunkt Hafen, Lagerhalle 7".into(),
                "Übergabe am Freitag – 22:30 Uhr".into(),
                "Karte: https://example.org/karte".into(),
            ],
            time: 1_792_400_000,
            attachment: Some((
                "liste.txt".into(),
                b"Liste: 3 Kisten, 1 Transporter\n".to_vec(),
                ".txt".into(),
            )),
            earlier: Some("Treffpunkt Bahnhof".into()),
            no_page_times: false,
        },
        PageSpec {
            title: "Kontakte".into(),
            paragraphs: vec!["Ann Example 079 000 00 00".into()],
            time: 1_792_486_400,
            ..PageSpec::default()
        },
        // No creation and change time of its own: both come from its paragraphs, marked.
        PageSpec {
            title: "Notiz ohne Zeit".into(),
            paragraphs: vec!["Schlüssel liegt im Büro".into()],
            time: 1_792_572_800,
            no_page_times: true,
            ..PageSpec::default()
        },
    ]);
    std::fs::write(dir.join("Besprechungen.one"), section).expect("write");
    let toc = build::toc(&["Besprechungen.one", "Archiv.one"]);
    std::fs::write(dir.join("Open Notebook.onetoc2"), toc).expect("write");
}
