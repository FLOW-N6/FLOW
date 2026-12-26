//! Deleted files and unallocated space on HFS+ (ADR 0028) against
//! `tests/data/fs/hfsplus-del.img.gz` (real kernel driver, see
//! `tests/data/fs/scripts/stage_hfsplus_del.sh`). The driver leaves complete
//! file records in the slack of the leaves and thread records; "blocks reallocated" and the
//! journal (Linux writes none) are reproduced in the test on the image. Plus
//! `unallocated()` of the standard images for HFS+, HFSX and HFS.
//!
//! Second part against `hfsplus-del2.img.gz` (`stage_hfsplus_del2.sh`): the kernel driver
//! really leaves the file with 30 fragments (catalog record and overflow records in the slack)
//! and the remnants of the decmpfs attributes. Reproduced are: the journal (built from the
//! saved intermediate states, `hfsplus_journal.py`), the UF_COMPRESSED flag and
//! all resource forks (Linux cannot write either).

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, FreeSpace, probe};
use flown6_image::{BlockDevice, MemDevice};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

const T: i64 = 1_600_000_000;
const BS: usize = 4096;
const GONE: &str = "[deleted]/catalog/zz_gone";

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    probe(dev).unwrap().expect("file system recognised")
}

fn read_all(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    fs.open(path)
        .unwrap_or_else(|e| panic!("open {path}: {e}"))
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// Pattern from `stage_hfsplus_del.sh`.
fn pat(n: usize, seed: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * seed) + (i >> 8)) as u8).collect()
}

fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes(b[off..off + 4].try_into().unwrap())
}

fn entry<'a>(fs: &'a dyn FileSystem, path: &str) -> &'a flown6_image::Entry {
    fs.entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"))
}

#[test]
fn live_entries_are_unchanged() {
    let fs = open(load("hfsplus-del"));
    let live: Vec<(&str, u64)> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| (e.path.as_str(), e.size))
        .collect();
    assert_eq!(
        live,
        [
            ("filler.bin", 40000),
            ("hello.txt", 16),
            ("keep/big.bin", 100_000),
            ("keep/keep.txt", 8)
        ]
    );
    assert_eq!(read_all(fs.as_ref(), "hello.txt"), b"Hello, Wombyte!\n");
    assert_eq!(read_all(fs.as_ref(), "keep/big.bin"), pat(100_000, 31));
    assert_eq!(read_all(fs.as_ref(), "filler.bin"), vec![0xEE; 40000]);
    // No duplicate paths.
    let mut paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    let n = paths.len();
    paths.dedup();
    assert_eq!(paths.len(), n);
}

#[test]
fn deleted_file_records_are_recovered() {
    let fs = open(load("hfsplus-del"));
    let big = entry(fs.as_ref(), &format!("{GONE}/deleted_big.bin"));
    assert_eq!(big.deleted.as_deref(), Some("catalog"));
    assert_eq!((big.size, big.mtime), (200_000, Some(T)));
    assert!(big.btime.is_some() && big.inode.is_some());
    assert_eq!(read_all(fs.as_ref(), &big.path), pat(200_000, 13));

    let one = entry(fs.as_ref(), &format!("{GONE}/deleted_one.txt"));
    assert_eq!((one.size, one.mtime), (850, Some(T)));
    assert_eq!(
        read_all(fs.as_ref(), &one.path),
        b"deleted file one\n".repeat(50)
    );

    for i in 1..=3 {
        let p = format!("{GONE}/many_with_a_fairly_long_file_name_00{i}.txt");
        assert_eq!(read_all(fs.as_ref(), &p), format!("gone {i}\n").as_bytes());
    }
}

/// Only the thread record is left: name and catalog ID, without times and content. The
/// folder `zz_gone/sub` is gone without a trace, its file ends up under `[orphan]`.
#[test]
fn thread_records_give_names_only() {
    let fs = open(load("hfsplus-del"));
    for p in [
        format!("{GONE}/many_with_a_fairly_long_file_name_000.txt"),
        "[deleted]/catalog/[orphan]/inner.txt".to_string(),
    ] {
        let e = entry(fs.as_ref(), &p);
        assert_eq!((e.size, e.mtime, e.btime), (0, None, None), "{p}");
        assert!(e.inode.is_some());
        assert!(read_all(fs.as_ref(), &p).is_empty());
        assert_eq!(fs.data_offset(&p), None);
    }
    assert_eq!(
        fs.entries().iter().filter(|e| e.deleted.is_some()).count(),
        7
    );
}

fn in_free(free: &FreeSpace, off: u64, len: u64) -> bool {
    free.contains(off, len)
}

#[test]
fn unallocated_matches_the_allocation_file() {
    let img = load("hfsplus-del");
    let free_blocks = be32(&img, 1024 + 48) as u64;
    let fs = open(img);
    let free = fs.unallocated().expect("allocation information");
    assert_eq!(free.block as usize, BS);
    assert_eq!(free.bytes(), free_blocks * BS as u64);
    assert!(
        free.ranges
            .iter()
            .all(|r| r.0 % BS as u64 == 0 && r.1 % BS as u64 == 0)
    );
    assert!(free.ranges.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0));
    for e in fs.entries() {
        let Some(off) = fs.data_offset(&e.path) else {
            assert_eq!(e.size, 0, "{}", e.path);
            continue;
        };
        let len = e.size.div_ceil(BS as u64) * BS as u64;
        // Data of deleted files lies in unallocated space, that of allocated files does not.
        assert_eq!(in_free(&free, off, len), e.deleted.is_some(), "{}", e.path);
        if e.deleted.is_none() {
            assert!(!in_free(&free, off, 1), "{}", e.path);
        }
    }
    let p = format!("{GONE}/deleted_big.bin");
    let off = fs.data_offset(&p).unwrap();
    assert_eq!(off % BS as u64, 0);
}

/// Location (byte offset) of the allocation file from the volume header.
fn bitmap_offset(img: &[u8]) -> usize {
    be32(img, 1024 + 112 + 16) as usize * BS
}

/// If the blocks of a deleted file are reallocated, only name and time remain.
#[test]
fn reallocated_blocks_give_size_zero() {
    let mut img = load("hfsplus-del");
    let p = format!("{GONE}/deleted_one.txt");
    let block = (open(img.clone()).data_offset(&p).unwrap() / BS as u64) as usize;
    let bm = bitmap_offset(&img);
    img[bm + block / 8] |= 0x80 >> (block % 8);
    let fs = open(img);
    let e = entry(fs.as_ref(), &p);
    assert_eq!((e.size, e.mtime), (0, Some(T)));
    assert!(read_all(fs.as_ref(), &p).is_empty());
    assert_eq!(fs.data_offset(&p), None);
    // The neighbours are not affected.
    let big = format!("{GONE}/deleted_big.bin");
    assert_eq!(read_all(fs.as_ref(), &big), pat(200_000, 13));
}

/// Catalog record (key + file) as in TN1150.
fn file_record(parent: u32, name: &str, id: u32, size: u64, block: u32) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut r = Vec::new();
    r.extend_from_slice(&(6 + 2 * units.len() as u16).to_be_bytes());
    r.extend_from_slice(&parent.to_be_bytes());
    r.extend_from_slice(&(units.len() as u16).to_be_bytes());
    for u in units {
        r.extend_from_slice(&u.to_be_bytes());
    }
    let mut d = vec![0u8; 248];
    d[1] = 2; // kHFSPlusFileRecord
    d[8..12].copy_from_slice(&id.to_be_bytes());
    let hfs_time = (T + 2_082_844_800) as u32;
    for off in [12, 16, 20, 24] {
        d[off..off + 4].copy_from_slice(&hfs_time.to_be_bytes());
    }
    d[42..44].copy_from_slice(&0o100644u16.to_be_bytes());
    d[88..96].copy_from_slice(&size.to_be_bytes());
    d[100..104].copy_from_slice(&1u32.to_be_bytes()); // totalBlocks
    d[104..108].copy_from_slice(&block.to_be_bytes());
    d[108..112].copy_from_slice(&1u32.to_be_bytes());
    r.extend_from_slice(&d);
    r
}

/// Journal reproduced: journal info block and 2 MiB journal buffer in free space, containing a
/// file record across the 1 MiB section boundary of the search and one at the start.
#[test]
fn journal_records_are_recovered() {
    let mut img = load("hfsplus-del");
    let free = open(img.clone()).unallocated().unwrap();
    let &(start, len) = free.ranges.iter().max_by_key(|r| r.1).unwrap();
    const JSIZE: usize = 2 << 20;
    assert!(len as usize >= JSIZE + 4 * BS);
    let jib = start as usize;
    let journal = jib + BS;
    let data = journal + JSIZE;
    // Journal info block: flags (in the file system), offset, size
    img[jib..jib + 4].copy_from_slice(&1u32.to_be_bytes());
    img[jib + 36..jib + 44].copy_from_slice(&(journal as u64).to_be_bytes());
    img[jib + 44..jib + 52].copy_from_slice(&(JSIZE as u64).to_be_bytes());
    // Volume header: journal bit and journalInfoBlock
    let attrs = be32(&img, 1024 + 4) | 1 << 13;
    img[1028..1032].copy_from_slice(&attrs.to_be_bytes());
    img[1036..1040].copy_from_slice(&((jib / BS) as u32).to_be_bytes());
    img[data..data + 17].copy_from_slice(b"from the journal\n");
    img[data + BS..data + BS + 6].copy_from_slice(b"second");
    let a = file_record(2, "journal_only.txt", 9001, 17, (data / BS) as u32);
    let b = file_record(424_242, "no_parent.txt", 9002, 6, (data / BS) as u32 + 1);
    // A file whose catalog ID is still alive is not deleted.
    let live_id: u32 = entry(open(img.clone()).as_ref(), "hello.txt")
        .inode
        .as_deref()
        .unwrap()
        .parse()
        .unwrap();
    let c = file_record(
        2,
        "old_name_of_hello.txt",
        live_id,
        6,
        (data / BS) as u32 + 1,
    );
    let at = journal + (1 << 20) - 100;
    img[at..at + a.len()].copy_from_slice(&a);
    img[journal + 512..journal + 512 + b.len()].copy_from_slice(&b);
    img[journal + 8192..journal + 8192 + c.len()].copy_from_slice(&c);

    let fs = open(img);
    let e = entry(fs.as_ref(), "[deleted]/journal/journal_only.txt");
    assert_eq!(e.deleted.as_deref(), Some("journal"));
    assert_eq!(
        (e.size, e.mtime, e.inode.as_deref()),
        (17, Some(T), Some("9001"))
    );
    assert_eq!(read_all(fs.as_ref(), &e.path), b"from the journal\n");
    assert_eq!(fs.data_offset(&e.path), Some(data as u64));
    let o = "[deleted]/journal/[orphan]/no_parent.txt";
    assert_eq!(read_all(fs.as_ref(), o), b"second");
    assert!(
        !fs.entries()
            .iter()
            .any(|e| e.path.contains("old_name_of_hello"))
    );
    // The finds from the catalog remain.
    assert_eq!(
        read_all(fs.as_ref(), &format!("{GONE}/deleted_one.txt")).len(),
        850
    );
}

/// The standard images: ranges reported as free match the counter in the volume header or MDB
/// and contain no data of allocated files.
#[test]
fn unallocated_on_standard_images() {
    for name in ["hfsplus", "hfsx", "hfs"] {
        let img = load(name);
        let expect = if name == "hfs" {
            // drFreeBks × drAlBlkSiz
            u16::from_be_bytes([img[1024 + 0x22], img[1024 + 0x23]]) as u64
                * be32(&img, 1024 + 0x14) as u64
        } else {
            be32(&img, 1024 + 48) as u64 * be32(&img, 1024 + 40) as u64
        };
        let fs = open(img);
        let free = fs
            .unallocated()
            .unwrap_or_else(|| panic!("{name}: no information"));
        assert_eq!(free.bytes(), expect, "{name}");
        let mut checked = 0;
        for e in fs.entries().iter().filter(|e| e.deleted.is_none()) {
            if let Some(off) = fs.data_offset(&e.path) {
                assert!(!free.contains(off, 1), "{name}: {}", e.path);
                checked += 1;
            }
        }
        assert!(checked > 100, "{name}: {checked}");
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn exercise(img: Vec<u8>) {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    let Ok(Some(fs)) = probe(dev) else { return };
    let _ = fs.unallocated();
    for e in fs.entries().iter().filter(|e| e.deleted.is_some()) {
        let _ = fs.data_offset(&e.path);
        if let Ok(mut r) = fs.open(&e.path) {
            let mut buf = vec![0u8; 8192];
            let _ = r.read(&mut buf);
        }
    }
}

/// Truncated and bit-flipped images (catalog, allocation file, volume header): no panic,
/// no endless loop.
#[test]
fn fuzz_deleted() {
    let n = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = load("hfsplus-del");
        for cut in [
            0,
            1024,
            1536,
            4096,
            100_000,
            0xbe000,
            0xbf000,
            0xc0000,
            base.len() - 1,
        ] {
            exercise(base[..cut].to_vec());
        }
        let cat = be32(&base, 1024 + 272 + 16) as usize * BS;
        let cat_len = be32(&base, 1024 + 272 + 20) as usize * BS;
        let bm = bitmap_offset(&base);
        let mut rng = Rng(0x48F5_2B00_1234_5678);
        for i in 0..n {
            let mut img = base.clone();
            for _ in 0..1 + rng.next() % 6 {
                let off = match i % 4 {
                    0 => 1024 + (rng.next() % 512) as usize,
                    1 => bm + (rng.next() % 256) as usize,
                    _ => cat + (rng.next() % cat_len as u64) as usize,
                };
                img[off] ^= 1 << (rng.next() % 8);
            }
            exercise(img);
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("hfsplus-del: fuzz run hangs or crashed"));
}

// --- hfsplus-del2: overflow extents, decmpfs, resource forks, journal transactions ----------

const GONE2: &str = "[deleted]/catalog/zz_gone";
const JGONE2: &str = "[deleted]/journal/zz_gone";
const UF_COMPRESSED: u8 = 0x20;

fn be16(b: &[u8], off: usize) -> usize {
    u16::from_be_bytes([b[off], b[off + 1]]) as usize
}

fn be64(b: &[u8], off: usize) -> u64 {
    u64::from_be_bytes(b[off..off + 8].try_into().unwrap())
}

fn le16(b: &[u8], off: usize) -> usize {
    u16::from_le_bytes([b[off], b[off + 1]]) as usize
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn le64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

/// `zz_gone/a_frag.bin` (start value 101) or `keep/frag_keep.bin` (3): 30 pieces of 4 KiB,
/// written alternately.
fn frag(seed: usize) -> Vec<u8> {
    (0..30).flat_map(|i| pat(4096, seed + i)).collect()
}

fn fill_name(i: usize) -> String {
    format!("fill_with_a_fairly_long_file_name_{i:03}.txt")
}

fn deleted(fs: &dyn FileSystem) -> Vec<(&str, u64)> {
    fs.entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .map(|e| (e.path.as_str(), e.size))
        .collect()
}

/// Location (byte offset, size) of the journal buffer from the journal info block.
fn journal(img: &[u8]) -> (usize, usize) {
    let jib = be32(img, 1024 + 12) as usize * BS;
    (be64(img, jib + 36) as usize, be64(img, jib + 44) as usize)
}

fn in_journal(img: &[u8], pos: usize) -> bool {
    let (start, size) = journal(img);
    (start..start + size).contains(&pos)
}

/// Offsets of the data of all catalog file records with this name (allocated, remnants in the slack,
/// copies in the journal).
fn file_records(img: &[u8], name: &str) -> Vec<usize> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut key = (units.len() as u16).to_be_bytes().to_vec();
    key.extend(units.iter().flat_map(|u| u.to_be_bytes()));
    (0..img.len() - key.len() - 248)
        .step_by(2)
        .filter(|&p| {
            img[p..p + key.len()] == key[..] && img[p + key.len()..p + key.len() + 2] == [0, 2]
        })
        .map(|p| p + key.len())
        .collect()
}

/// Sets UF_COMPRESSED in the records of the file (Linux cannot set the flag).
fn set_compressed(img: &mut [u8], name: &str) {
    let recs = file_records(img, name);
    assert!(!recs.is_empty(), "{name}");
    for d in recs {
        img[d + 41] |= UF_COMPRESSED;
    }
}

/// Enters a resource fork into the records of the file outside the journal.
fn set_rsrc_fork(img: &mut [u8], name: &str, size: u64, block: u32, count: u32) {
    let recs: Vec<usize> = file_records(img, name)
        .into_iter()
        .filter(|&d| !in_journal(img, d))
        .collect();
    assert!(!recs.is_empty(), "{name}");
    for d in recs {
        img[d + 168..d + 176].copy_from_slice(&size.to_be_bytes());
        img[d + 180..d + 184].copy_from_slice(&count.to_be_bytes());
        img[d + 184..d + 188].copy_from_slice(&block.to_be_bytes());
        img[d + 188..d + 192].copy_from_slice(&count.to_be_bytes());
    }
}

/// First block of a free range of `blocks` blocks at the end of the largest free
/// range (no data of deleted files lies there); `skip` blocks before it stay free.
fn free_tail(img: &[u8], blocks: usize, skip: usize) -> usize {
    let free = open(img.to_vec()).unallocated().unwrap();
    let &(start, len) = free.ranges.iter().max_by_key(|r| r.1).unwrap();
    assert!(len as usize >= (blocks + skip + 64) * BS);
    (start + len) as usize / BS - blocks - skip
}

/// Clears the slack of all leaf nodes of the three B-trees: as if the driver had left
/// nothing behind on deletion. What remains is what is in the journal.
fn wipe_slack(img: &mut [u8]) {
    for fork in [192, 272, 352] {
        let start = be32(img, 1024 + fork + 16) as usize * BS;
        let len = be32(img, 1024 + fork + 20) as usize * BS;
        let ns = be16(img, start + 32);
        for n in (start..start + len).step_by(ns) {
            if img[n + 8] != 0xFF {
                continue;
            }
            let table = ns - 2 * (be16(img, n + 10) + 1);
            let free = be16(img, n + table);
            img[n + free..n + table].fill(0);
        }
    }
}

/// Checksum of the journal structures (TN1150, `calc_checksum`).
fn jnl_checksum(b: &[u8]) -> u32 {
    let mut c = 0u32;
    for &x in b {
        c = (c << 8) ^ c.wrapping_add(x as u32);
    }
    !c
}

/// Offsets of all valid block lists in the journal buffer.
fn block_lists(img: &[u8]) -> Vec<usize> {
    let (start, size) = journal(img);
    (start + 512..start + size)
        .step_by(512)
        .filter(|&p| {
            let mut h = img[p..p + 32].to_vec();
            h[8..12].fill(0);
            le16(img, p) == 255 && le16(img, p + 2) >= 1 && jnl_checksum(&h) == le32(img, p + 8)
        })
        .collect()
}

/// Turns off the checksums of the block copies (flag in every block list) so that the test
/// can change copies in the journal.
fn drop_copy_checksums(img: &mut [u8]) {
    for p in block_lists(img) {
        let flags = le32(img, p + 12) & !1;
        img[p + 12..p + 16].copy_from_slice(&flags.to_le_bytes());
        img[p + 8..p + 12].fill(0);
        let c = jnl_checksum(&img[p..p + 32]);
        img[p + 8..p + 12].copy_from_slice(&c.to_le_bytes());
    }
}

/// Clears the journal buffer: what remains is what the driver left in the trees.
fn without_journal(mut img: Vec<u8>) -> Vec<u8> {
    let (start, size) = journal(&img);
    img[start..start + size].fill(0);
    img
}

/// Invalidates the journal header: the reader falls back to the raw search.
fn break_journal_header(img: &mut [u8]) {
    let (start, _) = journal(img);
    img[start] ^= 0xFF;
}

/// Resource fork with zlib blocks (decmpfs type 4), last block raw; as in `extras.py`.
fn resource_fork(data: &[u8]) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    let chunks: Vec<&[u8]> = data.chunks(65536).collect();
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        if i + 1 == chunks.len() {
            blocks.push([&[0xFF][..], c].concat());
        } else {
            let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
            e.write_all(c).unwrap();
            blocks.push(e.finish().unwrap());
        }
    }
    let mut body = (blocks.len() as u32).to_le_bytes().to_vec();
    let mut pos = 4 + 8 * blocks.len();
    for b in &blocks {
        body.extend((pos as u32).to_le_bytes());
        body.extend((b.len() as u32).to_le_bytes());
        pos += b.len();
    }
    body.extend(blocks.concat());
    let mut fork = vec![0u8; 256];
    fork[..4].copy_from_slice(&256u32.to_be_bytes());
    fork.extend((body.len() as u32).to_be_bytes());
    fork.extend(body);
    fork.extend([0u8; 50]);
    fork
}

/// Baseline of the image: every deleted file is a valid record in a
/// node copy of the journal; that is its last state (`journal`). Allocated files stay
/// untouched.
#[test]
fn del2_states_and_live_files() {
    let fs = open(load("hfsplus-del2"));
    let live: Vec<(&str, u64)> = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_none())
        .map(|e| (e.path.as_str(), e.size))
        .collect();
    assert_eq!(
        live,
        [
            (".journal", 524_288),
            (".journal_info_block", 4096),
            ("hello.txt", 16),
            ("keep/cmp_keep.txt", 0),
            ("keep/frag_keep.bin", 122_880),
            ("keep/keep.txt", 8),
        ]
    );
    assert_eq!(read_all(fs.as_ref(), "keep/frag_keep.bin"), frag(3));
    let del = deleted(fs.as_ref());
    assert_eq!(del.len(), 46, "{del:#?}");
    assert!(del.iter().all(|(p, _)| p.starts_with(JGONE2)), "{del:#?}");
    for i in 0..40 {
        let p = format!("{JGONE2}/{}", fill_name(i));
        let e = entry(fs.as_ref(), &p);
        assert_eq!(e.mtime, Some(T), "{p}");
        assert_eq!(read_all(fs.as_ref(), &p), format!("fill {i}\n").as_bytes());
    }
    assert_eq!(
        read_all(fs.as_ref(), &format!("{JGONE2}/e_forked.txt")),
        b"data fork of a forked file\n"
    );
    assert_eq!(
        read_all(fs.as_ref(), &format!("{JGONE2}/a_frag.bin")),
        frag(101)
    );
    // The last written version, not the first.
    let v = read_all(fs.as_ref(), &format!("{JGONE2}/f_versions.txt"));
    assert_eq!(v, [&b"version two "[..], &pat(5988, 17)].concat());
    // Without UF_COMPRESSED (Linux does not set it) the decmpfs files are empty files.
    for name in ["b_inline.txt", "c_lzvn.bin", "d_rsrc.bin"] {
        assert_eq!(entry(fs.as_ref(), &format!("{JGONE2}/{name}")).size, 0);
    }
}

/// More than eight fragments, without journal: the chain from the remnant of the catalog record and
/// the remnants of the overflow records (both really left in the slack by the driver) covers
/// the file: 8 extents in the catalog, then records with 8, 8 and 6 extents.
#[test]
fn del2_fragmented_file_through_overflow_remnants() {
    let img = without_journal(load("hfsplus-del2"));
    let want = frag(101);
    let blocks: Vec<usize> = (0..30)
        .map(|i| {
            img.windows(BS)
                .step_by(BS)
                .position(|w| w == &want[i * BS..(i + 1) * BS])
                .unwrap()
        })
        .collect();
    // Every piece lies on its own: 30 extents.
    assert!(blocks.windows(2).all(|w| w[0] + 1 != w[1]), "{blocks:?}");
    let fs = open(img);
    let p = format!("{GONE2}/a_frag.bin");
    let e = entry(fs.as_ref(), &p);
    assert_eq!((e.size, e.mtime), (122_880, Some(T)));
    assert_eq!(read_all(fs.as_ref(), &p), want);
    assert_eq!(fs.data_offset(&p), Some((blocks[0] * BS) as u64));
    let free = fs.unallocated().unwrap();
    for (i, b) in blocks.iter().enumerate() {
        assert!(free.contains((b * BS) as u64, BS as u64), "piece {i}");
    }
    // The other remnants in the catalog: they too with the last state.
    let del = deleted(fs.as_ref());
    assert!(del.iter().all(|(p, _)| p.starts_with(GONE2)), "{del:#?}");
    let v = entry(fs.as_ref(), &format!("{GONE2}/f_versions.txt"));
    assert_eq!((v.size, v.mtime), (6000, Some(T)));
}

/// A block from the continuation (piece 20 is in an overflow record) is
/// reallocated: no content any more, name and times remain.
#[test]
fn del2_fragmented_file_with_reallocated_block() {
    let mut img = load("hfsplus-del2");
    let want = frag(101);
    let block = img
        .windows(BS)
        .step_by(BS)
        .position(|w| w == &want[20 * BS..21 * BS])
        .unwrap();
    let bm = bitmap_offset(&img);
    img[bm + block / 8] |= 0x80 >> (block % 8);
    for img in [img.clone(), without_journal(img)] {
        let fs = open(img);
        let e = fs
            .entries()
            .iter()
            .find(|e| e.path.ends_with("zz_gone/a_frag.bin"))
            .unwrap();
        assert_eq!((e.size, e.mtime), (0, Some(T)));
        assert!(read_all(fs.as_ref(), &e.path).is_empty());
    }
}

/// If the overflow remnants in the tree are missing, the copies of the overflow leaf in the journal suffice.
/// If those are missing too, the chain stays incomplete: better no content than the first eight
/// fragments.
#[test]
fn del2_fragmented_file_without_overflow_records() {
    let mut img = load("hfsplus-del2");
    let ext = be32(&img, 1024 + 192 + 16) as usize * BS;
    let ns = be16(&img, ext + 32);
    // The overflow tree here has a single leaf (node 1) with the records of the allocated
    // file; behind them in the slack those of the deleted one.
    let leaf = ext + ns;
    assert_eq!(img[leaf + 8], 0xFF);
    let table = ns - 2 * (be16(&img, leaf + 10) + 1);
    let free = be16(&img, leaf + table);
    assert!(img[leaf + free..leaf + table].iter().any(|&b| b != 0));
    img[leaf + free..leaf + table].fill(0);
    let fs = open(img.clone());
    let p = format!("{JGONE2}/a_frag.bin");
    assert_eq!(read_all(fs.as_ref(), &p), frag(101));
    let fs = open(without_journal(img));
    let e = entry(fs.as_ref(), &format!("{GONE2}/a_frag.bin"));
    assert_eq!((e.size, e.mtime), (0, Some(T)));
    assert!(read_all(fs.as_ref(), &e.path).is_empty());
    // Files with at most eight extents do not need the remnants.
    let v = read_all(fs.as_ref(), &format!("{GONE2}/f_versions.txt"));
    assert_eq!(v.len(), 6000);
    assert_eq!(read_all(fs.as_ref(), "keep/frag_keep.bin"), frag(3));
}

/// Only the journal: the slack of all trees is empty. All deleted files come from the
/// node copies of the transactions, including the overflow chain; per file the last state counts
/// (`f_versions.txt` has 12 bytes in the first transaction, 6000 in the second).
#[test]
fn del2_journal_transactions_only() {
    let mut img = load("hfsplus-del2");
    wipe_slack(&mut img);
    let fs = open(img);
    let del = deleted(fs.as_ref());
    assert_eq!(del.len(), 46, "{del:#?}");
    assert!(del.iter().all(|(p, _)| p.starts_with(JGONE2)), "{del:#?}");
    assert_eq!(
        read_all(fs.as_ref(), &format!("{JGONE2}/a_frag.bin")),
        frag(101)
    );
    let v = entry(fs.as_ref(), &format!("{JGONE2}/f_versions.txt"));
    assert_eq!((v.size, v.mtime), (6000, Some(T)));
    assert_eq!(
        read_all(fs.as_ref(), &v.path),
        [&b"version two "[..], &pat(5988, 17)].concat()
    );
    for i in 0..40 {
        let p = format!("{JGONE2}/{}", fill_name(i));
        assert_eq!(read_all(fs.as_ref(), &p), format!("fill {i}\n").as_bytes());
    }
}

/// A block copy whose checksum does not match does not count: the record comes from the
/// next older copy of the same node. Without checksums (flag in the block list cleared)
/// the copy counts as it stands – namely the newer of the two (same
/// attributeModDate): the copies are read from new to old.
#[test]
fn del2_journal_copy_with_bad_checksum_is_skipped() {
    let mut img = load("hfsplus-del2");
    // The record is in the copies of its leaf from the first and second transaction.
    let name = "e_forked.txt";
    let mut recs = file_records(&img, name);
    recs.retain(|&d| in_journal(&img, d));
    assert_eq!(recs.len(), 2);
    // The copy with the higher offset belongs to the newer transaction; the first
    // transaction starts shortly before the end of the buffer and wraps around to the front.
    let newest = *recs.iter().max().unwrap();
    img[newest - 1] = b'X'; // last character of the name: e_forked.txX
    let garbled = format!("{JGONE2}/e_forked.txX");
    let good = format!("{JGONE2}/{name}");
    let content = b"data fork of a forked file\n";
    let fs = open(img.clone());
    assert_eq!(read_all(fs.as_ref(), &good), content);
    assert!(!fs.entries().iter().any(|e| e.path == garbled));
    drop_copy_checksums(&mut img);
    let fs = open(img);
    assert_eq!(read_all(fs.as_ref(), &garbled), content);
    assert!(!fs.entries().iter().any(|e| e.path == good));
}

/// Finds only from copies of tree nodes: a catalog record in the journal copy of the
/// allocation block is not a find. The raw search (invalid journal header) would find it.
#[test]
fn del2_journal_copies_outside_the_trees_are_ignored() {
    let mut img = load("hfsplus-del2");
    drop_copy_checksums(&mut img);
    let (jstart, jsize) = journal(&img);
    let alloc_sector = be32(&img, 1024 + 112 + 16) as u64 * (BS as u64 / 512);
    // Copy of the allocation block in a block list whose data does not go beyond the end.
    let mut target = None;
    for p in block_lists(&img) {
        let mut data = p + 4096;
        for i in 1..le16(&img, p + 2) {
            let e = p + 16 + i * 16;
            let len = le32(&img, e + 8) as usize;
            if le64(&img, e) == alloc_sector && data + len <= jstart + jsize {
                target = Some(data);
            }
            data += len;
        }
    }
    let target = target.expect("copy of the allocation block");
    let block = free_tail(&img, 1, 0);
    img[block * BS..block * BS + 5].copy_from_slice(b"stray");
    let r = file_record(2, "not_in_a_tree.txt", 9003, 5, block as u32);
    img[target + 1024..target + 1024 + r.len()].copy_from_slice(&r);
    let fs = open(img.clone());
    assert!(
        !fs.entries()
            .iter()
            .any(|e| e.path.contains("not_in_a_tree"))
    );
    assert_eq!(deleted(fs.as_ref()).len(), 46);
    break_journal_header(&mut img);
    let fs = open(img);
    assert_eq!(
        read_all(fs.as_ref(), "[deleted]/journal/not_in_a_tree.txt"),
        b"stray"
    );
}

/// Fallback for an invalid journal header: the raw search finds the same files including the
/// overflow chain; which version of a file applies is not determined.
#[test]
fn del2_raw_journal_scan_as_fallback() {
    let mut img = load("hfsplus-del2");
    wipe_slack(&mut img);
    break_journal_header(&mut img);
    let fs = open(img);
    let del = deleted(fs.as_ref());
    assert_eq!(del.len(), 46, "{del:#?}");
    assert!(del.iter().all(|(p, _)| p.starts_with(JGONE2)), "{del:#?}");
    assert_eq!(
        read_all(fs.as_ref(), &format!("{JGONE2}/a_frag.bin")),
        frag(101)
    );
    assert_eq!(
        entry(fs.as_ref(), &format!("{JGONE2}/f_versions.txt")).size,
        6000
    );
}

/// decmpfs with data in the attribute, without journal: the remnant of the attribute record really
/// is in the slack of the attributes tree; the test sets UF_COMPRESSED in the remnant of the catalog record.
#[test]
fn del2_decmpfs_inline_from_attribute_remnants() {
    let mut img = without_journal(load("hfsplus-del2"));
    for name in ["b_inline.txt", "c_lzvn.bin", "d_rsrc.bin", "cmp_keep.txt"] {
        set_compressed(&mut img, name);
    }
    let fs = open(img);
    let inline = b"deleted compressed inline data\n".repeat(20);
    let e = entry(fs.as_ref(), &format!("{GONE2}/b_inline.txt"));
    assert_eq!((e.size, e.mtime), (inline.len() as u64, Some(T)));
    assert_eq!(read_all(fs.as_ref(), &e.path), inline);
    assert_eq!(fs.data_offset(&e.path), None);
    // The reader unpacks LZVN since ADR 0058; the test data is not a valid LZVN stream and
    // unpacks to less than the 1234 bytes of the header: no content, like any remnant that cannot
    // be unpacked (formerly 1234 bytes padded with zeros).
    let l = entry(fs.as_ref(), &format!("{GONE2}/c_lzvn.bin"));
    assert_eq!(l.size, 0);
    assert!(!matches!(
        fs.open(&l.path),
        Err(flown6_image::ImageError::Unsupported(_))
    ));
    // Type 4 without a resource fork in the catalog record: no content.
    assert_eq!(entry(fs.as_ref(), &format!("{GONE2}/d_rsrc.bin")).size, 0);
    // The allocated compressed file next to it stays what it is.
    assert_eq!(
        read_all(fs.as_ref(), "keep/cmp_keep.txt"),
        b"compressed inline data\n".repeat(20)
    );
}

/// The same from the journal only: slack empty, catalog and attribute records from the node copies
/// (UF_COMPRESSED set there by the test, hence without checksums of the copies).
#[test]
fn del2_decmpfs_inline_from_journal_copies() {
    let mut img = load("hfsplus-del2");
    wipe_slack(&mut img);
    drop_copy_checksums(&mut img);
    for name in ["b_inline.txt", "c_lzvn.bin"] {
        set_compressed(&mut img, name);
    }
    let fs = open(img);
    let e = entry(fs.as_ref(), &format!("{JGONE2}/b_inline.txt"));
    assert_eq!((e.size, e.mtime), (620, Some(T)));
    assert_eq!(
        read_all(fs.as_ref(), &e.path),
        b"deleted compressed inline data\n".repeat(20)
    );
    // Not a valid LZVN stream (see above): listed, without content.
    assert_eq!(entry(fs.as_ref(), &format!("{JGONE2}/c_lzvn.bin")).size, 0);
    assert_eq!(deleted(fs.as_ref()).len(), 46);
}

/// An attribute remnant that cannot be unpacked gives no content.
#[test]
fn del2_decmpfs_with_damaged_attribute() {
    let mut img = without_journal(load("hfsplus-del2"));
    set_compressed(&mut img, "b_inline.txt");
    // zlib data of the attribute remnant in the attributes tree: behind the decmpfs header
    let attr = be32(&img, 1024 + 352 + 16) as usize * BS;
    let len = be32(&img, 1024 + 352 + 20) as usize * BS;
    let size = (20u64 * 31).to_le_bytes();
    let hits: Vec<usize> = (attr..attr + len - 16)
        .filter(|&p| &img[p..p + 4] == b"fpmc" && img[p + 8..p + 16] == size)
        .collect();
    assert_eq!(hits.len(), 1);
    img[hits[0] + 18] ^= 0x55;
    let fs = open(img);
    let e = entry(fs.as_ref(), &format!("{GONE2}/b_inline.txt"));
    assert_eq!((e.size, e.mtime), (0, Some(T)));
}

/// decmpfs type 4 (data in the resource fork). Linux writes no resource forks: the test puts
/// the fork into free blocks and enters it into the remnant of the catalog record. The
/// attribute remnant is real.
#[test]
fn del2_decmpfs_resource_fork_simulated() {
    let mut img = without_journal(load("hfsplus-del2"));
    let content: Vec<u8> = (0..150_000u32)
        .map(|i| ((i * 7) + (i / 300)) as u8)
        .collect();
    let fork = resource_fork(&content);
    let blocks = fork.len().div_ceil(BS);
    let first = free_tail(&img, blocks, 0);
    img[first * BS..first * BS + fork.len()].copy_from_slice(&fork);
    set_compressed(&mut img, "d_rsrc.bin");
    set_rsrc_fork(
        &mut img,
        "d_rsrc.bin",
        fork.len() as u64,
        first as u32,
        blocks as u32,
    );
    let fs = open(img.clone());
    let p = format!("{GONE2}/d_rsrc.bin");
    assert_eq!(entry(fs.as_ref(), &p).size, 150_000);
    assert_eq!(read_all(fs.as_ref(), &p), content);
    // No separate entry for the fork of a compressed file.
    assert!(
        !fs.entries()
            .iter()
            .any(|e| e.path.ends_with("d_rsrc.bin:rsrc"))
    );
    // A block of the fork reallocated: no content.
    let bm = bitmap_offset(&img);
    let block = first + 3;
    img[bm + block / 8] |= 0x80 >> (block % 8);
    let fs = open(img);
    assert_eq!(entry(fs.as_ref(), &p).size, 0);
    assert!(read_all(fs.as_ref(), &p).is_empty());
}

/// Resource fork of a non-compressed file as `<path>:rsrc` – deleted and allocated.
/// The test enters both forks into the catalog records (Linux writes none).
#[test]
fn del2_resource_forks_simulated() {
    let mut img = without_journal(load("hfsplus-del2"));
    let block = free_tail(&img, 1, 0);
    let rsrc = pat(1000, 29);
    img[block * BS..block * BS + 1000].copy_from_slice(&rsrc);
    set_rsrc_fork(&mut img, "e_forked.txt", 1000, block as u32, 1);
    // Allocated file: its fork points to the block of keep/keep.txt.
    let keep = open(img.clone()).data_offset("keep/keep.txt").unwrap() / BS as u64;
    set_rsrc_fork(&mut img, "hello.txt", 8, keep as u32, 1);
    let fs = open(img.clone());
    let p = format!("{GONE2}/e_forked.txt");
    assert_eq!(read_all(fs.as_ref(), &p), b"data fork of a forked file\n");
    let r = entry(fs.as_ref(), &format!("{p}:rsrc"));
    assert_eq!(
        (r.size, r.mtime, r.deleted.as_deref()),
        (1000, Some(T), Some("catalog"))
    );
    assert_eq!(r.inode, entry(fs.as_ref(), &p).inode);
    assert_eq!(read_all(fs.as_ref(), &r.path), rsrc);
    assert_eq!(fs.data_offset(&r.path), Some((block * BS) as u64));
    assert_eq!(
        fs.entries()
            .iter()
            .filter(|e| e.path.contains(":rsrc"))
            .count(),
        2
    );
    assert_eq!(read_all(fs.as_ref(), "hello.txt"), b"Hello, Wombyte!\n");
    let live = entry(fs.as_ref(), "hello.txt:rsrc");
    assert_eq!((live.size, live.deleted.as_deref()), (8, None));
    assert_eq!(read_all(fs.as_ref(), "hello.txt:rsrc"), b"keep me\n");
    // Block of the deleted fork reallocated: the entry is dropped, the file remains.
    let bm = bitmap_offset(&img);
    img[bm + block / 8] |= 0x80 >> (block % 8);
    let fs = open(img);
    assert!(!fs.entries().iter().any(|e| e.path == format!("{p}:rsrc")));
    assert_eq!(read_all(fs.as_ref(), &p), b"data fork of a forked file\n");
}

/// Bit flips in the journal, in the overflow and attributes trees, plus truncated images.
#[test]
fn fuzz_deleted2() {
    let n = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut base = load("hfsplus-del2");
        for name in ["b_inline.txt", "c_lzvn.bin", "d_rsrc.bin"] {
            set_compressed(&mut base, name);
        }
        let (jstart, jsize) = journal(&base);
        for cut in [
            jstart + 100,
            jstart + 4096,
            jstart + jsize - 3000,
            base.len() - 1,
        ] {
            exercise(base[..cut].to_vec());
        }
        let lists = block_lists(&base);
        let tree = |fork: usize| {
            (
                be32(&base, 1024 + fork + 16) as usize * BS,
                be32(&base, 1024 + fork + 20) as usize * BS,
            )
        };
        let (ext, ext_len) = tree(192);
        let (attr, attr_len) = tree(352);
        let mut rng = Rng(0x2B48_0D17_55AA_9E31);
        for i in 0..n {
            let mut img = base.clone();
            if i % 2 == 0 {
                drop_copy_checksums(&mut img);
            }
            for _ in 0..1 + rng.next() % 6 {
                let r = rng.next() as usize;
                let off = match i % 6 {
                    0 => jstart + r % 44,
                    1 => lists[r % lists.len()] + (r >> 8) % 4096,
                    2 => jstart + r % jsize,
                    3 => ext + r % ext_len,
                    4 => attr + r % attr_len,
                    _ => jstart + 512 + r % (128 << 10),
                };
                img[off] ^= 1 << (rng.next() % 8);
                // Block lists with a new checksum so that the error reaches the parser.
                if i % 6 == 1 {
                    let p = lists[r % lists.len()];
                    img[p + 8..p + 12].fill(0);
                    let c = jnl_checksum(&img[p..p + 32]);
                    img[p + 8..p + 12].copy_from_slice(&c.to_le_bytes());
                }
            }
            exercise(img);
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("hfsplus-del2: fuzz run hangs or crashed"));
}

/// A forged node count in the catalog header node (u32::MAX) with a forged catalog size and
/// block count is capped at the nodes the tree file actually stores: opening stays fast (no
/// node map and free-node scan over 2^28 phantom nodes) and the files stay the same.
#[test]
fn forged_catalog_node_count_is_capped() {
    let img = load("hfsplus-del");
    let reference: Vec<String> = open(img.clone())
        .entries()
        .iter()
        .map(|e| e.path.clone())
        .collect();
    let mut img = img;
    // Catalog fork in the volume header (offset 1024 + 272), first extent start block.
    let cat_block = be32(&img, 1024 + 272 + 16) as usize;
    let block_size = be32(&img, 1024 + 40) as usize;
    // Header node: node descriptor (14 bytes), then totalNodes at offset 22 of the header record.
    let at = cat_block * block_size + 14 + 22;
    img[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    // Volume block count and catalog logical size: 1 TiB of catalog "within" the volume.
    img[1024 + 44..1024 + 48].copy_from_slice(&u32::MAX.to_be_bytes());
    img[1024 + 272..1024 + 280].copy_from_slice(&(1u64 << 40).to_be_bytes());
    let fs = open(img);
    let paths: Vec<String> = fs.entries().iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths, reference);
}
