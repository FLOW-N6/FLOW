//! Case schema 12 (ADR 0088 addendum): files that are not (fully) hashed keep their
//! `source_files` row with a `hash_note` (decisions image-F5, image-F11), and file times keep
//! their milliseconds and the NTFS `$FILE_NAME` times (image-F12).

use flown6_catalog::{Catalog, parse_yaml};
use flown6_image::{Entry, ImageError, ImageSource, ReadSeek, Result, T_B, T_M, Volume};

const FILES: &str = r#"
schema: 1
id: windows/filesystem/timestamps
version: 1
app: { package: filesystem, versions: [] }
platform: windows
category: filesystem
source: { kind: file, path_glob: "**/*" }
fields:
  path: { from: path, type: string, key: true }
  size: { from: size, type: integer }
  mtime: { from: mtime, type: datetime, format: unix_s, tz: utc, nullable: true }
  fn_btime: { from: fn_btime, type: datetime, format: unix_ms, tz: utc, nullable: true }
  sha256: { from: sha256, type: string, nullable: true }
fixtures: [fixtures/x/a.txt]
ground_truth: [truth/x/t.jsonl]
"#;

const GIB: u64 = 1 << 30;
/// Readable (allocated) bytes of the file with the implausible size.
const ALLOCATED: u64 = 4096;
const VOLUME: u64 = 1 << 20;

struct Fake {
    entries: Vec<Entry>,
}

impl ImageSource for Fake {
    fn kind(&self) -> String {
        "test".into()
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match path {
            "small.txt" => Ok(Box::new(std::io::Cursor::new(b"hello".to_vec()))),
            // Only the allocated part exists; reading more would be an error of the test.
            "huge.bin" => Ok(Box::new(std::io::Cursor::new(vec![
                7u8;
                ALLOCATED as usize
            ]))),
            // Holes read as zeros; the extractor only looks at the head (the hash skips it).
            "sparse.bin" => Ok(Box::new(std::io::Cursor::new(vec![0u8; 65_536]))),
            other => Err(ImageError::NoSuchFile(format!("{other} must not be read"))),
        }
    }
    fn image_hash(&self) -> Result<String> {
        Ok("0".repeat(64))
    }
    fn volumes(&self) -> Vec<Volume> {
        vec![Volume {
            location: String::new(),
            description: "the image".into(),
            filesystem: "NTFS".into(),
            size: VOLUME,
            ..Default::default()
        }]
    }
    fn allocated(&self, path: &str) -> Option<u64> {
        match path {
            "sparse.bin" => Some(0),
            "huge.bin" => Some(ALLOCATED),
            "small.txt" => Some(4096),
            _ => None,
        }
    }
}

fn image() -> Fake {
    let mut small = Entry::new("small.txt", 5);
    small.set_unix_ms(T_M, Some(1_700_000_000_123));
    small.set_unix_ms(T_B, Some(1_600_000_000_000));
    small.set_fn_times(Some([
        Some(1_600_000_500_250),
        None,
        None,
        Some(1_650_000_000_000),
    ]));
    let mut sparse = Entry::new("sparse.bin", 2 * GIB);
    sparse.mtime = Some(1_700_000_000);
    // Larger than the allocated data plus the whole volume: a damaged size field.
    let huge = Entry::new("huge.bin", 1 << 50);
    let mut entries = vec![small, sparse, huge];
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Fake { entries }
}

#[test]
fn unhashed_and_partly_hashed_files_keep_their_row() {
    let dir = tempfile::tempdir().expect("tmp");
    let catalog = Catalog {
        root: dir.path().join("catalog"),
        skipped: Vec::new(),
        descriptions: vec![flown6_catalog::Loaded {
            desc: parse_yaml(FILES).expect("yaml"),
            sha256: "0".repeat(64),
            yaml: FILES.into(),
            file: dir.path().join("files.yaml"),
        }],
    };
    let opts = flown6_engine::RunOptions {
        created_at: Some("2026-11-27T00:00:00Z".into()),
        threads: 1,
        ..Default::default()
    };
    let out = dir.path().join("case.db");
    let img = image();
    let report = flown6_engine::run(&catalog, &img, &out, &opts, &mut |_| {}).expect("run");

    let case = rusqlite::Connection::open(&out).expect("case");
    type Row = (String, i64, String, Option<String>, Option<i64>);
    let rows: Vec<Row> = case
        .prepare(
            "SELECT path, size, sha256, hash_note, hashed_bytes FROM source_files ORDER BY path",
        )
        .expect("q")
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    // The implausible size stays recorded; the hashes cover the readable part, marked.
    let (_, size, sha, note, bytes) = &rows[0];
    assert_eq!(*size, 1 << 50);
    assert_eq!(sha.len(), 64);
    assert!(
        note.as_deref()
            .is_some_and(|n| n.starts_with("partial: implausible size")),
        "{note:?}"
    );
    assert_eq!(*bytes, Some(ALLOCATED as i64));
    // Whole file hashed: no note.
    assert_eq!(rows[1].0, "small.txt");
    assert_eq!((rows[1].3.as_deref(), rows[1].4), (None, None));
    // Fully sparse: row kept without hashes.
    let (path, size, sha, note, bytes) = &rows[2];
    assert_eq!((path.as_str(), *size), ("sparse.bin", (2 * GIB) as i64));
    assert!(sha.is_empty());
    assert!(
        note.as_deref()
            .is_some_and(|n| n.starts_with("not hashed: ")),
        "{note:?}"
    );
    assert_eq!(*bytes, Some(0));

    // Every file has its record; a partial hash is no file hash of the record.
    let data: Vec<serde_json::Value> = case
        .prepare("SELECT data FROM artifacts ORDER BY id")
        .expect("q")
        .query_map([], |r| r.get::<_, String>(0))
        .expect("rows")
        .map(|r| serde_json::from_str(&r.expect("row")).expect("json"))
        .collect();
    assert_eq!(data.len(), 3, "{data:?}");
    for d in &data {
        match d["path"].as_str() {
            Some("small.txt") => assert_eq!(d["sha256"].as_str().map(str::len), Some(64)),
            _ => assert!(d["sha256"].is_null(), "{d}"),
        }
    }

    // Milliseconds and `$FILE_NAME` times.
    let (mms, bms, fnm, fnb): (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = case
        .query_row(
            "SELECT mtime_ms, btime_ms, fn_mtime, fn_btime FROM source_files WHERE path = 'small.txt'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("small");
    assert_eq!(
        (mms, bms, fnm, fnb),
        (
            Some(1_700_000_000_123),
            Some(1_600_000_000_000),
            Some(1_600_000_500_250),
            Some(1_650_000_000_000)
        )
    );
    let small = data
        .iter()
        .find(|d| d["path"] == "small.txt")
        .expect("small record");
    assert_eq!(small["mtime"], "2023-11-14T22:13:20.123Z");
    assert_eq!(small["fn_btime"], "2022-04-15T05:20:00Z");
    // The sparse file without sub-second precision keeps whole seconds.
    let sparse = data
        .iter()
        .find(|d| d["path"] == "sparse.bin")
        .expect("sparse record");
    assert_eq!(sparse["mtime"], "2023-11-14T22:13:20Z");

    // Both notes are warnings of the run.
    let notes: Vec<&String> = report
        .results
        .iter()
        .flat_map(|r| &r.files)
        .flat_map(|f| &f.notes)
        .collect();
    assert_eq!(notes.len(), 2, "{notes:?}");
    let problems = flown6_engine::problems(&report);
    let summary = problems.summary();
    assert_eq!(
        summary.by_stage.get("hash"),
        Some(&2),
        "{:?}",
        summary.by_stage
    );
}
