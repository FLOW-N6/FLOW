//! Deleted files on NTFS (ADR 0028) against `tests/data/fs/ntfs-deleted.img.gz`
//! (`scripts/stage_ntfs_deleted.sh`: mkntfs + ntfs-3g, deleted with `rm` in the mount).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, Entry, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const T: i64 = 1_600_000_000;
const T_BIG: i64 = 1_614_834_366;

fn load() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/ntfs-deleted.img.gz");
    let mut img = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut img)
        .unwrap();
    img
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    probe(Arc::new(MemDevice(img))).unwrap().unwrap()
}

fn read(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

fn find<'a>(fs: &'a dyn FileSystem, path: &str) -> &'a Entry {
    fs.entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"))
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect()
}

fn inner() -> Vec<u8> {
    (0..50_000u32).map(|i| (i * 7) as u8).collect()
}

#[test]
fn deleted_files_from_free_mft_records() {
    let fs = open(load());
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));

    // Allocated files unchanged.
    for (p, c) in [
        ("keep.txt", &b"still here\n"[..]),
        ("gone/stays.txt", b"neighbour\n"),
    ] {
        let e = find(fs.as_ref(), p);
        assert!(e.deleted.is_none());
        assert_eq!(read(fs.as_ref(), p), c);
        assert_eq!(fs.data_offset(p), None);
    }
    let live: Vec<&str> = entries
        .iter()
        .filter(|e| e.deleted.is_none() && !e.path.starts_with('$'))
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(live, ["filler.bin", "gone/stays.txt", "keep.txt"]);

    let deleted: Vec<(&str, u64)> = entries
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| {
            assert_eq!(e.deleted.as_deref(), Some("mft"));
            assert!(e.inode.is_some());
            (e.path.as_str(), e.size)
        })
        .collect();
    // The second `twice.txt` carries its MFT number in the state (`[deleted]/mft#<n>/…`).
    let mut deleted = deleted;
    deleted.sort_by_key(|(p, _)| p.starts_with("[deleted]/mft#"));
    assert_eq!(
        deleted,
        [
            ("[deleted]/mft/cmp/text.txt", 90_000),
            ("[deleted]/mft/gone/big.bin", 300_000),
            ("[deleted]/mft/gone/resident.txt", 20),
            ("[deleted]/mft/gone/resident.txt:note", 24),
            ("[deleted]/mft/over.bin", 0),
            ("[deleted]/mft/trash/note.txt", 26),
            ("[deleted]/mft/trash/sub/inner.bin", 50_000),
            ("[deleted]/mft/twice.txt", 14),
        ]
        .into_iter()
        .chain(
            deleted
                .iter()
                .copied()
                .filter(|(p, _)| p.starts_with("[deleted]/mft#"))
        )
        .collect::<Vec<_>>()
    );

    // Non-resident, clusters free: content and times.
    let p = "[deleted]/mft/gone/big.bin";
    let e = find(fs.as_ref(), p);
    assert_eq!(e.mtime, Some(T_BIG));
    assert!(e.btime.is_some());
    assert_eq!(read(fs.as_ref(), p), big());
    assert_eq!(fs.allocated(p), Some(300_000u64.div_ceil(4096) * 4096));

    // Resident, with an alternate data stream.
    let p = "[deleted]/mft/gone/resident.txt";
    assert_eq!(find(fs.as_ref(), p).mtime, Some(T));
    assert_eq!(read(fs.as_ref(), p), b"small resident file\n");
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/gone/resident.txt:note"),
        b"stream of a deleted file"
    );
    assert_eq!(fs.data_offset(p), None);

    // Deleted directory including subdirectory: path via free directory entries.
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/trash/note.txt"),
        b"note in deleted directory\n"
    );
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/trash/sub/inner.bin"),
        inner()
    );

    // LZNT1-compressed.
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/cmp/text.txt"),
        b"The quick brown fox jumps over the lazy dog.\n".repeat(2000)
    );
    assert_eq!(fs.data_offset("[deleted]/mft/cmp/text.txt"), None);

    // Clusters since taken by filler.bin: only name and times.
    let p = "[deleted]/mft/over.bin";
    assert_eq!(find(fs.as_ref(), p).mtime, Some(T));
    // The size from the MFT record survives as metadata.
    assert_eq!(find(fs.as_ref(), p).recorded_size, Some(200_000));
    assert!(read(fs.as_ref(), p).is_empty());
    assert_eq!(fs.allocated(p), Some(0));
    assert_eq!(fs.data_offset(p), None);

    // Same path deleted twice: the second entry carries the MFT number in its state, the
    // path stays true (ADR 0064 addendum 2026-11-27), so both stack as versions of twice.txt.
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/twice.txt"),
        b"first version\n"
    );
    let second = find_prefix(fs.as_ref(), "[deleted]/mft#");
    assert_eq!(second.size, 15);
    // Recoverable content: no separate recorded size.
    assert_eq!(second.recorded_size, None);
    assert_eq!(
        second.path,
        format!(
            "[deleted]/mft#{}/twice.txt",
            second.inode.as_deref().unwrap()
        )
    );
    assert_eq!(second.deleted.as_deref(), Some("mft"));
    assert_eq!(
        flown6_image::versions::split_state(&second.path).1,
        "twice.txt"
    );
    assert_eq!(read(fs.as_ref(), &second.path), b"second version\n");
}

fn find_prefix<'a>(fs: &'a dyn FileSystem, prefix: &str) -> &'a Entry {
    fs.entries()
        .iter()
        .find(|e| e.path.starts_with(prefix))
        .unwrap_or_else(|| panic!("{prefix}* missing"))
}

#[test]
fn unallocated_and_data_offset() {
    let img = load();
    let fs = open(img.clone());
    let free = fs.unallocated().expect("$Bitmap readable");
    assert_eq!(free.block, 4096);
    assert!(!free.ranges.is_empty());
    let mut end = 0;
    for &(o, l) in &free.ranges {
        assert!(o % 4096 == 0 && l % 4096 == 0 && l > 0);
        assert!(o > end || (o == 0 && end == 0), "sorted, not adjacent");
        end = o + l;
        assert!(end <= img.len() as u64);
        // filler.bin (0xAB) fills the rest of the volume; no free cluster carries its data.
        for c in img[o as usize..end as usize].chunks(4096) {
            assert!(!c.iter().all(|&b| b == 0xAB), "allocated cluster at {o}");
        }
    }
    // The data of the deleted files lies in unallocated space, at the reported offset.
    for (p, content) in [
        ("[deleted]/mft/gone/big.bin", big()),
        ("[deleted]/mft/trash/sub/inner.bin", inner()),
    ] {
        let off = fs.data_offset(p).expect(p);
        assert!(free.contains(off, content.len() as u64));
        assert_eq!(&img[off as usize..off as usize + content.len()], content);
    }
    assert!(free.bytes() >= 350_000);
}

/// If the entry of the deleted directory `trash` no longer exists, its files appear
/// under `[orphan]`; the subdirectory `sub` is kept as a path component.
#[test]
fn unresolvable_parent_becomes_orphan() {
    let mut img = load();
    let name: Vec<u8> = "trash".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mft = u64::from_le_bytes(img[0x30..0x38].try_into().unwrap()) as usize * 4096;
    let hits: Vec<usize> = (mft..img.len() - 1024)
        .step_by(1024)
        .filter(|&r| {
            &img[r..r + 4] == b"FILE"
                && u16::from_le_bytes([img[r + 0x16], img[r + 0x17]]) == 2
                && img[r..r + 1024].windows(name.len()).any(|w| w == name)
        })
        .collect();
    assert_eq!(hits.len(), 1, "free directory entry of trash");
    img[hits[0]..hits[0] + 4].copy_from_slice(b"BAAD");
    let fs = open(img);
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/[orphan]/note.txt"),
        b"note in deleted directory\n"
    );
    assert_eq!(
        read(fs.as_ref(), "[deleted]/mft/[orphan]/sub/inner.bin"),
        inner()
    );
    assert!(
        !fs.entries()
            .iter()
            .any(|e| e.path.starts_with("[deleted]/mft/trash/"))
    );
}

/// A reused parent reference (sequence number does not match) also leads to `[orphan]`.
#[test]
fn stale_parent_sequence_becomes_orphan() {
    let mut img = load();
    let name: Vec<u8> = "gone".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mft = u64::from_le_bytes(img[0x30..0x38].try_into().unwrap()) as usize * 4096;
    let rec = (mft..img.len() - 1024)
        .step_by(1024)
        .find(|&r| {
            &img[r..r + 4] == b"FILE"
                && u16::from_le_bytes([img[r + 0x16], img[r + 0x17]]) == 3
                && img[r..r + 1024].windows(name.len()).any(|w| w == name)
        })
        .expect("allocated directory entry of gone");
    // Increment the sequence number of the allocated directory: all references to it are stale.
    let seq = u16::from_le_bytes([img[rec + 0x10], img[rec + 0x11]]) + 5;
    img[rec + 0x10..rec + 0x12].copy_from_slice(&seq.to_le_bytes());
    let fs = open(img);
    assert_eq!(read(fs.as_ref(), "[deleted]/mft/[orphan]/big.bin"), big());
    assert!(fs.entries().iter().all(|e| e.path != "gone/stays.txt"));
}

struct Cut(Vec<u8>, usize);
impl BlockDevice for Cut {
    fn size(&self) -> u64 {
        self.1 as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let off = off as usize;
        if off >= self.1 {
            return Ok(0);
        }
        let n = buf.len().min(self.1 - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
}

fn exercise(dev: Arc<dyn BlockDevice>) {
    let Ok(Some(fs)) = probe(dev) else { return };
    let _ = fs.unallocated();
    let mut buf = vec![0u8; 65536];
    for e in fs.entries().iter().take(2000) {
        let _ = fs.data_offset(&e.path);
        let _ = fs.allocated(&e.path);
        let Ok(mut r) = fs.open(&e.path) else {
            continue;
        };
        let mut budget = 1usize << 20;
        while budget > 0 {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => budget = budget.saturating_sub(n),
            }
        }
    }
}

/// Truncated and bit-flipped images: no panic, no endless loop.
#[test]
fn robust_against_damage() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = load();
        for frac in [0usize, 1, 3, 8, 21, 34, 55, 89] {
            exercise(Arc::new(Cut(base.clone(), base.len() * frac / 100)));
        }
        // Prefer metadata: MFT entries and the bitmap clusters.
        let targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| {
                let b = &base[s * 512..(s + 1) * 512];
                !b.iter().all(|&x| x == b[0]) && s * 512 < 1_400_000
            })
            .collect();
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..300 {
            let mut img = base.clone();
            for _ in 0..1 + next() % 16 {
                let s = targets[(next() % targets.len() as u64) as usize];
                img[s * 512 + (next() % 512) as usize] ^= 1 << (next() % 8);
            }
            exercise(Arc::new(MemDevice(img)));
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("fuzz run hangs or crashed");
}
