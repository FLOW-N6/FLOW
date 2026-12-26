//! Synthetic images: multi-extent over 4 GiB, interleave, versions, flags, Rock Ridge with
//! continuation areas, cycles and broken input.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::MemDevice;
use std::io::{Read, Seek, SeekFrom};

const ROOT: u32 = 20;

fn both32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    b[off + 4..off + 8].copy_from_slice(&v.to_be_bytes());
}

fn rec(name: &[u8], extent: u32, len: u32, flags: u8, su: &[u8]) -> Vec<u8> {
    let pad = usize::from(name.len().is_multiple_of(2));
    let mut total = 33 + name.len() + pad + su.len();
    total += total % 2;
    let mut r = vec![0u8; total];
    r[0] = total as u8;
    both32(&mut r, 2, extent);
    both32(&mut r, 10, len);
    r[18..25].copy_from_slice(&[121, 3, 4, 5, 6, 6, 0]);
    r[25] = flags;
    r[28..30].copy_from_slice(&1u16.to_le_bytes());
    r[30..32].copy_from_slice(&1u16.to_be_bytes());
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r[33 + name.len() + pad..33 + name.len() + pad + su.len()].copy_from_slice(su);
    r
}

fn dot(extent: u32, su: &[u8]) -> Vec<Vec<u8>> {
    vec![
        rec(&[0], extent, 2048, 2, su),
        rec(&[1], ROOT, 2048, 2, &[]),
    ]
}

/// Image with PVD (sector 16), terminator, root at sector 20.
fn image(sectors: usize, root: &[Vec<u8>]) -> Vec<u8> {
    let mut img = vec![0u8; sectors * 2048];
    let p = 16 * 2048;
    img[p] = 1;
    img[p + 1..p + 6].copy_from_slice(b"CD001");
    img[p + 6] = 1;
    both32(&mut img, p + 80, sectors as u32);
    img[p + 128..p + 130].copy_from_slice(&2048u16.to_le_bytes());
    img[p + 130..p + 132].copy_from_slice(&2048u16.to_be_bytes());
    let r = rec(&[0], ROOT, 2048, 2, &[]);
    img[p + 156..p + 190].copy_from_slice(&r[..34]);
    let t = 17 * 2048;
    img[t] = 255;
    img[t + 1..t + 6].copy_from_slice(b"CD001");
    img[t + 6] = 1;
    put_dir(&mut img, ROOT, root);
    img
}

fn put_dir(img: &mut [u8], lba: u32, recs: &[Vec<u8>]) {
    let mut o = lba as usize * 2048;
    for r in recs {
        img[o..o + r.len()].copy_from_slice(r);
        o += r.len();
    }
}

fn open(img: Vec<u8>) -> Iso {
    Iso::open(Arc::new(MemDevice(img))).unwrap()
}

fn read(fs: &Iso, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    fs.open(path).unwrap().read_to_end(&mut out).unwrap();
    out
}

fn paths(fs: &Iso) -> Vec<&str> {
    fs.entries().iter().map(|e| e.path.as_str()).collect()
}

#[test]
fn versions_flags_interleave() {
    let mut root = dot(ROOT, &[]);
    root.push(rec(b"A.TXT;1", 30, 3, 0x04, &[])); // associated
    root.push(rec(b"A.TXT;1", 31, 3, 0x01, &[])); // hidden
    root.push(rec(b"B.TXT;2", 32, 2, 0, &[]));
    root.push(rec(b"B.TXT;1", 33, 2, 0, &[]));
    root.push(rec(b"NOEXT.;1", 34, 1, 0, &[]));
    let mut il = rec(b"IL.BIN;1", 40, 4096, 0, &[]);
    il[26] = 1; // file unit size
    il[27] = 1; // interleave gap
    root.push(il);
    let mut img = image(64, &root);
    for (lba, b) in [(30, b'a'), (31, b'h'), (32, b'2'), (33, b'1'), (34, b'n')] {
        img[lba * 2048..lba * 2048 + 3].fill(b);
    }
    img[40 * 2048..41 * 2048].fill(0x40);
    img[41 * 2048..42 * 2048].fill(0xEE);
    img[42 * 2048..43 * 2048].fill(0x42);
    let fs = open(img);
    assert_eq!(
        paths(&fs),
        ["A.TXT", "A.TXT:associated", "B.TXT", "IL.BIN", "NOEXT"]
    );
    assert_eq!(read(&fs, "A.TXT"), b"hhh");
    assert_eq!(read(&fs, "A.TXT:associated"), b"aaa");
    assert_eq!(read(&fs, "B.TXT"), b"22");
    let il = read(&fs, "IL.BIN");
    assert!(il[..2048].iter().all(|&b| b == 0x40));
    assert!(il[2048..].iter().all(|&b| b == 0x42));
    let e = &fs.entries()[0];
    assert_eq!(e.mtime, Some(1_614_834_366));
    assert_eq!(e.inode.as_deref(), Some("31"));
    assert_eq!(fs.data_offset("B.TXT"), Some(32 * 2048));
    assert_eq!(fs.allocated("IL.BIN"), Some(4096));
}

/// Device of 10 GiB, only a few sectors set (rest zeros).
struct Sparse {
    head: Vec<u8>,
    marks: Vec<(u64, u8)>,
}

impl BlockDevice for Sparse {
    fn size(&self) -> u64 {
        10 << 30
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.size() {
            return Ok(0);
        }
        let n = buf.len().min((self.size() - offset) as usize);
        for (i, b) in buf[..n].iter_mut().enumerate() {
            let p = offset + i as u64;
            *b = match usize::try_from(p).ok().and_then(|p| self.head.get(p)) {
                Some(&x) => x,
                None => self
                    .marks
                    .iter()
                    .find(|(m, _)| p >= *m && p < m + 2048)
                    .map_or(0, |m| m.1),
            };
        }
        Ok(n)
    }
}

#[test]
fn multi_extent_over_4gib() {
    let first = 0xFFFF_F800u32; // 4 GiB − 2048
    let second_lba = 100 + first / 2048;
    let mut root = dot(ROOT, &[]);
    root.push(rec(b"HUGE.BIN;1", 100, first, 0x80, &[]));
    root.push(rec(b"HUGE.BIN;1", second_lba, 4096, 0, &[]));
    root.push(rec(b"AFTER.TXT;1", 50, 0, 0, &[]));
    let dev = Sparse {
        head: image(64, &root),
        marks: vec![(100 * 2048, 0x11), (second_lba as u64 * 2048, 0x22)],
    };
    let fs = Iso::open(Arc::new(dev)).unwrap();
    assert_eq!(paths(&fs), ["AFTER.TXT", "HUGE.BIN"]);
    let e = &fs.entries()[1];
    assert_eq!(e.size, first as u64 + 4096);
    assert_eq!(fs.data_offset("HUGE.BIN"), Some(100 * 2048));
    let mut r = fs.open("HUGE.BIN").unwrap();
    let mut b = [0u8; 4];
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, [0x11; 4]);
    r.seek(SeekFrom::Start(first as u64 - 2)).unwrap();
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, [0, 0, 0x22, 0x22]);
    r.seek(SeekFrom::End(-1)).unwrap();
    assert_eq!(r.read(&mut b).unwrap(), 1);
    assert_eq!(r.read(&mut b).unwrap(), 0);
}

fn su(sig: &[u8; 2], data: &[u8]) -> Vec<u8> {
    let mut v = vec![sig[0], sig[1], (4 + data.len()) as u8, 1];
    v.extend_from_slice(data);
    v
}

fn sp() -> Vec<u8> {
    su(b"SP", &[0xBE, 0xEF, 0])
}

fn px(mode: u32) -> Vec<u8> {
    let mut d = vec![0u8; 32];
    both32(&mut d, 0, mode);
    su(b"PX", &d)
}

#[test]
fn rock_ridge_with_continuation() {
    // NM in two parts, the second together with TF (long) in a continuation area at sector 45.
    let mut ce = vec![0u8; 24];
    both32(&mut ce, 0, 45);
    both32(&mut ce, 8, 100);
    let mut area = su(b"NM", &[0, b'-', b'z', b'w', b'e', b'i']);
    let mut tf = vec![0x80 | 0x02];
    tf.extend_from_slice(b"2021030405060600\0");
    area.extend(su(b"TF", &tf));
    area.extend(su(b"ST", &[]));
    both32(&mut ce, 16, area.len() as u32);
    let mut s = px(0o100644);
    s.extend(su(b"NM", &[1, b'l', b'a', b'n', b'g']));
    s.extend(su(b"CE", &ce));
    let mut link = px(0o120777);
    link.extend(su(b"SL", &[0, 0, 4, b'x']));
    let mut dev = px(0o020644);
    dev.extend(su(b"NM", &[0, b'd', b'e', b'v']));
    let mut root = dot(ROOT, &sp());
    root.push(rec(b"LANG.TXT;1", 30, 5, 0, &s));
    root.push(rec(b"LINK.;1", 0, 0, 0, &link));
    root.push(rec(b"DEV.;1", 0, 0, 0, &dev));
    // Subdirectory via CL that points to the root (cycle), and a relocated dir (RE)
    let mut cl = vec![0u8; 8];
    both32(&mut cl, 0, ROOT);
    let mut clsu = su(b"CL", &cl);
    clsu.extend(su(b"NM", &[0, b'c', b'y', b'c']));
    root.push(rec(b"CYC;1", 0, 0, 0, &clsu));
    root.push(rec(b"MOVED", 21, 2048, 2, &su(b"RE", &[])));
    let mut img = image(64, &root);
    put_dir(&mut img, 21, &dot(21, &[]));
    img[30 * 2048..30 * 2048 + 5].copy_from_slice(b"hallo");
    img[45 * 2048 + 100..45 * 2048 + 100 + area.len()].copy_from_slice(&area);
    let fs = open(img);
    assert_eq!(paths(&fs), ["lang-zwei"]);
    let e = &fs.entries()[0];
    assert_eq!(e.mtime, Some(1_614_834_366));
    assert_eq!(read(&fs, "lang-zwei"), b"hallo");
}

/// Session from sector `start`: volume descriptors, root (with one file) at `root`.
fn put_session(img: &mut [u8], start: usize, root: u32, name: &[u8], vss: u32) {
    let recs = [
        rec(&[0], root, 2048, 2, &[]),
        rec(&[1], root, 2048, 2, &[]),
        rec(name, root + 1, 3, 0, &[]),
    ];
    let one = image(64, &[]);
    let (at, vds) = ((start + 16) * 2048, 16 * 2048..18 * 2048);
    img[at..at + vds.len()].copy_from_slice(&one[vds]);
    both32(img, at + 80, vss);
    img[at + 156..at + 190].copy_from_slice(&rec(&[0], root, 2048, 2, &[])[..34]);
    put_dir(img, root, &recs);
}

/// Sector 16 is a copy of the newest session, which itself lies too far behind the first one
/// to be found: it still is the main tree.
#[test]
fn newest_session_known_only_from_the_copy() {
    let far = 20_600u32;
    let mut img = vec![0u8; (far as usize + 64) * 2048];
    put_session(&mut img, 32, 52, b"OLD.TXT;1", 40);
    put_session(&mut img, 0, far, b"NEW.TXT;1", far + 2);
    let fs = open(img);
    assert_eq!(paths(&fs), ["NEW.TXT", "[deleted]/session-1/OLD.TXT"]);
}

/// Reads fail in `bad` (sectors).
struct Bad(Vec<u8>, std::ops::Range<u64>);

impl BlockDevice for Bad {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (self.size().saturating_sub(offset) as usize).min(buf.len());
        if offset < self.1.end * SECTOR && offset + n as u64 > self.1.start * SECTOR {
            return Err(std::io::Error::other("I/O error (test)"));
        }
        let at = offset as usize;
        buf[..n].copy_from_slice(&self.0[at..at + n]);
        Ok(n)
    }
}

#[test]
fn unreadable_gap_does_not_hide_a_session() {
    let mut img = vec![0u8; 1000 * 2048];
    put_session(&mut img, 0, 20, b"OLD.TXT;1", 40);
    put_session(&mut img, 500, 520, b"NEW.TXT;1", 540);
    let fs = Iso::open(Arc::new(Bad(img.clone(), 60..500))).unwrap();
    assert_eq!(paths(&fs), ["NEW.TXT", "[deleted]/session-1/OLD.TXT"]);
    // Behind the last session: a further one may be missing.
    let fs = Iso::open(Arc::new(Bad(img, 700..701))).unwrap();
    assert_eq!(fs.entries().len(), 2);
    assert_eq!(
        fs.warnings(),
        [
            "ISO 9660: 16 sectors not readable while searching for later sessions, one may be missing"
        ]
    );
}

#[test]
fn damaged_primary_descriptor_falls_back_to_joliet() {
    let mut img = vec![0u8; 64 * 2048];
    put_session(&mut img, 0, 20, b"\0n\0e\0w", 64);
    // The descriptor becomes the Joliet one in sector 17, the terminator moves on.
    img.copy_within(17 * 2048..18 * 2048, 18 * 2048);
    img.copy_within(16 * 2048..17 * 2048, 17 * 2048);
    img[17 * 2048] = 2;
    img[17 * 2048 + 88..17 * 2048 + 91].copy_from_slice(b"%/E");
    img[16 * 2048..17 * 2048].fill(0);
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    let fs = probe(&dev, &img).unwrap().unwrap();
    assert_eq!(fs.entries().len(), 1);
    assert_eq!(fs.entries()[0].path, "new");
    assert_eq!(
        fs.warnings(),
        ["ISO 9660: primary volume descriptor damaged, only the Joliet directory tree is shown"]
    );
}

#[test]
fn directory_pointing_to_itself() {
    let mut root = dot(ROOT, &[]);
    root.push(rec(b"SELF", ROOT, 2048, 2, &[]));
    root.push(rec(b"BIG", 22, 0x7FFF_FFFF, 2, &[]));
    root.push(rec(b"F.TXT;1", 30, 1, 0, &[]));
    let fs = open(image(64, &root));
    assert_eq!(paths(&fs), ["F.TXT"]);
}

#[test]
fn hostile_input_never_panics() {
    let mut root = dot(ROOT, &sp());
    root.push(rec(b"A.TXT;1", 30, 3, 0, &px(0o100644)));
    root.push(rec(b"SUB", 21, 2048, 2, &[]));
    let mut img = image(48, &root);
    let mut sub = dot(21, &[]);
    sub.push(rec(b"B.TXT;1", 31, 4000, 0x80, &[]));
    sub.push(rec(b"B.TXT;1", 33, 10, 0, &[]));
    put_dir(&mut img, 21, &sub);
    let base = img.clone();
    let check = |img: Vec<u8>| {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let head_len = dev.size().min(crate::fs::HEAD_LEN as u64) as usize;
        let mut head = vec![0u8; head_len];
        let _ = dev.read_exact_at(0, &mut head);
        if let Ok(Some(fs)) = probe(&dev, &head) {
            for e in fs.entries() {
                if let Ok(mut r) = fs.open(&e.path) {
                    let mut b = Vec::new();
                    let _ = r.by_ref().take(1 << 20).read_to_end(&mut b);
                }
                let _ = fs.allocated(&e.path);
            }
        }
    };
    for len in (0..base.len()).step_by(997) {
        check(base[..len].to_vec());
    }
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for _ in 0..3000 {
        let mut img = base.clone();
        for _ in 0..4 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let sector = [16usize, 20, 21][(x % 3) as usize];
            img[sector * 2048 + (x >> 8) as usize % 2048] ^= 1 << ((x >> 40) % 8);
        }
        check(img);
    }
    // Random bytes behind a valid signature
    let mut img: Vec<u8> = (0..48 * 2048u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    img[16 * 2048] = 1;
    img[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
    check(img);
}

#[test]
fn not_iso() {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(vec![0u8; 40_000]));
    assert!(probe(&dev, &[0u8; 40_000]).unwrap().is_none());
    // Signature without PVD: recognised but broken
    let mut img = vec![0u8; 40 * 2048];
    img[16 * 2048] = 255;
    img[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    assert!(matches!(probe(&dev, &img), Err(ImageError::Corrupt { .. })));
}
