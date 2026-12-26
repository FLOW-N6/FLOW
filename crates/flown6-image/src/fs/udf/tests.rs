//! Unit tests with a hand-built mini volume: ICB chain (strategy 4096), allocation
//! extent descriptors, deleted files and directories, cycles, hostile input.

#![allow(clippy::unwrap_used)]

use super::desc::crc16;
use super::*;
use crate::MemDevice;
use std::io::Read;

const SS: usize = 2048;
const PSTART: usize = 300;
const PLEN: usize = 64;

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// Sets the tag identifier, location, CRC (over `len` bytes) and checksum.
fn seal(b: &mut [u8], id: u16, loc: u32, len: usize) {
    put16(b, 0, id);
    put16(b, 2, 2);
    put32(b, 12, loc);
    put16(b, 10, (len - 16) as u16);
    let c = crc16(&b[16..len]);
    put16(b, 8, c);
    b[4] = 0;
    b[4] = b[..16].iter().fold(0u8, |s, x| s.wrapping_add(*x));
}

fn fid(dir: u32, chars: u8, name: &str, lbn: u32, uid: u32) -> Vec<u8> {
    let mut n = vec![8u8];
    n.extend_from_slice(name.as_bytes());
    if name.is_empty() {
        n.clear();
    }
    let mut f = vec![0u8; 38];
    put16(&mut f, 16, 1);
    f[18] = chars;
    f[19] = n.len() as u8;
    put32(&mut f, 20, SS as u32);
    put32(&mut f, 24, lbn);
    put32(&mut f, 32, uid);
    f.extend_from_slice(&n);
    while !f.len().is_multiple_of(4) {
        f.push(0);
    }
    let len = f.len();
    seal(&mut f, TAG_FID, dir, len);
    f
}

struct B(Vec<u8>);

impl B {
    fn blk(&mut self, lbn: usize) -> &mut [u8] {
        let o = (PSTART + lbn) * SS;
        &mut self.0[o..o + SS]
    }

    /// File entry with strategy, AD type and AD area.
    #[allow(clippy::too_many_arguments)]
    fn fe(&mut self, lbn: usize, ft: u8, strategy: u16, adt: u16, ads: &[u8], size: u64, uid: u64) {
        let b = self.blk(lbn);
        put16(b, 20, strategy);
        put16(b, 24, 1);
        b[27] = ft;
        put16(b, 34, adt);
        b[56..64].copy_from_slice(&size.to_le_bytes());
        // mtime 2021-03-04 05:06:06 UTC
        put16(b, 84, 0x1000);
        put16(b, 86, 2021);
        b[88..93].copy_from_slice(&[3, 4, 5, 6, 6]);
        b[160..168].copy_from_slice(&uid.to_le_bytes());
        put32(b, 172, ads.len() as u32);
        b[176..176 + ads.len()].copy_from_slice(ads);
        seal(b, TAG_FE, lbn as u32, 176 + ads.len());
    }

    fn dir(&mut self, lbn: usize, fids: &[Vec<u8>]) {
        let d: Vec<u8> = fids.concat();
        let n = d.len() as u64;
        self.fe(lbn, FT_DIR, 4, 3, &d, n, 0);
    }
}

fn short_ad(len: u32, typ: u32, lbn: u32) -> Vec<u8> {
    let mut v = (len | (typ << 30)).to_le_bytes().to_vec();
    v.extend_from_slice(&lbn.to_le_bytes());
    v
}

/// Builds the mini volume (sector and block size 2048, one partition of type 1).
fn build() -> Vec<u8> {
    let mut b = B(vec![0u8; (PSTART + PLEN) * SS]);
    for (i, id) in [&b"BEA01"[..], b"NSR02", b"TEA01"].iter().enumerate() {
        let o = 32_768 + i * SS;
        b.0[o + 1..o + 6].copy_from_slice(id);
        b.0[o + 6] = 1;
    }
    let av = &mut b.0[256 * SS..257 * SS];
    put32(av, 16, 16 * SS as u32);
    put32(av, 20, 257);
    put32(av, 24, 16 * SS as u32);
    put32(av, 28, 257);
    seal(av, TAG_AVDP, 256, 512);
    let pd = &mut b.0[257 * SS..258 * SS];
    put32(pd, 188, PSTART as u32);
    put32(pd, 192, PLEN as u32);
    seal(pd, TAG_PD, 257, 512);
    let lvd = &mut b.0[258 * SS..259 * SS];
    put32(lvd, 212, SS as u32);
    put32(lvd, 248, SS as u32);
    put32(lvd, 264, 6);
    put32(lvd, 268, 1);
    lvd[440] = 1;
    lvd[441] = 6;
    put16(lvd, 442, 1);
    seal(lvd, TAG_LVD, 258, 446);
    seal(&mut b.0[259 * SS..260 * SS], TAG_TD, 259, 512);
    // FSD → root at block 1
    let fsd = b.blk(0);
    put32(fsd, 400, SS as u32);
    put32(fsd, 404, 1);
    seal(fsd, TAG_FSD, 0, 512);
    b.dir(
        1,
        &[
            fid(1, FID_PARENT | 2, "", 1, 0),
            fid(1, 0, "file.txt", 2, 0),
            fid(1, 2, "loop", 1, 0),
            fid(1, FID_DELETED, "del.txt", 3, 77),
            fid(1, FID_DELETED, "reused.txt", 2, 0),
            fid(1, FID_DELETED, "wronguid.txt", 3, 78),
            fid(1, 0, "chain.txt", 4, 0),
            fid(1, FID_DELETED | 2, "olddir", 8, 0),
            fid(1, 0, "aed.bin", 10, 0),
            fid(1, 0, "cyc.bin", 12, 0),
            fid(1, 0, "a/b", 2, 0),
        ],
    );
    b.fe(2, FT_FILE, 4, 3, b"hello", 5, 0);
    b.fe(3, FT_FILE, 4, 3, b"gone", 4, 77);
    // Strategy 4096: old version at 4, indirect entry at 5 → new version at 6
    b.fe(4, FT_FILE, 4096, 3, b"old", 3, 0);
    let ie = b.blk(5);
    put32(ie, 36, SS as u32);
    put32(ie, 40, 6);
    seal(ie, TAG_IE, 5, 52);
    b.fe(6, FT_FILE, 4096, 3, b"new!", 4, 0);
    // deleted directory with content
    b.dir(
        8,
        &[
            fid(8, FID_PARENT | 2, "", 1, 0),
            fid(8, 0, "inner.txt", 9, 0),
        ],
    );
    b.fe(9, FT_FILE, 4, 3, b"inner", 5, 0);
    // AED: 2048 bytes at block 20, continuation at 11: hole 2048, 100 bytes at block 21
    let mut ads = short_ad(SS as u32, 0, 20);
    ads.extend(short_ad(SS as u32, 3, 11));
    b.fe(10, FT_FILE, 4, 0, &ads, 2 * SS as u64 + 100, 0);
    let mut aed_ads = short_ad(SS as u32, 2, 0);
    aed_ads.extend(short_ad(100, 0, 21));
    let aed = b.blk(11);
    put32(aed, 20, aed_ads.len() as u32);
    aed[24..24 + aed_ads.len()].copy_from_slice(&aed_ads);
    seal(aed, TAG_AED, 11, 24 + aed_ads.len());
    b.blk(20).fill(0xAA);
    b.blk(21).fill(0xBB);
    // AED cycle: 13 refers to itself
    b.fe(12, FT_FILE, 4, 0, &short_ad(SS as u32, 3, 13), 10, 0);
    let ads = short_ad(SS as u32, 3, 13);
    let aed = b.blk(13);
    put32(aed, 20, 8);
    aed[24..32].copy_from_slice(&ads);
    seal(aed, TAG_AED, 13, 32);
    b.0
}

fn open(img: Vec<u8>) -> Result<Option<Box<dyn FileSystem>>> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    let head_len = super::super::HEAD_LEN.min(dev.size() as usize);
    let mut head = vec![0u8; head_len];
    dev.read_exact_at(0, &mut head).unwrap();
    probe(&dev, &head)
}

fn read(fs: &dyn FileSystem, p: &str) -> Vec<u8> {
    let mut v = Vec::new();
    fs.open(p).unwrap().read_to_end(&mut v).unwrap();
    v
}

#[test]
fn mini_volume() {
    let fs = open(build()).unwrap().unwrap();
    let paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "[deleted]/deleted/del.txt",
            "[deleted]/deleted/olddir/inner.txt",
            "a_b",
            "aed.bin",
            "chain.txt",
            "cyc.bin",
            "file.txt",
        ]
    );
    assert_eq!(read(fs.as_ref(), "file.txt"), b"hello");
    assert_eq!(read(fs.as_ref(), "chain.txt"), b"new!");
    assert_eq!(read(fs.as_ref(), "[deleted]/deleted/del.txt"), b"gone");
    assert_eq!(
        read(fs.as_ref(), "[deleted]/deleted/olddir/inner.txt"),
        b"inner"
    );
    let e = &fs.entries()[0];
    assert_eq!(e.deleted.as_deref(), Some("deleted"));
    assert_eq!(e.mtime, Some(1_614_834_366));
    let aed = read(fs.as_ref(), "aed.bin");
    assert_eq!(aed.len(), 2 * SS + 100);
    assert!(aed[..SS].iter().all(|&b| b == 0xAA));
    assert!(aed[SS..2 * SS].iter().all(|&b| b == 0));
    assert!(aed[2 * SS..].iter().all(|&b| b == 0xBB));
    assert_eq!(fs.allocated("aed.bin"), Some(SS as u64 + 100));
    assert_eq!(fs.data_offset("aed.bin"), Some(((PSTART + 20) * SS) as u64));
    assert!(fs.open("cyc.bin").is_err());
    assert_eq!(fs.data_offset("cyc.bin"), None);
}

/// Mirror of the metadata file, VAT and sparing occur in the integration tests; here only
/// the cases "no UDF signature" and "UDF recognised but broken".
#[test]
fn detection() {
    assert!(open(vec![0u8; 200_000]).unwrap().is_none());
    let mut img = build();
    img[256 * SS..257 * SS].fill(0);
    assert!(open(img.clone()).is_err());
    // with ISO 9660 next to it, its reader takes over
    img[32_768..32_774].copy_from_slice(b"\x01CD001");
    assert!(open(img).is_err());
}

#[test]
fn lost_parts_are_reported() {
    use crate::damage::track;
    // Undamaged: nothing noted, the hole in aed.bin is no damage.
    let fs = open(build()).unwrap().unwrap();
    assert_eq!(fs.warnings(), Vec::<String>::new());
    assert!(track(|| read(fs.as_ref(), "aed.bin")).1.is_empty());

    let mut b = B(build());
    // Extents end after 2048 of 6000 bytes.
    b.fe(10, FT_FILE, 4, 0, &short_ad(SS as u32, 0, 20), 6000, 0);
    b.dir(
        8,
        &[
            fid(8, FID_PARENT | 2, "", 1, 0),
            fid(8, 0, "x.txt", 2, 0),
            fid(8, 0, "", 9, 0),
            fid(8, 0, "inner.txt", 9, 0),
        ],
    );
    b.dir(1, &[fid(1, 0, "aed.bin", 10, 0), fid(1, 2, "dir", 8, 0)]);
    // Tag of "x.txt" broken.
    let at = b.blk(8).windows(5).position(|w| w == b"x.txt").unwrap() - 39;
    b.blk(8)[at] ^= 0xFF;
    let fs = open(b.0).unwrap().unwrap();
    let (data, damage) = track(|| read(fs.as_ref(), "aed.bin"));
    assert_eq!(data.len(), 6000);
    assert_eq!(damage.zeroed_bytes, 6000 - SS as u64);
    assert!(fs.entries().iter().any(|e| e.path == "dir/inner.txt"));
    assert_eq!(
        fs.warnings(),
        [
            "1× directory area not readable, files or directories may be missing (e.g. /dir (byte 40))",
            "1× directory entry without a readable name, not listed (e.g. /dir (file entry at block 9))"
        ]
    );
}

/// Times without a time zone are local times (ADR 0088).
#[test]
fn times_without_a_zone_are_local() {
    let mut img = build();
    let at = (PSTART + 2) * SS;
    put16(&mut img, at + 84, 0x1000 | (-2047i16 as u16 & 0x0FFF));
    let fs = open(img).unwrap().unwrap();
    let get = |p: &str| fs.entries().iter().find(|e| e.path == p).unwrap();
    let e = get("file.txt");
    assert_eq!(
        (e.mtime, e.local_times),
        (Some(1_614_834_366), crate::LOCAL_MTIME)
    );
    assert_eq!(get("chain.txt").local_times, 0);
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
    if let Ok(Some(fs)) = open(img) {
        let mut buf = vec![0u8; 65_536];
        for e in fs.entries().iter().take(100) {
            if let Ok(mut r) = fs.open(&e.path) {
                let mut budget = 1usize << 20;
                while budget > 0 {
                    match r.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => budget = budget.saturating_sub(n),
                    }
                }
            }
            let _ = fs.allocated(&e.path);
            let _ = fs.data_offset(&e.path);
        }
    }
}

#[test]
fn hostile_input() {
    let base = build();
    for frac in [1usize, 5, 10, 30, 50, 60, 80, 95, 99] {
        exercise(base[..base.len() * frac / 100].to_vec());
    }
    // Bit flips in the allocated sectors (descriptors and data)
    let used: Vec<usize> = (0..base.len() / 512)
        .filter(|&s| base[s * 512..(s + 1) * 512].iter().any(|&b| b != 0))
        .collect();
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    for _ in 0..3000 {
        let mut img = base.clone();
        for _ in 0..1 + rng.next() % 6 {
            let s = used[(rng.next() % used.len() as u64) as usize];
            let o = s * 512 + (rng.next() % 512) as usize;
            img[o] ^= 1 << (rng.next() % 8);
        }
        exercise(img);
    }
    // Random bytes behind a valid recognition sequence
    for _ in 0..50 {
        let mut img = base.clone();
        for x in img[256 * SS..].iter_mut() {
            *x = rng.next() as u8;
        }
        exercise(img);
    }
}
