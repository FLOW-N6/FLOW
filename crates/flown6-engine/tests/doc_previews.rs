//! Preview images for documents (ADR 0029): the run option is in `meta.doc_previews` and in the
//! run report; when switched off, no thumbnail is created for a PDF and pdfium is not mentioned.
//! With `flown6-pdfthumb` and pdfium (`python3 tools/fetch_pdfium.py --dest target/debug/pdfium`)
//! the test also checks the thumbnail of the first page; without them the PDF stays without a
//! preview image and the run is still error-free.

use flown6_catalog::{Catalog, parse_yaml};

const YAML: &str = r#"
schema: 1
id: android/com.example.docs/files
version: 1
app: { package: com.example.docs, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "data/data/com.example.docs/databases/*.db", query: "SELECT id, path FROM files ORDER BY id" }
fields:
  id: { from: id, type: string, key: true }
  file: { from: path, type: media_ref, nullable: true }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

/// Single-page PDF, 200 × 100 points, left half black; no font.
fn minimal_pdf() -> Vec<u8> {
    let content = "0 0 100 100 re f\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    let n = objects.len() + 1;
    out.extend_from_slice(format!("xref\n0 {n}\n0000000000 65535 f \n").as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {n} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

/// Run over a directory image with one PDF; returns (`meta.doc_previews`,
/// `meta.preview_tools`, thumbnail of the PDF, report).
fn run(skip: bool) -> (String, String, Option<Vec<u8>>, flown6_engine::RunReport) {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().join("img");
    let docs = root.join("sdcard/Download");
    std::fs::create_dir_all(&docs).expect("docs");
    std::fs::write(docs.join("a.pdf"), minimal_pdf()).expect("write");
    let dbs = root.join("data/data/com.example.docs/databases");
    std::fs::create_dir_all(&dbs).expect("dbs");
    let conn = rusqlite::Connection::open(dbs.join("f.db")).expect("db");
    conn.execute_batch(
        "CREATE TABLE files(id TEXT, path TEXT);
         INSERT INTO files VALUES ('1', '/sdcard/Download/a.pdf');",
    )
    .expect("schema");
    drop(conn);
    let image = flown6_image::open_image(&root).expect("image");
    let catalog = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![flown6_catalog::Loaded {
            desc: parse_yaml(YAML).expect("yaml"),
            sha256: "0".repeat(64),
            yaml: YAML.into(),
            file: dir.path().join("files.yaml"),
        }],
    };
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-11T00:00:00Z".into()),
        threads: 1,
        skip_doc_previews: skip,
        ..Default::default()
    };
    let out = dir.path().join("case.db");
    let report =
        flown6_engine::run(&catalog, image.as_ref(), &out, &opts, &mut |_| {}).expect("run");
    assert_eq!(report.totals.media_resolved, 1);
    let conn = flown6_case::open_read_only(&out).expect("case");
    let meta = |key: &str| -> String {
        conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .expect("meta")
    };
    let (mime, thumb): (String, Option<Vec<u8>>) = conn
        .query_row("SELECT mime, thumb FROM media", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("media");
    assert_eq!(mime, "application/pdf");
    (meta("doc_previews"), meta("preview_tools"), thumb, report)
}

#[test]
fn option_is_recorded_and_switches_pdf_previews_off() {
    let (state, tools, thumb, report) = run(true);
    assert_eq!(state, "off");
    assert!(!report.meta.doc_previews);
    assert!(!tools.contains("pdfium"), "{tools}");
    assert_eq!(report.meta.preview_tools, tools);
    assert!(thumb.is_none(), "switched off: no thumbnail");
}

#[test]
fn pdf_gets_a_first_page_thumbnail_when_pdfium_is_there() {
    let (state, tools, thumb, report) = run(false);
    assert_eq!(state, "on");
    assert!(report.meta.doc_previews);
    assert_eq!(report.meta.preview_tools, tools);
    assert!(report.results[0].files[0].error.is_none());
    if flown6_engine::preview::pdf::renderer().is_none() {
        eprintln!("flown6-pdfthumb or pdfium missing – only the run without preview image checked");
        assert!(!tools.contains("pdfium"), "{tools}");
        assert!(thumb.is_none());
        return;
    }
    assert!(tools.contains("pdfium "), "{tools}");
    let thumb = thumb.expect("thumbnail of the first page");
    assert!(thumb.starts_with(b"\xFF\xD8\xFF"), "JPEG");
    assert_eq!(Some(thumb), run(false).2, "deterministic");
}
