//! Volume managers (ADR 0026) end to end via `VolumeSource`: LVM2, MD RAID and Windows LDM.
//! LVM2 and MD images are created with the real Linux tools (`tests/data/volmgr/
//! generate.sh`, content in `tests/data/volmgr/README.md`); the LDM disk is built here according
//! to the specification, because no Linux tool writes LDM.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::crypt::Keys;
use flown6_image::{BlockDevice, ImageError, ImageSource, MemDevice, VolumeSource};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

fn load_from(dir: &str, name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(dir)
        .join(format!("{name}.img.gz"));
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(&p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn load(name: &str) -> Vec<u8> {
    load_from("volmgr", name)
}

fn open_keys(img: Vec<u8>, keys: &Keys) -> Result<VolumeSource, ImageError> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
    VolumeSource::open_keys(dev, "raw", vec![], keys)
}

fn open(img: Vec<u8>) -> VolumeSource {
    open_keys(img, &Keys::default()).unwrap()
}

fn read(src: &dyn ImageSource, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    src.open(path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .read_to_end(&mut v)
        .unwrap();
    v
}

fn paths(src: &dyn ImageSource) -> Vec<&str> {
    src.entries().iter().map(|e| e.path.as_str()).collect()
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect()
}

const HELLO: &[u8] = b"Hello, Wombyte!\n";

/// Checks the standard content (hello.txt, big.bin, dir1/dir2/nested.txt) under `prefix`.
fn check_tree(src: &dyn ImageSource, prefix: &str) {
    assert_eq!(read(src, &format!("{prefix}/hello.txt")), HELLO, "{prefix}");
    assert_eq!(read(src, &format!("{prefix}/big.bin")), big(), "{prefix}");
    assert_eq!(
        read(src, &format!("{prefix}/dir1/dir2/nested.txt")),
        b"nested file\n"
    );
}

#[test]
fn lvm_single_pv_all_segment_types() {
    let src = open(load("lvm-single"));
    assert!(src.kind().starts_with("raw+lvm2+"), "{}", src.kind());
    assert!(src.kind().contains("ext4"), "{}", src.kind());
    assert!(src.warnings().is_empty(), "{:?}", src.warnings());
    // root: changed after the snapshot
    assert_eq!(read(&src, "vg0-root/hello.txt"), b"changed\n");
    assert_eq!(read(&src, "vg0-root/new.txt"), b"changed\n");
    assert_eq!(read(&src, "vg0-root/big.bin"), big());
    // old COW snapshot shows the state before the change
    assert_eq!(read(&src, "vg0-snap/hello.txt"), HELLO);
    assert!(!paths(&src).contains(&"vg0-snap/new.txt"));
    // two segments, two stripes on one PV, thin LV
    check_tree(&src, "vg0-data");
    check_tree(&src, "vg0-stripe");
    check_tree(&src, "vg0-thin");
    // deleted LV from an older metadata version in the ring buffer
    let gone: Vec<_> = paths(&src)
        .into_iter()
        .filter(|p| p.starts_with("vg0-gone-deleted-seq") && p.ends_with("/gone.txt"))
        .collect();
    assert_eq!(gone.len(), 1, "{:?}", paths(&src));
    assert_eq!(read(&src, gone[0]), b"deleted lv\n");
    // pool and helper LVs do not appear
    assert!(
        !paths(&src)
            .iter()
            .any(|p| p.contains("pool") || p.contains("_t") || p.contains("snapshot0")),
        "{:?}",
        paths(&src)
    );
}

#[test]
fn lvm_in_mbr_partition() {
    let pv = load("lvm-single");
    let first = 2048usize;
    let mut img = vec![0u8; first * 512 + pv.len()];
    img[446 + 4] = 0x8E;
    img[446 + 8..446 + 12].copy_from_slice(&(first as u32).to_le_bytes());
    img[446 + 12..446 + 16].copy_from_slice(&((pv.len() / 512) as u32).to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;
    img[first * 512..].copy_from_slice(&pv);
    let src = open(img);
    assert!(src.kind().starts_with("raw+mbr+lvm2+"), "{}", src.kind());
    assert_eq!(read(&src, "p1/vg0-snap/hello.txt"), HELLO);
    check_tree(&src, "p1/vg0-stripe");
}

#[test]
fn lvm_raid1_and_mirror_one_pv_each() {
    let a = open(load("lvm-raid1-a"));
    check_tree(&a, "vgr-mir");
    check_tree(&a, "vgr-oldmir");
    let w = a.warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(
        w[0].contains("onb") && w[0].contains("not in this image"),
        "{w:?}"
    );
    let b = open(load("lvm-raid1-b"));
    assert!(b.warnings().is_empty(), "{:?}", b.warnings());
    check_tree(&b, "vgr-mir");
    check_tree(&b, "vgr-oldmir");
    check_tree(&b, "vgr-onb");
}

#[test]
fn luks2_lvm2_ext4_nested() {
    let img = load("luks-lvm");
    assert!(matches!(
        open_keys(img.clone(), &Keys::default()),
        Err(ImageError::Encrypted(_))
    ));
    let keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let src = open_keys(img, &keys).unwrap();
    assert_eq!(src.kind(), "raw+luks2+lvm2+ext4");
    assert_eq!(read(&src, "vgc-root/hello.txt"), HELLO);
    assert_eq!(
        read(&src, "vgc-root/dir1/dir2/nested.txt"),
        b"nested file\n"
    );
    let enc = src.encrypted();
    assert_eq!(enc.len(), 1);
    assert!(enc[0].unlocked);
}

#[test]
fn md_raid1_all_superblock_versions() {
    for (name, fs) in [
        ("md-raid1-090", "fat"),
        ("md-raid1-10", "ext4"),
        ("md-raid1-11", "fat"),
        ("md-raid1-12", "fat"),
        ("md-raid10-n2", "fat"),
    ] {
        let src = open(load(name));
        assert!(
            src.kind().starts_with("raw+md+") && src.kind().contains(fs),
            "{name}: {}",
            src.kind()
        );
        assert!(src.warnings().is_empty(), "{name}: {:?}", src.warnings());
        let prefix = paths(&src)[0].split('/').next().unwrap().to_string();
        match name {
            "md-raid1-090" => assert!(
                prefix.starts_with("md") && prefix[2..].parse::<u32>().is_ok(),
                "{prefix}"
            ),
            "md-raid10-n2" => assert_eq!(prefix, "md-r10"),
            _ => assert_eq!(prefix, "md-data"),
        }
        check_tree(&src, &prefix);
    }
}

#[test]
fn md_raid0_single_member_is_warning() {
    let img = load("md-raid0");
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    let mut head = vec![0u8; 128 * 1024];
    dev.read_exact_at(0, &mut head).unwrap();
    let a = flown6_image::volmgr::assemble(&dev, &head, None, true)
        .unwrap()
        .unwrap();
    assert_eq!(a.scheme, "md");
    assert!(a.volumes.is_empty());
    assert_eq!(a.warnings.len(), 1);
    assert!(
        a.warnings[0].contains("RAID 0") && a.warnings[0].contains("1 missing"),
        "{:?}",
        a.warnings
    );
    // Without a readable volume there is no file system.
    assert!(open_keys(img, &Keys::default()).is_err());
}

// ---------------------------------------------------------------------------------------------
// LDM: disk according to the specification (PRIVHEAD, TOCBLOCK, VMDB, VBLKs; all big endian).

fn vn(v: u64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let skip = b.iter().take_while(|c| **c == 0).count().min(7);
    let mut o = vec![(8 - skip) as u8];
    o.extend_from_slice(&b[skip..]);
    o
}

fn vs(s: &str) -> Vec<u8> {
    let mut o = vec![s.len() as u8];
    o.extend_from_slice(s.as_bytes());
    o
}

fn record(ty: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; 0x18];
    r[0x12] = flags;
    r[0x13] = ty;
    r[0x14..0x18].copy_from_slice(&(body.len() as u32).to_be_bytes());
    r.extend_from_slice(body);
    r
}

fn vol(id: u64, name: &str, size: u64, drive: Option<&str>) -> Vec<u8> {
    let mut b = [vn(id), vs(name), vs("gen"), vs("")].concat();
    b.extend_from_slice(&[0u8; 0x15]);
    b.extend(vn(1));
    b.extend_from_slice(&[0u8; 0x10]);
    b.extend(vn(size));
    b.extend_from_slice(&[0u8; 0x15]);
    if let Some(d) = drive {
        b.extend(vs(d));
    }
    b.extend_from_slice(&[0u8; 8]);
    record(0x51, if drive.is_some() { 0x02 } else { 0 }, &b)
}

fn comp(id: u64, ctype: u8, parts: u64, parent: u64, chunk: u64) -> Vec<u8> {
    let mut b = [vn(id), vs(&format!("Comp{id}")), vs("ACTIVE")].concat();
    b.push(ctype);
    b.extend_from_slice(&[0u8; 4]);
    b.extend(vn(parts));
    b.extend_from_slice(&[0u8; 0x10]);
    b.extend(vn(parent));
    let mut flags = 0;
    if chunk > 0 {
        b.push(0);
        b.extend(vn(chunk));
        b.extend(vn(parts));
        flags = 0x10;
    }
    b.extend_from_slice(&[0u8; 4]);
    record(0x32, flags, &b)
}

/// Partition: start (relative to logical_disk_start), offset in the volume, size (sectors).
fn part(id: u64, start: u64, vol_off: u64, size: u64, parent: u64, disk: u64) -> Vec<u8> {
    let mut b = [vn(id), vs(&format!("Disk{disk}-{id:02}"))].concat();
    b.extend_from_slice(&[0u8; 12]);
    b.extend_from_slice(&start.to_be_bytes());
    b.extend_from_slice(&vol_off.to_be_bytes());
    b.extend(vn(size));
    b.extend(vn(parent));
    b.extend(vn(disk));
    b.extend_from_slice(&[0u8; 4]);
    record(0x33, 0, &b)
}

const OWN_GUID: &str = "0a1b2c3d-4e5f-6071-8293-a4b5c6d7e8f9";

fn disk_rec(id: u64, name: &str, guid: &str) -> Vec<u8> {
    let b = [vn(id), vs(name), vs(guid), vs(""), vec![0u8; 8]].concat();
    record(0x34, 0, &b)
}

/// Disk with MBR partition 0x42 from LBA 63 and the database in the last 2048 sectors.
fn ldm_disk(total: u64, records: &[Vec<u8>]) -> Vec<u8> {
    let mut img = vec![0u8; (total * 512) as usize];
    img[446 + 4] = 0x42;
    img[446 + 8..446 + 12].copy_from_slice(&63u32.to_le_bytes());
    img[446 + 12..446 + 16].copy_from_slice(&((total - 63) as u32).to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;
    let cs = total - 2048;
    let ph = &mut img[6 * 512..7 * 512];
    ph[..8].copy_from_slice(b"PRIVHEAD");
    ph[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
    ph[0x0E..0x10].copy_from_slice(&11u16.to_be_bytes());
    ph[0x30..0x30 + 36].copy_from_slice(OWN_GUID.as_bytes());
    ph[0x11B..0x123].copy_from_slice(&63u64.to_be_bytes());
    ph[0x123..0x12B].copy_from_slice(&(cs - 63).to_be_bytes());
    ph[0x12B..0x133].copy_from_slice(&cs.to_be_bytes());
    ph[0x133..0x13B].copy_from_slice(&2048u64.to_be_bytes());
    let base = (cs * 512) as usize;
    let t = &mut img[base + 512..base + 1024];
    t[..8].copy_from_slice(b"TOCBLOCK");
    t[0x24..0x2A].copy_from_slice(b"config");
    t[0x2E..0x36].copy_from_slice(&17u64.to_be_bytes());
    t[0x36..0x3E].copy_from_slice(&1500u64.to_be_bytes());
    t[0x46..0x49].copy_from_slice(b"log");
    t[0x50..0x58].copy_from_slice(&1517u64.to_be_bytes());
    t[0x58..0x60].copy_from_slice(&224u64.to_be_bytes());
    let vm = base + 17 * 512;
    let mut slot = 4usize;
    for (group, r) in records.iter().enumerate() {
        let payload = &r[16..];
        let n = payload.len().div_ceil(112).max(1);
        for k in 0..n {
            let o = vm + slot * 128;
            let v = &mut img[o..o + 128];
            v[..4].copy_from_slice(b"VBLK");
            v[4..8].copy_from_slice(&(slot as u32).to_be_bytes());
            v[8..12].copy_from_slice(&(group as u32 + 1).to_be_bytes());
            v[12..14].copy_from_slice(&(k as u16).to_be_bytes());
            v[14..16].copy_from_slice(&(n as u16).to_be_bytes());
            let c = &payload[k * 112..((k + 1) * 112).min(payload.len())];
            v[16..16 + c.len()].copy_from_slice(c);
            slot += 1;
        }
    }
    let v = &mut img[vm..vm + 512];
    v[..4].copy_from_slice(b"VMDB");
    v[4..8].copy_from_slice(&(slot as u32).to_be_bytes());
    v[8..12].copy_from_slice(&128u32.to_be_bytes());
    v[12..16].copy_from_slice(&512u32.to_be_bytes());
    v[0x10..0x12].copy_from_slice(&1u16.to_be_bytes());
    v[0x12..0x14].copy_from_slice(&4u16.to_be_bytes());
    v[0x14..0x16].copy_from_slice(&10u16.to_be_bytes());
    img
}

/// Simple volume E: (FAT, 2048 sectors from LDS+1), spanned Volume2 (the same FAT in
/// two halves, second half before the first), spanned Volume3 with a part on Disk2 and
/// striped Volume4 across both disks.
fn ldm_sample() -> (Vec<u8>, Vec<u8>) {
    let fat = load_from("raw", "fat");
    let n = (fat.len() / 512) as u64; // 2048
    let half = n / 2;
    let recs = vec![
        disk_rec(1, "Disk1", OWN_GUID),
        disk_rec(2, "Disk2", "ffeeddcc-bbaa-9988-7766-554433221100"),
        vol(10, "Volume1", n, Some("E:")),
        comp(11, 2, 1, 10, 0),
        part(12, 1, 0, n, 11, 1),
        vol(20, "Volume2", n, None),
        comp(21, 2, 2, 20, 0),
        part(22, 1 + n + half, 0, half, 21, 1),
        part(23, 1 + n, half, half, 21, 1),
        vol(30, "Volume3", 64, None),
        comp(31, 2, 2, 30, 0),
        part(32, 1 + 2 * n, 0, 32, 31, 1),
        part(33, 0, 32, 32, 31, 2),
        vol(40, "Volume4", 64, Some("H:")),
        comp(41, 1, 2, 40, 16),
        part(42, 1 + 2 * n + 32, 0, 32, 41, 1),
        part(43, 32, 0, 32, 41, 2),
    ];
    let total = 63 + 1 + 2 * n + 64 + 2048 + 16;
    let mut img = ldm_disk(total, &recs);
    let lds = 63usize * 512;
    let fat_at = |s: u64| lds + s as usize * 512;
    img[fat_at(1)..fat_at(1) + fat.len()].copy_from_slice(&fat);
    let h = half as usize * 512;
    // Volume2: half 1 (volume offset 0) at 1+n+half, half 2 at 1+n
    img[fat_at(1 + n + half)..fat_at(1 + n + half) + h].copy_from_slice(&fat[..h]);
    img[fat_at(1 + n)..fat_at(1 + n) + h].copy_from_slice(&fat[h..]);
    (img, fat)
}

#[test]
fn ldm_simple_spanned_and_missing_disks() {
    let (img, fat) = ldm_sample();
    let plain = open(fat);
    let src = open(img);
    assert_eq!(src.kind(), "raw+ldm+fat12");
    let mut p: Vec<_> = paths(&src)
        .into_iter()
        .map(|p| p.split('/').next().unwrap())
        .collect();
    p.dedup();
    assert_eq!(p, vec!["E", "Volume2"]);
    for e in plain.entries() {
        let want = read(&plain, &e.path);
        assert_eq!(read(&src, &format!("E/{}", e.path)), want, "{}", e.path);
        assert_eq!(
            read(&src, &format!("Volume2/{}", e.path)),
            want,
            "{}",
            e.path
        );
    }
    let w = src.warnings();
    assert_eq!(w.len(), 2, "{w:?}");
    assert!(
        w[0].contains("Volume3") && w[0].contains("spanned") && w[0].contains("Disk2"),
        "{w:?}"
    );
    assert!(
        w[1].contains("Volume4") && w[1].contains("striped"),
        "{w:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Fuzz: truncated and bit-flipped images must never lead to a panic or hang.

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
    let keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let Ok(src) = open_keys(img, &keys) else {
        return;
    };
    let mut buf = vec![0u8; 65536];
    for e in src.entries().iter().take(200) {
        if let Ok(mut r) = src.open(&e.path) {
            let mut budget = 1usize << 20;
            while budget > 0 {
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => budget = budget.saturating_sub(n),
                }
            }
        }
    }
}

/// `regions`: byte ranges with metadata in which bits are flipped.
fn fuzz(name: &'static str, img: Vec<u8>, regions: Vec<(usize, usize)>, iterations: usize) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ img.len() as u64);
        for frac in [0usize, 1, 3, 10, 30, 60, 90, 99] {
            exercise(img[..img.len() * frac / 100].to_vec());
        }
        for _ in 0..iterations {
            let mut m = img.clone();
            for _ in 0..1 + rng.next() % 8 {
                let (a, b) = regions[(rng.next() % regions.len() as u64) as usize];
                let i = a + (rng.next() as usize) % (b - a).max(1);
                if let Some(x) = m.get_mut(i) {
                    *x ^= 1 << (rng.next() % 8);
                }
            }
            exercise(m);
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("{name}: fuzz run hangs or crashed"));
}

fn iters() -> usize {
    std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150)
}

#[test]
fn fuzz_lvm() {
    // Label, metadata area (header + texts) and the thin metadata at the start of the PV.
    let img = load("lvm-single");
    let n = img.len();
    fuzz(
        "lvm",
        img,
        vec![(0, 4096), (4096, 4096 + 40_000), (0, n)],
        iters(),
    );
}

#[test]
fn fuzz_md() {
    let img = load("md-raid1-12");
    fuzz("md", img, vec![(4096, 4096 + 512)], iters());
    let img = load("md-raid1-090");
    let at = (img.len() & !65535) - 65536;
    fuzz("md090", img, vec![(at, at + 4096)], iters());
}

#[test]
fn fuzz_ldm() {
    let (img, _) = ldm_sample();
    let db = img.len() - 2048 * 512;
    fuzz(
        "ldm",
        img,
        vec![
            (6 * 512, 7 * 512),
            (db, db + 2048),
            (db + 17 * 512, db + 22 * 512),
        ],
        iters(),
    );
}
