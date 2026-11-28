//! Temp-space budget (ADR 0065 addendum): evidence that needs more temp space than allowed ends
//! with an error instead of filling the temp disk. Own test binary: the budget is read from the
//! environment once per process.

#![allow(clippy::unwrap_used)]

use flown6_image::open_image;
use std::io::{Read, Write};

fn setup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: set once before any thread of this test binary reads the environment.
        unsafe {
            std::env::set_var(flown6_guard::temp::ENV_LIMIT, "1M");
            std::env::set_var(flown6_guard::temp::ENV_RESERVE, "1000000T");
        }
    });
}

/// A zip entry larger than the in-memory limit is spooled to a temp file: refused by the budget,
/// small entries stay readable.
#[test]
fn large_zip_entry_is_refused_by_the_budget() {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.zip");
    {
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true);
        z.start_file("big.bin", opts).unwrap();
        let block = vec![0u8; 1 << 20];
        for _ in 0..80 {
            z.write_all(&block).unwrap();
        }
        z.start_file("small.txt", opts).unwrap();
        z.write_all(b"hello").unwrap();
        z.finish().unwrap();
    }
    let img = open_image(&path).unwrap();
    let mut s = String::new();
    img.open("small.txt")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "hello");
    let err = match img.open("big.bin") {
        Ok(mut r) => r.read_to_end(&mut Vec::new()).unwrap_err().to_string(),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("temp space budget"), "{err}");
}

/// A top-level `.tar.gz` does not count against the budget, but stops at the free-space reserve.
#[test]
fn tar_gz_stops_at_the_reserve() {
    setup();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.tar.gz");
    {
        let gz = flate2::write::GzEncoder::new(
            std::fs::File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut t = tar::Builder::new(gz);
        let data = b"content";
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        t.append_data(&mut h, "a.txt", &data[..]).unwrap();
        t.into_inner().unwrap().finish().unwrap();
    }
    let err = open_image(&path).err().expect("refused").to_string();
    assert!(err.contains("temp space low"), "{err}");
}
