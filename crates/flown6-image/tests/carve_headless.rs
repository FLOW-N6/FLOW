//! Hardening (ADR 0065): PDF and ZIP headers whose end is missing (truncated, overwritten)
//! must not slow down carving of large unallocated areas quadratically – each header used
//! to search up to 1 GiB (PDF) or 4 GiB (ZIP) ahead and re-checked foreign ends with large
//! read windows.

#![allow(clippy::unwrap_used)]

use flown6_image::BlockDevice;
use flown6_image::carve::{CarveOptions, carve};
use flown6_image::fs::FreeSpace;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Pseudo-random data without signatures (no `%`, no `P`).
fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match (x >> 24) as u8 {
                b'%' | b'P' => b'.',
                b => b,
            }
        })
        .collect()
}

/// Storage device that counts the bytes read (measure read amplification instead of time: on
/// compressed containers every byte costs decompression).
struct Counting {
    data: Vec<u8>,
    read: AtomicU64,
}

impl BlockDevice for Counting {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Some(src) = self.data.get(offset as usize..) else {
            return Ok(0);
        };
        let n = src.len().min(buf.len());
        buf[..n].copy_from_slice(&src[..n]);
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn run(img: Vec<u8>, fragments: bool) -> (usize, Duration, u64) {
    let len = img.len() as u64;
    let dev = Counting {
        data: img,
        read: AtomicU64::new(0),
    };
    let free = FreeSpace::new(4096, vec![(0, len)], len);
    let opts = CarveOptions {
        fragments,
        threads: 2,
        min_pixels: None,
    };
    let t0 = Instant::now();
    let found = carve(&dev, &free, &opts, &[], None, &mut |_, _| {});
    (found.len(), t0.elapsed(), dev.read.load(Ordering::Relaxed))
}

#[test]
fn headless_pdf_and_zip_heads_stay_fast() {
    // 192 MiB: every 8 MiB a PDF or ZIP header without an end; in between, every 16 KiB, foreign
    // `%%EOF` (with `startxref`) and EOCD signatures (`PK\x05\x06`) that match no header.
    const MB: usize = 1 << 20;
    let mut img = noise(192 * MB, 7);
    let mut i = 0usize;
    let mut at = 0usize;
    while at + 4096 <= img.len() {
        if at.is_multiple_of(8 * MB) {
            if i.is_multiple_of(2) {
                img[at..at + 9].copy_from_slice(b"%PDF-1.4\n");
                img[at + 9..at + 25].copy_from_slice(b"1 0 obj\n<<>>\nend");
            } else {
                let mut h = b"PK\x03\x04\x14\x00\x00\x00\x08\x00".to_vec();
                h.extend_from_slice(&[0; 16]);
                h.extend_from_slice(&5u16.to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
                h.extend_from_slice(b"a.txt");
                img[at..at + h.len()].copy_from_slice(&h);
            }
            i += 1;
        }
        // Foreign ends in the middle of the block.
        let e = at + 2000;
        img[e..e + 26].copy_from_slice(b"startxref\n4321\n%%EOF\nxxxxx");
        let z = at + 3000;
        img[z..z + 22].copy_from_slice(&{
            let mut e = [0u8; 22];
            e[..4].copy_from_slice(b"PK\x05\x06");
            e[12..16].copy_from_slice(&100u32.to_le_bytes());
            e[16..20].copy_from_slice(&(at as u32 ^ 0x5555).to_le_bytes());
            e
        });
        at += 16 << 10;
    }
    for fragments in [false, true] {
        let (n, t, read) = run(img.clone(), fragments);
        let factor = read as f64 / img.len() as f64;
        eprintln!("fragments={fragments}: {n} finds in {t:?}, {factor:.1}× read");
        assert!(t < Duration::from_secs(20), "too slow: {t:?}");
        // Main scan 1×, search for the PDF end up to the next header 1×, EOCD search 1× per
        // thread, fragment end; previously > 30× (each foreign end loaded a 256 KiB window).
        assert!(factor < 6.0, "read amplification {factor:.1}");
        if !fragments {
            assert_eq!(n, 0);
        }
    }
}
