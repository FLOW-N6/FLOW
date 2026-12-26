//! PII gate over every test file of the repository, also those no description names and those
//! outside of the catalog (`flowN6 validate` in the CI only sees the changed descriptions).

use flown6_engine::pii_scan::{PiiScan, scan_data, scan_file};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Test data of the image reader: disk images and archives, read as such.
const IMAGES: &str = "crates/flown6-image/tests/data";

/// Folders with test data, relative to the repository.
const FOLDERS: &[&str] = &[
    "catalog/fixtures",
    "catalog/truth",
    "agent/tests/fixtures",
    IMAGES,
    "crates/flown6-view/tests/fixtures",
    "docs/examples",
    "integrations/autopsy/tests/data",
    "integrations/plaso/tests/data",
];

/// Findings in files that existed before this scan (kind, exact place). Nothing new belongs here:
/// new test data is invented.
const KNOWN: &[(&str, &str)] = &[
    // Invented company name with a very common surname in the import example.
    (
        "name",
        "docs/examples/importer/data/rechnungen_2026.xlsx!xl/sharedStrings.xml",
    ),
];

/// Files inside of a disk image. The raw sectors of a file system are no text: NTFS alone replaces
/// the last two bytes of every sector of its structures. `None`: not an image with files.
fn scan_image(path: &Path, rel: &str) -> Option<PiiScan> {
    let dir = tempfile::tempdir().expect("tmp");
    let mut name = path.file_name()?.to_str()?.to_string();
    let mut r: Box<dyn Read> = Box::new(std::fs::File::open(path).expect("open"));
    while let Some(n) = name.strip_suffix(".gz") {
        r = Box::new(flate2::read::MultiGzDecoder::new(r));
        name = n.to_string();
    }
    let raw = dir.path().join(name);
    std::io::copy(&mut r, &mut std::fs::File::create(&raw).expect("create")).ok()?;
    let img = flown6_image::open_image(&raw).ok()?;
    let mut out = PiiScan::default();
    if img.entries().is_empty() {
        return None;
    }
    for e in img.entries() {
        let mut parts = vec![scan_data(e.path.as_bytes(), rel)];
        let mut data = Vec::new();
        // Huge files of the tests: the start is enough.
        let read = img
            .open(&e.path)
            .map(|f| f.take(1 << 20).read_to_end(&mut data));
        if let Ok(Ok(_)) = read {
            parts.push(scan_data(&data, &format!("{rel}!{}", e.path)));
        }
        for p in parts {
            out.hits.extend(p.hits);
            out.unread.extend(p.unread);
        }
    }
    Some(out)
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for p in rd.map(|e| e.expect("entry").path()) {
        if p.is_symlink() {
            continue;
        }
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn no_real_data_in_test_files() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Fixtures have paths over 260 characters (Windows: verbatim path).
    let repo = std::fs::canonicalize(repo).expect("repo");
    let mut found = Vec::new();
    for folder in FOLDERS {
        let started = std::time::Instant::now();
        let mut list = Vec::new();
        files(
            &folder.split('/').fold(repo.clone(), |d, s| d.join(s)),
            &mut list,
        );
        assert!(!list.is_empty(), "{folder} is missing");
        list.sort();
        for p in list {
            let rel = p.strip_prefix(&repo).expect("rel").display().to_string();
            let rel = rel.replace('\\', "/");
            // The programs that made the images are code, not data.
            if rel.starts_with(IMAGES) && rel.contains("/scripts/") {
                continue;
            }
            let image = rel.starts_with(IMAGES).then(|| scan_image(&p, &rel));
            let scan = image.flatten().unwrap_or_else(|| scan_file(&p, &rel));
            for u in &scan.unread {
                println!("not read: {} ({})", u.location, u.reason);
            }
            // Kind and place only: the test log is public.
            for h in &scan.hits {
                if !KNOWN.contains(&(h.kind, h.location.as_str())) {
                    found.push(format!("{}: {}", h.kind, h.location));
                }
            }
        }
        println!("{folder}: {:?}", started.elapsed());
    }
    found.dedup();
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}
