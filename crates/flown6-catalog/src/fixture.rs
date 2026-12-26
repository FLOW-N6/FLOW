//! Encoded fixtures (ADR 0055, addendum 2026-12-26): a few synthetic test files, such as the web
//! shell samples, are removed by virus scanners as soon as they lie on a disk in plain text. They
//! are stored as `<device path>.flown6-fixture.json`, comparable to a malware sample in a
//! password-protected ZIP: the file says openly what it is and carries its key. This hides nothing
//! from a reader; `tools/encode_fixture.py --show` prints the content.
//!
//! The content is decoded **in memory only**, and only where a catalog fixture is read (`flowN6
//! validate`, `flowN6 sample` on a fixture folder, tests). A run over evidence never decodes such
//! a file: there it is a file like any other.
//!
//! Format: `data` (hex) is the content XOR the key stream `SHA-256(key || n)` for the blocks
//! n = 0, 1, … (`n` as 8 bytes, little endian); `sha256` and `size` belong to the content.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Appended to the device path of an encoded fixture.
pub const ENCODED_SUFFIX: &str = ".flown6-fixture.json";
/// Value of `format`.
pub const ENCODED_FORMAT: &str = "flown6-encoded-fixture-1";
/// An encoded fixture is a small sample.
const MAX_ENCODED: u64 = 16 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Encoded {
    format: String,
    /// What the file is and why it is encoded; mandatory, for human readers.
    note: String,
    key: String,
    sha256: String,
    size: u64,
    data: String,
}

fn invalid(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = s
        .chars()
        .map(|c| c.to_digit(16).and_then(|d| u8::try_from(d).ok()))
        .collect();
    let (pairs, rest) = digits.as_ref()?.as_chunks::<2>();
    rest.is_empty()
        .then(|| pairs.iter().map(|[a, b]| a << 4 | b).collect())
}

/// Content of an encoded fixture from the bytes of its file.
pub fn decode(file: &[u8]) -> io::Result<Vec<u8>> {
    let e: Encoded =
        serde_json::from_slice(file).map_err(|e| invalid(format!("encoded fixture: {e}")))?;
    if e.format != ENCODED_FORMAT {
        return Err(invalid("encoded fixture: unknown `format`"));
    }
    if e.note.trim().is_empty() {
        return Err(invalid("encoded fixture: `note` must say what the file is"));
    }
    let key = unhex(&e.key)
        .filter(|k| k.len() == 32)
        .ok_or_else(|| invalid("encoded fixture: `key` is not 32 bytes in hex"))?;
    let mut data =
        unhex(&e.data).ok_or_else(|| invalid("encoded fixture: `data` is not valid hex"))?;
    for (n, block) in (0u64..).zip(data.chunks_mut(32)) {
        let stream = Sha256::new()
            .chain_update(&key)
            .chain_update(n.to_le_bytes())
            .finalize();
        for (b, s) in block.iter_mut().zip(stream) {
            *b ^= s;
        }
    }
    if data.len() as u64 != e.size || crate::sha256_hex(&data) != e.sha256.to_ascii_lowercase() {
        return Err(invalid(
            "encoded fixture: content does not match `size` and `sha256`",
        ));
    }
    // SQLite can only open a file on disk: such a fixture would be written out in plain text.
    if data.starts_with(b"SQLite format 3\0") {
        return Err(invalid(
            "encoded fixture: databases need a file on disk and cannot be stored encoded",
        ));
    }
    Ok(data)
}

/// Where the encoded form of the fixture `path` lies.
pub fn encoded_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(ENCODED_SUFFIX);
    PathBuf::from(p)
}

/// Reads and decodes the file of an encoded fixture (its own path, with [`ENCODED_SUFFIX`]).
pub fn read_encoded(file: &Path) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    std::fs::File::open(file)?
        .take(MAX_ENCODED + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_ENCODED {
        return Err(invalid("encoded fixture: too large"));
    }
    decode(&raw)
}

/// Is `path` a fixture folder of a catalog (`<catalog>/fixtures/…`)? Only there is the encoded
/// form decoded; evidence is never touched.
pub fn in_catalog_fixtures(path: &Path) -> bool {
    let Ok(p) = std::fs::canonicalize(path) else {
        return false;
    };
    p.ancestors().skip(1).any(|a| {
        a.file_name().is_some_and(|n| n == "fixtures")
            && a.parent()
                .is_some_and(|c| c.join("descriptions").is_dir() && c.join("schema").is_dir())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An encoded fixture with the content `kite\n`.
    fn sample() -> serde_json::Value {
        let key = [7u8; 32];
        let stream = Sha256::new()
            .chain_update(key)
            .chain_update(0u64.to_le_bytes())
            .finalize();
        let data: Vec<u8> = b"kite\n".iter().zip(stream).map(|(a, b)| a ^ b).collect();
        serde_json::json!({
            "format": ENCODED_FORMAT, "note": "test", "key": crate::hex(&key),
            "sha256": crate::sha256_hex(b"kite\n"), "size": 5, "data": crate::hex(&data),
        })
    }

    #[test]
    fn decodes_and_checks_the_content() {
        let v = sample();
        assert_eq!(decode(v.to_string().as_bytes()).expect("ok"), b"kite\n");
        for (field, bad) in [
            ("format", serde_json::json!("other")),
            ("note", serde_json::json!(" ")),
            ("key", serde_json::json!("00")),
            ("sha256", serde_json::json!("00")),
            ("size", serde_json::json!(4)),
            ("data", serde_json::json!("0")),
            ("data", serde_json::json!("äö")),
        ] {
            let mut b = v.clone();
            b[field] = bad;
            assert!(decode(b.to_string().as_bytes()).is_err(), "{field}");
        }
        assert!(decode(b"").is_err());
    }

    /// Several blocks of the key stream: the file written by the Python tool in the catalog.
    #[test]
    fn decodes_the_files_of_the_official_catalog() {
        let seed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog/fixtures/WebServer/seed");
        for rel in [
            "var/www/html/kites/up.php",
            "xampp/htdocs/kites/uploads/shell.php",
        ] {
            let p = seed.join(rel);
            let data = read_encoded(&encoded_path(&p)).expect("decode");
            assert_eq!(data.len(), 170);
        }
    }

    #[test]
    fn only_fixture_folders_of_a_catalog_count() {
        let d = tempfile::tempdir().expect("tmp");
        let seed = d.path().join("c/fixtures/x/seed");
        std::fs::create_dir_all(&seed).expect("dir");
        assert!(!in_catalog_fixtures(&seed), "no catalog around it");
        std::fs::create_dir_all(d.path().join("c/descriptions")).expect("dir");
        std::fs::create_dir_all(d.path().join("c/schema")).expect("dir");
        assert!(in_catalog_fixtures(&seed));
        assert!(!in_catalog_fixtures(&d.path().join("c/descriptions")));
    }
}
