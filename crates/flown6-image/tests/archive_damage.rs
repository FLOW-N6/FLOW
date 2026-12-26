//! Archives that are incomplete, damaged or written with unusual but common variants: nothing
//! may be missing or wrong without a note.

#![allow(clippy::unwrap_used)]

use flown6_image::damage::track;
use flown6_image::{ImageSource, open_image};
use std::io::{Read, Write};
use std::path::PathBuf;

struct Tmp(tempfile::TempDir);

impl Tmp {
    fn new() -> Tmp {
        Tmp(tempfile::tempdir().unwrap())
    }

    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let p = self.0.path().join(name);
        std::fs::write(&p, data).unwrap();
        p
    }
}

fn read(src: &dyn ImageSource, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    src.open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

fn has(src: &dyn ImageSource, text: &str) -> bool {
    src.warnings().iter().any(|w| w.contains(text))
}

/// Header and data of a tar entry, padded.
fn entry(kind: tar::EntryType, name: &str, data: &[u8]) -> Vec<u8> {
    let mut h = tar::Header::new_ustar();
    h.set_path(name).unwrap();
    h.set_size(data.len() as u64);
    h.set_mode(0o644);
    h.set_entry_type(kind);
    h.set_cksum();
    let mut out = h.as_bytes().to_vec();
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(512) * 512, 0);
    out
}

fn pax(records: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (k, v) in records {
        let rest = k.len() + v.len() + 3;
        let mut n = rest + 1;
        while n != rest + n.to_string().len() {
            n = rest + n.to_string().len();
        }
        body.extend(format!("{n} {k}={v}\n").into_bytes());
    }
    entry(tar::EntryType::XHeader, "PaxHeaders/x", &body)
}

/// Sparse files of GNU tar in all three PAX formats get their name, size and holes back.
#[test]
fn pax_sparse_files_are_expanded() {
    let file = tar::EntryType::Regular;
    let mut tar = Vec::new();
    tar.extend(pax(&[
        ("GNU.sparse.major", "1"),
        ("GNU.sparse.minor", "0"),
        ("GNU.sparse.name", "dir/v10.bin"),
        ("GNU.sparse.realsize", "5000"),
    ]));
    let mut data = b"2\n1000\n4\n4996\n4\n".to_vec();
    data.resize(512, 0);
    data.extend_from_slice(b"AAAABBBB");
    tar.extend(entry(file, "dir/GNUSparseFile.0/v10.bin", &data));
    tar.extend(pax(&[
        ("GNU.sparse.size", "5000"),
        ("GNU.sparse.numblocks", "2"),
        ("GNU.sparse.name", "v01.bin"),
        ("GNU.sparse.map", "1000,4,4996,4"),
    ]));
    tar.extend(entry(file, "GNUSparseFile.0/v01.bin", b"AAAABBBB"));
    tar.extend(pax(&[
        ("GNU.sparse.size", "5000"),
        ("GNU.sparse.numblocks", "2"),
        ("GNU.sparse.offset", "1000"),
        ("GNU.sparse.numbytes", "4"),
        ("GNU.sparse.offset", "4996"),
        ("GNU.sparse.numbytes", "4"),
    ]));
    tar.extend(entry(file, "v00.bin", b"AAAABBBB"));
    // Map that does not fit the data: skipped with a note instead of wrong content.
    tar.extend(pax(&[
        ("GNU.sparse.size", "5000"),
        ("GNU.sparse.name", "bad.bin"),
        ("GNU.sparse.map", "1000,4000"),
    ]));
    tar.extend(entry(file, "GNUSparseFile.0/bad.bin", b"AAAABBBB"));
    tar.extend(entry(file, "plain.txt", b"plain"));
    tar.extend([0; 1024]);
    let dir = Tmp::new();
    let src = open_image(&dir.write("x.tar", &tar)).unwrap();
    let got: Vec<(&str, u64)> = src
        .entries()
        .iter()
        .map(|e| (e.path.as_str(), e.size))
        .collect();
    assert_eq!(
        got,
        [
            ("dir/v10.bin", 5000),
            ("plain.txt", 5),
            ("v00.bin", 5000),
            ("v01.bin", 5000)
        ]
    );
    let mut want = vec![0u8; 5000];
    want[1000..1004].fill(b'A');
    want[4996..].fill(b'B');
    for p in ["dir/v10.bin", "v00.bin", "v01.bin"] {
        assert!(read(&*src, p) == want, "{p}");
    }
    assert_eq!(read(&*src, "plain.txt"), b"plain");
    assert!(has(&*src, "sparse") && has(&*src, "bad.bin"));
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn noise(n: usize) -> Vec<u8> {
    let mut x = 1u32;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// An interrupted copy of a `.tar.gz` or `.ab` keeps the files up to the damage.
#[test]
fn truncated_compressed_archives_keep_the_start() {
    let file = tar::EntryType::Regular;
    let mut tar = entry(file, "apps/a.b/f/one.txt", b"one");
    tar.extend(entry(file, "apps/a.b/f/big.bin", &noise(200_000)));
    tar.extend(entry(file, "apps/a.b/f/two.txt", b"two"));
    tar.extend([0; 1024]);
    let dir = Tmp::new();
    let gz = gzip(&tar);
    let whole = open_image(&dir.write("whole.tar.gz", &gz)).unwrap();
    assert_eq!(whole.entries().len(), 3);
    assert!(!has(&*whole, "truncated"));

    let cut = open_image(&dir.write("cut.tar.gz", &gz[..gz.len() / 2])).unwrap();
    let one = "data/data/a.b/files/one.txt";
    assert_eq!(read(&*cut, one), b"one");
    assert!(has(&*cut, "compressed data truncated or damaged"));

    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&tar).unwrap();
    let z = z.finish().unwrap();
    let mut ab = b"ANDROID BACKUP\n5\n1\nnone\n".to_vec();
    ab.extend(&z[..z.len() / 2]);
    let ab = open_image(&dir.write("cut.ab", &ab)).unwrap();
    assert_eq!(read(&*ab, one), b"one");
    assert!(has(&*ab, "compressed data truncated or damaged"));

    // Nothing usable at all stays an error.
    assert!(open_image(&dir.write("empty.tar.gz", &gz[..12])).is_err());
}

/// An iTunes backup in a `.tar.gz` is recognised like one in a `.tar` or `.zip`.
#[test]
fn itunes_backup_in_tar_gz() {
    let dir = Tmp::new();
    let db = dir.0.path().join("Manifest.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE Files (fileID TEXT, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);
         INSERT INTO Files VALUES ('aa11', 'HomeDomain', 'Library/a.db', 1, NULL);",
    )
    .unwrap();
    drop(conn);
    let plist = br#"<?xml version="1.0"?><plist version="1.0"><dict><key>IsEncrypted</key><false/></dict></plist>"#;
    let file = tar::EntryType::Regular;
    let mut tar = entry(file, "b/Manifest.plist", plist);
    tar.extend(entry(file, "b/Manifest.db", &std::fs::read(&db).unwrap()));
    tar.extend(entry(file, "b/aa/aa11", b"content"));
    tar.extend([0; 1024]);
    let src = open_image(&dir.write("b.tar.gz", &gzip(&tar))).unwrap();
    assert_eq!(src.kind(), "itunes-backup");
    assert_eq!(read(&*src, "private/var/mobile/Library/a.db"), b"content");
}

/// Stored entries `(name, data, checksum)` with central directory; the 16-bit count wraps.
fn zip(entries: impl Iterator<Item = (String, Vec<u8>, u32)>) -> Vec<u8> {
    let (mut out, mut central, mut n) = (Vec::new(), Vec::new(), 0usize);
    for (name, data, crc) in entries {
        let at = out.len() as u32;
        let mut fixed = Vec::new();
        for v in [20u16, 0, 0, 0, 0x5b21] {
            fixed.extend(v.to_le_bytes());
        }
        for v in [crc, data.len() as u32, data.len() as u32] {
            fixed.extend(v.to_le_bytes());
        }
        fixed.extend((name.len() as u16).to_le_bytes());
        fixed.extend([0; 2]);
        out.extend(b"PK\x03\x04");
        out.extend(&fixed);
        out.extend(name.as_bytes());
        out.extend(&data);
        central.extend(b"PK\x01\x02\x14\0");
        central.extend(&fixed);
        central.extend([0; 10]);
        central.extend(at.to_le_bytes());
        central.extend(name.as_bytes());
        n += 1;
    }
    let cd = out.len() as u32;
    out.extend(&central);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend((n as u16).to_le_bytes());
    out.extend((n as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd.to_le_bytes());
    out.extend([0; 2]);
    out
}

/// More than 65,535 entries without Zip64: the count in the end record wraps, all entries count.
#[test]
fn zip_with_wrapped_entry_count_is_complete() {
    let dir = Tmp::new();
    let n = 65_536 + 100;
    let img = zip((0..n).map(|i| (format!("f{i}"), vec![b'x'], 0x8CDC_1683)));
    let src = open_image(&dir.write("big.zip", &img)).unwrap();
    assert_eq!(src.entries().len(), n);
    assert_eq!(read(&*src, "f65635"), b"x");
    assert!(has(&*src, "without Zip64"), "{:?}", src.warnings());
}

/// Stored entries have no compression that would notice a flipped bit: the CRC-32 is compared
/// when the entry is read completely, a mismatch marks the file as damaged.
#[test]
fn stored_zip_entry_checksum_is_checked() {
    let dir = Tmp::new();
    let good = b"good data".to_vec();
    let crc = crc32fast::hash(&good);
    let img = zip([
        ("good".to_string(), good.clone(), crc),
        ("bad".to_string(), b"bad! data".to_vec(), crc),
        ("none".to_string(), good, 0),
    ]
    .into_iter());
    let src = open_image(&dir.write("x.zip", &img)).unwrap();
    for (p, bytes) in [("good", 0), ("bad", 9), ("none", 0)] {
        let (data, damage) = track(|| read(&*src, p));
        assert_eq!(data.len(), 9);
        assert_eq!(damage.checksum_bytes, bytes, "{p}");
    }
}
