//! Tests of the block resolution against hand-built VSS structures (no NTFS). The structures
//! follow the same format description as the reader; they check the logic, not the
//! agreement with Windows.

use super::*;
use crate::MemDevice;

const B: usize = BLOCK as usize;
/// Blocks of the volume; block `i` of the current state is filled with `0x40 + i`.
const BLOCKS: usize = 32;

/// Entry of a block list: (original block, relative offset, data offset, flags, bitmap).
type Desc = (u64, u64, u64, u32, u32);

struct Vol {
    img: Vec<u8>,
    /// Catalog entries.
    cat: Vec<Vec<u8>>,
}

fn block(rec: u32, next: u64) -> Vec<u8> {
    let mut b = vec![0u8; B];
    b[..16].copy_from_slice(&VSS_ID);
    b[16..20].copy_from_slice(&1u32.to_le_bytes());
    b[20..24].copy_from_slice(&rec.to_le_bytes());
    b[40..48].copy_from_slice(&next.to_le_bytes());
    b
}

impl Vol {
    fn new() -> Vol {
        let mut img = Vec::new();
        for i in 0..BLOCKS {
            img.extend(std::iter::repeat_n(0x40 + i as u8, B));
        }
        Vol {
            img,
            cat: Vec::new(),
        }
    }

    /// Appends a block and returns its offset.
    fn push(&mut self, b: Vec<u8>) -> u64 {
        let off = self.img.len() as u64;
        self.img.extend(b);
        off
    }

    /// Saved data block, filled with `fill`.
    fn data(&mut self, fill: u8) -> u64 {
        self.push(vec![fill; B])
    }

    fn bitmap(&mut self, unused: &[u64]) -> u64 {
        let mut b = block(REC_BITMAP, 0);
        for &u in unused {
            b[BLOCK_HEADER + (u / 8) as usize] |= 1 << (u % 8);
        }
        self.push(b)
    }

    /// Store with block list (chained in `lists` blocks) and bitmaps; adds the
    /// catalog entries.
    fn store(
        &mut self,
        id: u8,
        created: u64,
        descs: &[Desc],
        unused: &[u64],
        prev: Option<&[u64]>,
    ) {
        let header = self.push(block(REC_STORE_HEADER, 0));
        let bitmap = self.bitmap(unused);
        let prev_bitmap = prev.map_or(0, |p| self.bitmap(p));
        // Two entries per list block so that the chain is checked.
        let chunks: Vec<&[Desc]> = descs.chunks(2).collect();
        let first = self.img.len() as u64;
        for (i, c) in chunks.iter().enumerate() {
            let next = if i + 1 < chunks.len() {
                first + ((i + 1) * B) as u64
            } else {
                0
            };
            let mut b = block(REC_BLOCK_LIST, next);
            for (k, d) in c.iter().enumerate() {
                let o = BLOCK_HEADER + k * DESCRIPTOR;
                b[o..o + 8].copy_from_slice(&(d.0 * BLOCK).to_le_bytes());
                b[o + 8..o + 16].copy_from_slice(&d.1.to_le_bytes());
                b[o + 16..o + 24].copy_from_slice(&d.2.to_le_bytes());
                b[o + 24..o + 28].copy_from_slice(&d.3.to_le_bytes());
                b[o + 28..o + 32].copy_from_slice(&d.4.to_le_bytes());
            }
            self.push(b);
        }
        let block_list = if chunks.is_empty() {
            self.push(block(REC_BLOCK_LIST, 0))
        } else {
            first
        };
        let mut guid = [0u8; 16];
        guid[0] = id;
        let mut e2 = vec![0u8; CATALOG_ENTRY];
        e2[..8].copy_from_slice(&2u64.to_le_bytes());
        e2[8..16].copy_from_slice(&((BLOCKS * B) as u64).to_le_bytes());
        e2[16..32].copy_from_slice(&guid);
        e2[48..56].copy_from_slice(&created.to_le_bytes());
        let mut e3 = vec![0u8; CATALOG_ENTRY];
        e3[..8].copy_from_slice(&3u64.to_le_bytes());
        e3[8..16].copy_from_slice(&block_list.to_le_bytes());
        e3[16..32].copy_from_slice(&guid);
        e3[32..40].copy_from_slice(&header.to_le_bytes());
        e3[48..56].copy_from_slice(&bitmap.to_le_bytes());
        e3[72..80].copy_from_slice(&prev_bitmap.to_le_bytes());
        self.cat.push(e2);
        self.cat.push(e3);
    }

    /// Writes catalog and volume header; returns the device.
    fn finish(mut self) -> Arc<dyn BlockDevice> {
        let mut c = block(REC_CATALOG, 0);
        // An unused entry (type 1) up front.
        c[BLOCK_HEADER] = 1;
        for (i, e) in self.cat.iter().enumerate() {
            let o = BLOCK_HEADER + (i + 1) * CATALOG_ENTRY;
            c[o..o + CATALOG_ENTRY].copy_from_slice(e);
        }
        let cat = self.push(c);
        let h = &mut self.img[HEADER_OFFSET..HEADER_OFFSET + 64];
        h[..16].copy_from_slice(&VSS_ID);
        h[16..20].copy_from_slice(&1u32.to_le_bytes());
        h[20..24].copy_from_slice(&REC_VOLUME_HEADER.to_le_bytes());
        h[48..56].copy_from_slice(&cat.to_le_bytes());
        Arc::new(MemDevice(self.img))
    }
}

/// Opens all shadow copies: (number, device), newest first.
fn snapshots(dev: &Arc<dyn BlockDevice>) -> Vec<(usize, SnapDev)> {
    let mut head = vec![0u8; super::super::HEAD_LEN];
    dev.read_exact_at(0, &mut head).unwrap();
    let infos = read_catalog(dev.as_ref(), catalog_offset(&head).unwrap()).unwrap();
    let mut o = Opener::new(dev.clone(), infos);
    let mut out = Vec::new();
    while let Some((i, d)) = o.next() {
        out.push((i.number, d));
    }
    out
}

/// Fill byte of block `b` in the view (the block must be filled uniformly).
fn fill(d: &SnapDev, b: u64) -> u8 {
    let mut buf = vec![0u8; B];
    d.read_exact_at(b * BLOCK, &mut buf).unwrap();
    assert!(buf.iter().all(|&x| x == buf[0]), "block {b} not uniform");
    buf[0]
}

const CUR: u8 = 0x40;

#[test]
fn blocks_come_from_own_store_then_newer_stores_then_volume() {
    let mut v = Vol::new();
    let a = v.data(0xA1);
    let b = v.data(0xB2);
    let c = v.data(0xC3);
    // The newer store comes first in the catalog: the number follows the creation time.
    v.store(
        2,
        2000,
        &[(4, 0, b, 0, 0), (3, 0, c, 0, 0)],
        &[6],
        Some(&[6, 7]),
    );
    v.store(1, 1000, &[(3, 0, a, 0, 0)], &[6, 7], None);
    let dev = v.finish();
    let s = snapshots(&dev);
    assert_eq!(s.iter().map(|x| x.0).collect::<Vec<_>>(), [2, 1]);
    let (new, old) = (&s[0].1, &s[1].1);
    assert_eq!(new.size(), (BLOCKS * B) as u64);
    // oldest: block 3 from its own store, block 4 from the newer one, block 5 from today
    assert_eq!(fill(old, 3), 0xA1);
    assert_eq!(fill(old, 4), 0xB2);
    assert_eq!(fill(old, 5), CUR + 5);
    // newest: does not see the older store
    assert_eq!(fill(new, 3), 0xC3);
    assert_eq!(fill(new, 4), 0xB2);
    // Unused blocks: zeroed only in the newest, and only if the previous bitmap
    // lists them too.
    assert_eq!(fill(new, 6), 0);
    assert_eq!(fill(old, 6), CUR + 6);
    assert_eq!(fill(old, 7), CUR + 7);
    // Reading across block boundaries and at the end
    let mut buf = vec![0u8; 3 * B];
    new.read_exact_at(2 * BLOCK + 100, &mut buf).unwrap();
    assert_eq!(buf[0], CUR + 2);
    assert_eq!(buf[B - 100], 0xC3);
    assert_eq!(buf[2 * B - 100], 0xB2);
    assert_eq!(buf[3 * B - 1], CUR + 5);
    assert_eq!(new.read_at(new.size(), &mut buf).unwrap(), 0);
    assert_eq!(new.read_at(new.size() - 10, &mut buf).unwrap(), 10);
}

#[test]
fn bitmap_without_previous_and_implausible_bitmap() {
    let mut v = Vol::new();
    v.store(1, 1000, &[], &[6], None);
    let dev = v.finish();
    let s = snapshots(&dev);
    assert_eq!(fill(&s[0].1, 6), 0);
    assert_eq!(fill(&s[0].1, 5), CUR + 5);

    // Block 0 (boot sector) as unused: the bitmap is not applied.
    let mut v = Vol::new();
    v.store(1, 1000, &[], &[0, 6], None);
    let dev = v.finish();
    let s = snapshots(&dev);
    assert_eq!(fill(&s[0].1, 6), CUR + 6);
}

#[test]
fn forwarder_and_reverse_list() {
    // Forwarder 7 → 8: block 7 of the shadow copy is at 8 today; 8 was unused back then.
    let mut v = Vol::new();
    v.store(
        1,
        1000,
        &[(7, 8 * BLOCK, 0, FLAG_FORWARDER, 0)],
        &[8, 9],
        None,
    );
    let dev = v.finish();
    let s = snapshots(&dev);
    assert_eq!(fill(&s[0].1, 7), CUR + 8);
    // The target of a forwarder is not zeroed despite the bitmap, another unused block is.
    assert_eq!(fill(&s[0].1, 8), CUR + 8);
    assert_eq!(fill(&s[0].1, 9), 0);

    // The target is overwritten later: the entry for 8 actually saves block 7.
    let mut v = Vol::new();
    let d = v.data(0xD4);
    v.store(
        1,
        1000,
        &[
            (7, 8 * BLOCK, 0, FLAG_FORWARDER, 0),
            (5, 0, d, FLAG_NOT_USED, 0),
            (8, 0, d, 0, 0),
        ],
        &[8],
        None,
    );
    let dev = v.finish();
    let s = snapshots(&dev);
    assert_eq!(fill(&s[0].1, 7), 0xD4);
    assert_eq!(fill(&s[0].1, 8), 0);
    // Entry with "do not use" does not count.
    assert_eq!(fill(&s[0].1, 5), CUR + 5);

    // Forwarder in the older store, target saved in the newer store.
    let mut v = Vol::new();
    let e = v.data(0xE5);
    v.store(1, 1000, &[(7, 8 * BLOCK, 0, FLAG_FORWARDER, 0)], &[], None);
    v.store(2, 2000, &[(8, 0, e, 0, 0)], &[], None);
    let dev = v.finish();
    let s = snapshots(&dev);
    assert_eq!(fill(&s[1].1, 7), 0xE5);
    assert_eq!(fill(&s[0].1, 7), CUR + 7);

    // Forwarder to itself is ignored.
    let mut v = Vol::new();
    v.store(1, 1000, &[(7, 7 * BLOCK, 0, FLAG_FORWARDER, 0)], &[], None);
    let dev = v.finish();
    assert_eq!(fill(&snapshots(&dev)[0].1, 7), CUR + 7);
}

#[test]
fn overlay_covers_parts_of_a_block() {
    let mut v = Vol::new();
    let o = v.data(0x0F);
    let r = v.data(0x77);
    v.store(
        1,
        1000,
        &[
            // Block 9: overlay only, parts 0 and 2; later extended by part 31
            (9, 0, o, FLAG_OVERLAY, 0b101),
            (9, 1, 0x4000, FLAG_OVERLAY, 1 << 31),
            // Block 10: overlay (part 1) and regular entry; the last regular one wins
            (10, 0, o, FLAG_OVERLAY, 0b10),
            (10, 0, o, 0, 0),
            (10, 0, r, 0, 0),
        ],
        &[],
        None,
    );
    v.store(2, 2000, &[], &[], None);
    let dev = v.finish();
    let s = snapshots(&dev);
    let d = &s[1].1;
    let mut buf = vec![0u8; B];
    d.read_exact_at(9 * BLOCK, &mut buf).unwrap();
    for (i, part) in buf.chunks(512).enumerate() {
        let want = if matches!(i, 0 | 2 | 31) {
            0x0F
        } else {
            CUR + 9
        };
        assert!(part.iter().all(|&x| x == want), "block 9 part {i}");
    }
    d.read_exact_at(10 * BLOCK, &mut buf).unwrap();
    for (i, part) in buf.chunks(512).enumerate() {
        let want = if i == 1 { 0x0F } else { 0x77 };
        assert!(part.iter().all(|&x| x == want), "block 10 part {i}");
    }
    // Reading across part boundaries
    let mut small = [0u8; 600];
    d.read_exact_at(9 * BLOCK + 400, &mut small).unwrap();
    assert_eq!(
        (small[0], small[111], small[112], small[599]),
        (0x0F, 0x0F, CUR + 9, CUR + 9)
    );
}

/// Offset of the catalog block and of the catalog entries of type 3.
fn type3_entries(img: &[u8]) -> Vec<usize> {
    let cat = le64(img, HEADER_OFFSET + 48) as usize;
    (0..127)
        .map(|i| cat + BLOCK_HEADER + i * CATALOG_ENTRY)
        .filter(|&o| le64(img, o) == 3)
        .collect()
}

fn two_stores() -> Vec<u8> {
    let mut v = Vol::new();
    let a = v.data(0xA1);
    let b = v.data(0xB2);
    v.store(
        1,
        1000,
        &[(3, 0, a, 0, 0), (4, 0, a, 0, 0), (5, 0, a, 0, 0)],
        &[],
        None,
    );
    v.store(2, 2000, &[(4, 0, b, 0, 0)], &[], None);
    let dev = v.finish();
    let mut img = vec![0u8; dev.size() as usize];
    dev.read_exact_at(0, &mut img).unwrap();
    img
}

fn numbers(img: Vec<u8>) -> Vec<usize> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    snapshots(&dev).iter().map(|s| s.0).collect()
}

/// Missing shadow copies are named: how many, and why.
#[test]
fn stopped_chain_is_explained() {
    let stopped = |img: Vec<u8>| -> Option<String> {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let mut head = vec![0u8; super::super::HEAD_LEN];
        dev.read_exact_at(0, &mut head).unwrap();
        let infos = read_catalog(dev.as_ref(), catalog_offset(&head).unwrap()).unwrap();
        let mut o = Opener::new(dev, infos);
        while o.next().is_some() {}
        o.stopped
    };
    let img = two_stores();
    assert_eq!(stopped(img.clone()), None);
    let newest = type3_entries(&img)[1];
    let mut x = img.clone();
    let list = le64(&x, newest + 8) as usize;
    x[list] ^= 0xFF;
    let why = stopped(x).unwrap();
    assert!(
        why.starts_with("Shadow copy 2: store not readable") && why.contains("1 older one"),
        "{why}"
    );
    let mut x = img;
    x[newest] = 1;
    assert!(stopped(x).unwrap().contains("missing in the catalog"));
}

#[test]
fn broken_store_drops_it_and_all_older_snapshots() {
    let img = two_stores();
    assert_eq!(numbers(img.clone()), [2, 1]);
    let t3 = type3_entries(&img);
    let list = |i: usize| le64(&img, t3[i] + 8) as usize;

    // Block list of the older store without identifier: only the newer shadow copy remains.
    let mut x = img.clone();
    x[list(0)] ^= 0xFF;
    assert_eq!(numbers(x), [2]);
    // Block list of the newer store broken: the older one is dropped too.
    let mut x = img.clone();
    x[list(1)] ^= 0xFF;
    assert_eq!(numbers(x), Vec::<usize>::new());
    // Cycle in the block list (second block points to the first).
    let mut x = img.clone();
    let second = le64(&x, list(0) + 40) as usize;
    assert_ne!(second, 0);
    x[second + 40..second + 48].copy_from_slice(&(list(0) as u64).to_le_bytes());
    assert_eq!(numbers(x), [2]);
    // Saved data outside the device.
    let mut x = img.clone();
    let o = list(0) + BLOCK_HEADER + 16;
    x[o..o + 8].copy_from_slice(&(img.len() as u64).to_le_bytes());
    assert_eq!(numbers(x), [2]);
    // Original offset not on a block boundary.
    let mut x = img.clone();
    x[list(0) + BLOCK_HEADER] = 1;
    assert_eq!(numbers(x), [2]);
    // Store header with wrong record type.
    let mut x = img.clone();
    let h = le64(&x, t3[0] + 32) as usize;
    x[h + 20] = 9;
    assert_eq!(numbers(x), [2]);
    // Catalog entry type 3 missing.
    let mut x = img.clone();
    x[t3[0]] = 1;
    assert_eq!(numbers(x), [2]);
    // Bitmap broken: the shadow copy remains, only without zeros.
    let mut x = img.clone();
    let bm = le64(&x, t3[1] + 48) as usize;
    x[bm] ^= 0xFF;
    assert_eq!(numbers(x), [2, 1]);
    // Truncated device: stores lie beyond the end.
    let mut x = img.clone();
    x.truncate(list(0));
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(x));
    let head = {
        let mut h = vec![0u8; super::super::HEAD_LEN];
        dev.read_exact_at(0, &mut h).unwrap();
        h
    };
    assert!(read_catalog(dev.as_ref(), catalog_offset(&head).unwrap()).is_err());
}

#[test]
fn header_and_catalog_checks() {
    let img = two_stores();
    assert!(catalog_offset(&img).is_some());
    let mut x = img.clone();
    x[HEADER_OFFSET] ^= 1;
    assert!(catalog_offset(&x).is_none());
    let mut x = img.clone();
    x[HEADER_OFFSET + 16] = 3;
    assert!(catalog_offset(&x).is_none());
    let mut x = img.clone();
    x[HEADER_OFFSET + 48..HEADER_OFFSET + 56].fill(0);
    assert!(catalog_offset(&x).is_none());
    assert!(catalog_offset(&img[..HEADER_OFFSET + 10]).is_none());

    let cat = catalog_offset(&img).unwrap();
    // Catalog block points to itself.
    let mut x = img.clone();
    let c = cat as usize;
    x[c + 40..c + 48].copy_from_slice(&cat.to_le_bytes());
    assert!(read_catalog(&MemDevice(x), cat).is_err());
    // Catalog offset beyond the device or without identifier.
    assert!(read_catalog(&MemDevice(img.clone()), img.len() as u64).is_err());
    assert!(read_catalog(&MemDevice(img.clone()), u64::MAX - 5).is_err());
    assert!(read_catalog(&MemDevice(img.clone()), BLOCK).is_err());
}

/// Arbitrarily corrupted metadata: no panic, and reading terminates.
#[test]
fn flipped_bytes_never_panic() {
    let img = two_stores();
    let meta = BLOCKS * B;
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..300 {
        let mut x = img.clone();
        for _ in 0..4 {
            let at = meta + (rnd() as usize) % (x.len() - meta);
            // preferably in headers and entries (block start), otherwise anywhere
            let at = if rnd() % 2 == 0 {
                at / B * B + at % 192
            } else {
                at
            };
            x[at] = rnd() as u8;
        }
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(x));
        let Ok(infos) = read_catalog(dev.as_ref(), catalog_offset(&img).unwrap()) else {
            continue;
        };
        let mut o = Opener::new(dev.clone(), infos);
        let mut buf = vec![0u8; B + 77];
        while let Some((_, d)) = o.next() {
            for b in 0..BLOCKS as u64 {
                let _ = d.read_at(b * BLOCK + 5, &mut buf);
            }
        }
    }
}
