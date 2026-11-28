#![allow(dead_code)]
//! Shared helpers: reference example from the catalog, an image with "real" data, staging.

use std::path::{Path, PathBuf};

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

pub fn catalog() -> PathBuf {
    repo().join("catalog")
}

pub fn reference_yaml() -> PathBuf {
    catalog().join("descriptions/android/com.example.chat/messages.yaml")
}

pub fn reference_fixture_dir() -> PathBuf {
    catalog().join("fixtures/com.example.chat/14.3.2")
}

pub fn reference_truth() -> PathBuf {
    catalog().join("truth/com.example.chat/14.3.2/truth.jsonl")
}

pub const DB: &str = "data/data/com.example.chat/databases/msgstore.db";

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for e in std::fs::read_dir(src).expect("rd").flatten() {
        let p = e.path();
        let t = dst.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).expect("copy");
        }
    }
}

/// A test "image": reference fixture (counts as real data here) plus further files with PII.
pub fn image_with_pii() -> tempfile::TempDir {
    let d = tempfile::tempdir().expect("tmp");
    let img = d.path().join("image");
    copy_dir(&reference_fixture_dir(), &img);
    let other = img.join("data/data/org.secret.app/databases");
    std::fs::create_dir_all(&other).expect("mkdir");
    let c = rusqlite::Connection::open(other.join("contacts.db")).expect("db");
    c.execute_batch(
        "CREATE TABLE people(id INTEGER PRIMARY KEY, name TEXT, mail TEXT, phone TEXT, note TEXT, lat REAL, lon REAL, photo BLOB);
         INSERT INTO people VALUES (1, 'Hansjoerg Wuethrich', 'hansjoerg.wuethrich@mailbox.zz', '+44 7700 900123', 'Geheimnis: Tresorcode 4711-0815', 47.376887, 8.541694, x'FFD8FFE000104A4649460001DEADBEEF');
         INSERT INTO people VALUES (2, 'Brunhilde Oberholzer', 'b.oberholzer@mailbox.zz', '+44 7700 900456', 'Wohnt Musterweg 12, Zuerich', 52.520008, 13.404954, NULL);",
    )
    .expect("setup");
    drop(c);
    let prefs = img.join("data/data/org.secret.app/shared_prefs");
    std::fs::create_dir_all(&prefs).expect("mkdir");
    std::fs::write(prefs.join("account.xml"), r#"<map><string name="user">hansjoerg.wuethrich@mailbox.zz</string><string name="token">sk-live-abcdef0123456789</string></map>"#).expect("w");
    std::fs::write(
        img.join("data/data/org.secret.app/state.json"),
        r#"{"owner":"Brunhilde Oberholzer","lastSearch":"Scheidungsanwalt Zuerich"}"#,
    )
    .expect("w");
    d
}

pub fn staging_with_reference(tmp: &Path, image: &Path) -> flown6_contrib::staging::Staging {
    let st = flown6_contrib::staging::Staging::open(&tmp.join("staging")).expect("staging");
    st.write_description(
        &std::fs::read_to_string(reference_yaml()).expect("yaml"),
        None,
    )
    .expect("write");
    std::fs::copy(reference_truth(), st.private_truth()).expect("truth");
    st.save_session(&flown6_contrib::staging::Session {
        image: Some(image.display().to_string()),
        catalog: Some(catalog().display().to_string()),
        ..Default::default()
    })
    .expect("session");
    st
}

/// All text cells (≥ 5 characters) and blobs (≥ 8 bytes) of all SQLite files plus values from
/// text/JSON/XML files of a directory.
pub fn blocklist(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for p in walk(dir) {
        let data = std::fs::read(&p).unwrap_or_default();
        if data.starts_with(b"SQLite format 3\0") {
            let c = rusqlite::Connection::open_with_flags(
                &p,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .expect("open");
            let tables: Vec<String> = c
                .prepare("SELECT name FROM sqlite_master WHERE type='table'")
                .expect("p")
                .query_map([], |r| r.get(0))
                .expect("q")
                .flatten()
                .collect();
            for t in tables {
                let mut st = c.prepare(&format!("SELECT * FROM \"{t}\"")).expect("sel");
                let n = st.column_count();
                let mut rows = st.query([]).expect("rows");
                while let Some(r) = rows.next().expect("next") {
                    for i in 0..n {
                        match r.get_ref(i).expect("ref") {
                            rusqlite::types::ValueRef::Text(s) if s.len() >= 5 => {
                                out.push(s.to_vec())
                            }
                            rusqlite::types::ValueRef::Blob(b) if b.len() >= 8 => {
                                out.push(b.to_vec())
                            }
                            _ => {}
                        }
                    }
                }
            }
        } else if p.extension().is_some_and(|e| e == "json") {
            fn strings(v: &serde_json::Value, out: &mut Vec<Vec<u8>>) {
                match v {
                    serde_json::Value::String(s) if s.len() >= 5 => out.push(s.as_bytes().to_vec()),
                    serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
                    serde_json::Value::Object(o) => o.values().for_each(|x| strings(x, out)),
                    _ => {}
                }
            }
            if let Ok(v) = serde_json::from_slice(&data) {
                strings(&v, &mut out);
            }
        } else if p.extension().is_some_and(|e| e == "xml") {
            // Text nodes between > and <.
            let text = String::from_utf8_lossy(&data).to_string();
            for seg in text.split('>').filter_map(|x| x.split('<').next()) {
                if seg.trim().len() >= 5 {
                    out.push(seg.trim().as_bytes().to_vec());
                }
            }
        }
    }
    out
}

pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            v.extend(walk(&p));
        } else {
            v.push(p);
        }
    }
    v
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}
