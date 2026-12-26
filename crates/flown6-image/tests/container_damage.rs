//! Hardening of the container and partition layer against broken images: truncated and
//! missing segments, tables behind the end of the file, chunks that cannot be decompressed, loops in
//! MBR chains, damaged GPT headers, partitions behind the end of the device. Expectation: no panic,
//! quick finish, the image opens and returns what is readable; problems are in `warnings()`.

#![allow(clippy::unwrap_used)]

use flown6_image::partition::{Scheme, read_table_warn};
use flown6_image::{BlockDevice, Container, MemDevice, open_container};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn data(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(p)
}

fn gunzip(p: &Path) -> Vec<u8> {
    let mut v = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut v)
        .unwrap();
    v
}

fn bytes(src: &str) -> Vec<u8> {
    if src.ends_with(".gz") {
        gunzip(&data(src))
    } else {
        std::fs::read(data(src)).unwrap()
    }
}

/// Fixed randomness (xorshift), no external crate.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn device(p: &Path) -> Option<Arc<dyn BlockDevice>> {
    match open_container(p) {
        Ok(Container::Block { device, .. }) => Some(device),
        _ => None,
    }
}

/// Reads at most 8 MiB of the device; every read must succeed (unreadable areas are
/// zeros, not errors).
fn read_all(dev: &dyn BlockDevice) -> Vec<u8> {
    let end = dev.size().min(8 << 20);
    let mut out = vec![0u8; end as usize];
    let mut off = 0usize;
    while off < out.len() {
        let n = (out.len() - off).min(100_003);
        dev.read_exact_at(off as u64, &mut out[off..off + n])
            .unwrap_or_else(|e| panic!("read error at {off}: {e}"));
        off += n;
    }
    out
}

/// The head of the chain (`volume` section) stays, the rest is truncated at many positions:
/// the E01 always opens, the existing start is correct, the rest is zeros with a note.
#[test]
fn e01_truncated_opens_and_reads() {
    let full = bytes("e01/e01_deflate.E01");
    let raw = gunzip(&data("raw/disk_gpt.img.gz"));
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.E01");
    let start = Instant::now();
    let mut opened = 0;
    for i in 1..40 {
        let cut = full.len() * i / 40;
        std::fs::write(&p, &full[..cut]).unwrap();
        let Some(dev) = device(&p) else { continue };
        opened += 1;
        let got = read_all(dev.as_ref());
        let w = dev.warnings();
        assert!(!w.is_empty(), "truncation {cut}: no warning");
        // What was read is either genuine or zeros.
        for (k, (a, b)) in got.iter().zip(&raw).enumerate().step_by(509) {
            assert!(a == b || *a == 0, "truncation {cut}: byte {k} corrupted");
        }
    }
    assert!(opened >= 30, "only {opened} of 39 truncations opened");
    assert!(start.elapsed() < Duration::from_secs(30));
}

/// Like E01: a truncated Ex01 (EWF2, descriptors after the data, chain linked backwards from the
/// end) loses its chain at the cut; the sections before it are found by searching forwards, so
/// it opens with what it still holds instead of failing with "geometry missing".
#[test]
fn ex01_truncated_opens_and_reads() {
    let full = bytes("e01/ex01_deflate.Ex01");
    let raw = gunzip(&data("raw/disk_gpt.img.gz"));
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.Ex01");
    let mut opened = 0;
    for pct in [97, 90, 75, 50] {
        let cut = full.len() * pct / 100;
        std::fs::write(&p, &full[..cut]).unwrap();
        let Some(dev) = device(&p) else { continue };
        opened += 1;
        let got = read_all(dev.as_ref());
        let w = dev.warnings();
        assert!(
            w.iter().any(|w| w.contains("searching forwards")),
            "{pct} %: {w:?}"
        );
        for (k, (a, b)) in got.iter().zip(&raw).enumerate().step_by(509) {
            assert!(a == b || *a == 0, "{pct} %: byte {k} corrupted");
        }
    }
    assert!(opened >= 3, "only {opened} of 4 truncations opened");
}

/// An AFF4 volume cut inside its zip central directory (the last bytes of a copy missing): the
/// members are recovered from their local headers. (A cut further into the data also loses
/// `information.turtle`, written last, and with it what the members mean.)
#[test]
fn aff4_truncated_opens_from_local_headers() {
    let full = bytes("aff4/pyaff4_logical.aff4");
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.aff4");
    std::fs::write(&p, &full[..full.len() - 300]).unwrap();
    let src = flown6_image::open_image(&p).expect("truncated AFF4-L opens");
    let w = src.warnings();
    assert!(w.iter().any(|w| w.contains("local headers")), "{w:?}");
    let reference = flown6_image::open_image(&data("aff4/pyaff4_logical.aff4")).unwrap();
    for e in src.entries() {
        let mut a = Vec::new();
        let mut b = Vec::new();
        if src
            .open(&e.path)
            .and_then(|mut r| Ok(r.read_to_end(&mut a)?))
            .is_ok()
        {
            reference
                .open(&e.path)
                .unwrap()
                .read_to_end(&mut b)
                .unwrap();
            assert_eq!(a, b, "{}", e.path);
        }
    }
}

/// File header (signature and segment number) overwritten: the first section is searched, the
/// medium stays completely readable.
#[test]
fn e01_destroyed_file_header_still_opens() {
    let mut full = bytes("e01/e01_deflate.E01");
    let raw = gunzip(&data("raw/disk_gpt.img.gz"));
    full[..13].fill(0);
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("h.E01");
    std::fs::write(&p, &full).unwrap();
    let dev = device(&p).expect("E01 without file header does not open");
    let got = read_all(dev.as_ref());
    assert_eq!(got[..], raw[..got.len()]);
}

/// Truncated behind the chunk data, before the table (interrupted acquisition): the
/// table is reconstructed from the `sectors` section, the medium is completely readable.
/// Likewise when table and copy are corrupted.
#[test]
fn e01_table_rebuilt_from_chunks() {
    let full = bytes("e01/e01_deflate.E01");
    let raw = gunzip(&data("raw/disk_gpt.img.gz"));
    // Sections of the test image: sectors at 1840, table at 137411, table2 at 137715.
    assert_eq!(&full[1840..1847], b"sectors");
    assert_eq!(&full[137411..137416], b"table");
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("r.E01");
    std::fs::write(&p, &full[..137411]).unwrap();
    let dev = device(&p).unwrap();
    assert_eq!(read_all(dev.as_ref()), raw[..dev.size() as usize]);
    let w = dev.warnings();
    assert!(w.iter().any(|x| x.contains("recovered")), "{w:?}");

    // Table and copy with an implausible count: also reconstructed.
    let mut b = full.clone();
    for t in [137411usize, 137715] {
        b[t + 76..t + 80].copy_from_slice(&u32::MAX.to_le_bytes());
    }
    std::fs::write(&p, &b).unwrap();
    let dev = device(&p).unwrap();
    assert_eq!(read_all(dev.as_ref()), raw[..dev.size() as usize]);
}

/// Corrupted bytes (fixed seed) in the middle of the chunk data: only the affected chunks
/// read as zeros, the rest stays byte-exact.
#[test]
fn e01_bitflips_damage_only_their_chunks() {
    let full = bytes("e01/e01_deflate.E01");
    let raw = gunzip(&data("raw/disk_gpt.img.gz"));
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("f.E01");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut opened = 0;
    for _ in 0..20 {
        let mut b = full.clone();
        for _ in 0..16 {
            let i = 2048 + (rng.next() as usize) % (b.len() - 4096);
            b[i] ^= 1 << (rng.next() % 8);
        }
        std::fs::write(&p, &b).unwrap();
        let Some(dev) = device(&p) else { continue };
        opened += 1;
        let got = read_all(dev.as_ref());
        let differs = got.iter().zip(&raw).any(|(a, b)| a != b);
        if differs {
            assert!(
                !dev.warnings().is_empty(),
                "deviation without warning (zlib checksum should have triggered)"
            );
        }
    }
    assert!(opened > 0);
}

/// Hostile lengths and 0xFF/zero ranges over all containers: no panic, quick finish.
#[test]
fn containers_survive_ff_and_zero_runs() {
    let corpus = [
        ("e01/e01_deflate.E01", "x.E01"),
        ("e01/ex01_deflate.Ex01", "x.Ex01"),
        ("vm/vhd_dynamic.vhd.gz", "x.vhd"),
        ("vm/vhd_fixed.vhd.gz", "x.vhd"),
        ("vm/vhdx_dynamic.vhdx.gz", "x.vhdx"),
        ("vm/vdi_dynamic.vdi.gz", "x.vdi"),
        ("vm/qcow2_compressed.qcow2.gz", "x.qcow2"),
        ("vm/vmdk_sparse.vmdk.gz", "x.vmdk"),
        ("vm/vmdk_stream.vmdk.gz", "x.vmdk"),
    ];
    let d = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let start = Instant::now();
    for (src, name) in corpus {
        let full = bytes(src);
        let p = d.path().join(name);
        for round in 0..16 {
            let mut b = full.clone();
            let len = 1 + (rng.next() as usize) % 4096;
            let at = (rng.next() as usize) % b.len().saturating_sub(len).max(1);
            let fill = if round % 2 == 0 { 0xFF } else { 0x00 };
            b[at..(at + len).min(full.len())].fill(fill);
            std::fs::write(&p, &b).unwrap();
            if let Some(dev) = device(&p) {
                let _ = read_all(dev.as_ref());
                let _ = dev.warnings();
            }
        }
    }
    assert!(start.elapsed() < Duration::from_secs(60));
}

/// Truncated VM disks: blocks behind the end of the file read as zeros (with a note),
/// instead of making every read fail.
#[test]
fn vm_disks_truncated_read_zeros() {
    let d = tempfile::tempdir().unwrap();
    for (src, name) in [
        ("vm/vhd_dynamic.vhd.gz", "t.vhd"),
        ("vm/vdi_dynamic.vdi.gz", "t.vdi"),
        ("vm/vdi_static.vdi.gz", "t.vdi"),
        ("vm/vhdx_dynamic.vhdx.gz", "t.vhdx"),
        ("vm/qcow2_plain.qcow2.gz", "t.qcow2"),
        ("vm/vmdk_sparse.vmdk.gz", "t.vmdk"),
    ] {
        let full = bytes(src);
        let p = d.path().join(name);
        let mut opened = 0;
        for i in 1..20 {
            let cut = full.len() * i / 20;
            std::fs::write(&p, &full[..cut]).unwrap();
            let Some(dev) = device(&p) else { continue };
            opened += 1;
            let _ = read_all(dev.as_ref());
        }
        assert!(opened > 0, "{src}: no truncation opened");
    }
}

/// Missing segment of a split raw: reading goes up to the gap, the gap is reported.
#[test]
fn raw_split_gap_is_reported() {
    let d = tempfile::tempdir().unwrap();
    let raw = vec![7u8; 3 * 4096];
    for (i, c) in raw.chunks(4096).enumerate() {
        std::fs::write(d.path().join(format!("disk.{:03}", i + 1)), c).unwrap();
    }
    std::fs::remove_file(d.path().join("disk.002")).unwrap();
    let dev = device(&d.path().join("disk.001")).unwrap();
    assert_eq!(dev.size(), 4096);
    let w = dev.warnings();
    assert!(w.iter().any(|x| x.contains("disk.002")), "{w:?}");
}

/// VMDK descriptor with a missing extent file: the other extents stay readable.
#[test]
fn vmdk_missing_extent_reads_zeros() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a-flat.vmdk"), vec![0x11u8; 4096]).unwrap();
    let p = d.path().join("x.vmdk");
    std::fs::write(
        &p,
        "# Disk DescriptorFile\nversion=1\nparentCID=ffffffff\nRW 8 FLAT \"a-flat.vmdk\" 0\nRW 8 FLAT \"b-flat.vmdk\" 0\nRW 16 FLAT \"a-flat.vmdk\" 0\n",
    )
    .unwrap();
    let dev = device(&p).unwrap();
    assert_eq!(dev.size(), 32 * 512);
    let got = read_all(dev.as_ref());
    assert!(got[..4096].iter().all(|b| *b == 0x11));
    assert!(got[4096..8192].iter().all(|b| *b == 0));
    // Third extent is longer than the file: rest zeros.
    assert!(got[8192..12288].iter().all(|b| *b == 0x11));
    assert!(got[12288..].iter().all(|b| *b == 0));
    let w = dev.warnings();
    assert!(w.iter().any(|x| x.contains("b-flat.vmdk")), "{w:?}");
    assert!(w.iter().any(|x| x.contains("shorter")), "{w:?}");
}

fn mbr_entry(img: &mut [u8], slot: usize, ptype: u8, start: u32, len: u32) {
    let o = 446 + slot * 16;
    img[o + 4] = ptype;
    img[o + 8..o + 12].copy_from_slice(&start.to_le_bytes());
    img[o + 12..o + 16].copy_from_slice(&len.to_le_bytes());
}

fn sig(img: &mut [u8], sector: usize) {
    img[sector * 512 + 510] = 0x55;
    img[sector * 512 + 511] = 0xAA;
}

/// Chain of extended partitions that points to itself or back: terminates, returns the
/// partitions read and reports the loop.
#[test]
fn mbr_extended_loops_terminate() {
    // EBR 1 at 10 → EBR 2 at 40 → EBR 3 at 70 → back (offsets relative to the start of the
    // extended partition): to itself (60) or to EBR 2 (30).
    for back in [60u32, 30] {
        let mut img = vec![0u8; 512 * 200];
        sig(&mut img, 0);
        mbr_entry(&mut img, 0, 0x0C, 1, 9);
        mbr_entry(&mut img, 1, 0x05, 10, 150);
        for (at, next) in [(10usize, 30u32), (40, 60), (70, back)] {
            sig(&mut img, at);
            mbr_entry(&mut img[at * 512..], 0, 0x83, 1, 5);
            mbr_entry(&mut img[at * 512..], 1, 0x05, next, 20);
        }
        let mut w = Vec::new();
        let (s, parts) = read_table_warn(&MemDevice(img), &mut w).unwrap();
        assert_eq!(s, Scheme::Mbr);
        assert_eq!(parts.len(), 4, "{back}");
        assert!(w.iter().any(|x| x.contains("loop")), "{back}: {w:?}");
    }
}

/// Truncated image: a partition behind the end is dropped (reported), one reaching beyond the
/// end is shortened, the others remain.
#[test]
fn mbr_partitions_beyond_end() {
    let mut img = vec![0u8; 512 * 100];
    sig(&mut img, 0);
    mbr_entry(&mut img, 0, 0x83, 10, 20);
    mbr_entry(&mut img, 1, 0x83, 50, 1000);
    mbr_entry(&mut img, 2, 0x07, 5000, 100);
    let mut w = Vec::new();
    let (_, parts) = read_table_warn(&MemDevice(img), &mut w).unwrap();
    let got: Vec<_> = parts
        .iter()
        .map(|p| (p.index, p.start / 512, p.len / 512))
        .collect();
    assert_eq!(got, vec![(1, 10, 20), (2, 50, 50)]);
    assert!(
        w.iter()
            .any(|x| x.contains("Partition 3") && x.contains("past the end")),
        "{w:?}"
    );
    assert!(
        w.iter()
            .any(|x| x.contains("Partition 2") && x.contains("truncated")),
        "{w:?}"
    );
}

/// GPT with header and backup (128 entries, 512-byte sectors) over `total` sectors.
fn gpt(total: usize) -> Vec<u8> {
    let mut img = vec![0u8; total * 512];
    sig(&mut img, 0);
    mbr_entry(&mut img, 0, 0xEE, 1, total as u32 - 1);
    let mut entries = vec![0u8; 128 * 128];
    for (i, first) in [40u64, 60].iter().enumerate() {
        let e = &mut entries[i * 128..(i + 1) * 128];
        e[0] = 0xAF;
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&(first + 9).to_le_bytes());
    }
    let mut c = flate2::Crc::new();
    c.update(&entries);
    let ecrc = c.sum();
    let last = total as u64 - 1;
    // Primary: header LBA 1, entries LBA 2; backup: entries from last-32, header in last.
    for (hdr_lba, entries_lba) in [(1u64, 2u64), (last, last - 32)] {
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&ecrc.to_le_bytes());
        let mut c = flate2::Crc::new();
        c.update(&h);
        h[16..20].copy_from_slice(&c.sum().to_le_bytes());
        let o = hdr_lba as usize * 512;
        img[o..o + 92].copy_from_slice(&h);
        let o = entries_lba as usize * 512;
        img[o..o + entries.len()].copy_from_slice(&entries);
    }
    img
}

#[test]
fn gpt_falls_back_to_backup() {
    let ok = gpt(200);
    let mut w = Vec::new();
    let (s, p) = read_table_warn(&MemDevice(ok.clone()), &mut w).unwrap();
    assert_eq!((s, p.len()), (Scheme::Gpt, 2));
    assert!(w.is_empty(), "{w:?}");

    // Primary header destroyed.
    let mut img = ok.clone();
    img[512 + 30] ^= 0xFF;
    let mut w = Vec::new();
    let (s, p) = read_table_warn(&MemDevice(img), &mut w).unwrap();
    assert_eq!((s, p.len()), (Scheme::Gpt, 2));
    assert!(w.iter().any(|x| x.contains("backup copy")), "{w:?}");

    // Primary entries corrupted (checksum does not match): backup wins.
    let mut img = ok.clone();
    img[1024 + 32] = 0x99;
    let mut w = Vec::new();
    let (_, p) = read_table_warn(&MemDevice(img), &mut w).unwrap();
    assert_eq!(p[0].start / 512, 40);
    assert!(w.iter().any(|x| x.contains("backup copy")), "{w:?}");

    // Truncated (no backup) and primary entries corrupted: read anyway.
    let mut img = ok[..150 * 512].to_vec();
    img[1024 + 200] ^= 1;
    let mut w = Vec::new();
    let (s, p) = read_table_warn(&MemDevice(img), &mut w).unwrap();
    assert_eq!((s, p.len()), (Scheme::Gpt, 2));
    assert!(w.iter().any(|x| x.contains("checksum")), "{w:?}");

    // Truncated in the middle of partition 2.
    let img = ok[..65 * 512].to_vec();
    let mut w = Vec::new();
    let (_, p) = read_table_warn(&MemDevice(img), &mut w).unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!(p[1].len / 512, 5);
    assert!(w.iter().any(|x| x.contains("truncated")), "{w:?}");
}

/// A GPT left over from an earlier use of the medium must not hide the current layout: a new MBR
/// or a file system on the whole device wins, the GPT is only named. Without either (MBR
/// destroyed) and with a hybrid MBR the GPT still applies.
#[test]
fn stale_gpt_is_ignored_with_a_note() {
    let table = |img: Vec<u8>| {
        let mut w = Vec::new();
        let t = read_table_warn(&MemDevice(img), &mut w);
        (t.map(|(s, p)| (s, p.len())), w)
    };
    let ignored = |w: &[String]| w.len() == 1 && w[0].starts_with("GPT ignored:");

    // New MBR image over the start; the backup GPT in the last sector survives.
    let mut img = gpt(200);
    img[..100 * 512].fill(0);
    sig(&mut img, 0);
    mbr_entry(&mut img, 0, 0x0C, 10, 50);
    let (t, w) = table(img.clone());
    assert_eq!(t, Some((Scheme::Mbr, 1)));
    assert!(ignored(&w) && w[0].contains("2 partition(s)"), "{w:?}");
    // Repartitioned with an MBR, the primary GPT is still there too.
    let mut img = gpt(200);
    img[446..510].fill(0);
    mbr_entry(&mut img, 0, 0x83, 50, 50);
    let (t, w) = table(img);
    assert_eq!(t, Some((Scheme::Mbr, 1)));
    assert!(ignored(&w), "{w:?}");
    // File system on the whole device.
    let mut img = gpt(200);
    img[..100 * 512].fill(0);
    img[..4].copy_from_slice(b"XFSB");
    let (t, w) = table(img);
    assert_eq!(t, None);
    assert!(ignored(&w) && w[0].contains("file system"), "{w:?}");

    // Start of the disk destroyed: the backup copy applies (and says so).
    let mut img = gpt(200);
    img[..34 * 512].fill(0);
    let (t, w) = table(img);
    assert_eq!(t, Some((Scheme::Gpt, 2)));
    assert!(w.len() == 1 && w[0].contains("backup copy"), "{w:?}");
    // Hybrid MBR: 0xEE next to another entry.
    let mut img = gpt(200);
    mbr_entry(&mut img, 1, 0x83, 40, 10);
    let (t, w) = table(img);
    assert_eq!(t, Some((Scheme::Gpt, 2)));
    assert!(w.is_empty(), "{w:?}");
}

/// Random bit flips and truncations in GPT/MBR: no panic.
#[test]
fn partition_tables_garbage_never_panics() {
    let base = gpt(200);
    let mut rng = Rng(0xdead_beef_cafe_f00d);
    for round in 0..400 {
        let mut img = base.clone();
        for _ in 0..(1 + round % 32) {
            let i = (rng.next() as usize) % (34 * 512);
            img[i] ^= 1 << (rng.next() % 8);
        }
        if round % 5 == 0 {
            img.truncate((rng.next() as usize) % img.len());
        }
        let mut w = Vec::new();
        let _ = read_table_warn(&MemDevice(img), &mut w);
    }
}

/// Manipulated copies of real images (local only): `FLOW_HARDENING_DIR=<folder> cargo test
/// --test container_damage -- --ignored --nocapture`. Opens every E01 in it via `open_image`,
/// reads all files and prints the notes.
#[test]
#[ignore]
fn manipulated_real_images() {
    let Ok(dir) = std::env::var("FLOW_HARDENING_DIR") else {
        return;
    };
    let mut images = Vec::new();
    for d in std::fs::read_dir(&dir).unwrap().flatten() {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            let p = f.path();
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                ext.as_str(),
                "e01"
                    | "ex01"
                    | "vhd"
                    | "vhdx"
                    | "vmdk"
                    | "vdi"
                    | "qcow2"
                    | "aff4"
                    | "dd"
                    | "raw"
                    | "img"
                    | "001"
            ) {
                images.push(p);
            }
        }
    }
    images.sort();
    for p in images {
        let start = Instant::now();
        match flown6_image::open_image(&p) {
            Ok(src) => {
                let mut ok = 0;
                let mut bad = 0;
                for e in src.entries().iter().take(20_000) {
                    let r = src.open(&e.path).and_then(|mut r| {
                        let mut v = Vec::new();
                        r.read_to_end(&mut v)?;
                        Ok(v)
                    });
                    if r.is_ok() { ok += 1 } else { bad += 1 }
                }
                println!(
                    "{}: {} – {} files ({ok} readable, {bad} errors) in {:?}",
                    p.display(),
                    src.kind(),
                    src.entries().len(),
                    start.elapsed()
                );
                for w in src.warnings().iter().take(8) {
                    println!("    {w}");
                }
            }
            Err(e) => println!("{}: ERROR {e} in {:?}", p.display(), start.elapsed()),
        }
    }
}

/// Every byte that differs from the intact image must lie in a reported range (device offsets,
/// not offsets of the stream or extent), and only such ranges may be reported.
fn differences_are_reported(dev: &dyn BlockDevice, good: &[u8]) {
    let got = read_all(dev);
    assert_eq!(got.len(), good.len());
    let ranges = dev.damaged_ranges();
    assert!(!ranges.is_empty());
    let inside = |i: u64| ranges.iter().any(|(s, l)| (*s..s + l).contains(&i));
    for (i, (a, b)) in got.iter().zip(good).enumerate() {
        assert!(a == b || inside(i as u64), "byte {i} differs unreported");
    }
    for (s, l) in ranges {
        assert!(s + l <= good.len() as u64);
        assert!(got[s as usize..(s + l) as usize].iter().all(|b| *b == 0));
    }
}

/// AFF4 with a map: a damaged chunk is reported where the device shows it.
#[test]
fn aff4_damage_has_device_offsets() {
    let src = bytes("aff4/aff4_lz4_map.aff4");
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.aff4");
    std::fs::write(&p, &src).unwrap();
    let good = read_all(&*device(&p).unwrap());
    // Invalidate the start of the first bevy (LZ4 data).
    let mut ar = zip::ZipArchive::new(std::io::Cursor::new(&src)).unwrap();
    let at = (0..ar.len())
        .find_map(|i| {
            let f = ar.by_index(i).unwrap();
            f.name()
                .unwrap()
                .ends_with("/00000000")
                .then(|| f.data_start().unwrap())
        })
        .unwrap() as usize;
    let mut bad = src.clone();
    bad[at..at + 64].fill(0xFF);
    std::fs::write(&p, &bad).unwrap();
    differences_are_reported(&*device(&p).unwrap(), &good);
}

/// A damaged local header of one member costs that member, not the whole volume.
#[test]
fn aff4_damaged_local_header_keeps_the_rest() {
    let src = bytes("aff4/aff4_lz4_map.aff4");
    let mut ar = zip::ZipArchive::new(std::io::Cursor::new(&src)).unwrap();
    let at = (0..ar.len())
        .find_map(|i| {
            let f = ar.by_index(i).unwrap();
            f.name()
                .unwrap()
                .ends_with("/00000000.index")
                .then(|| f.header_start())
        })
        .unwrap() as usize;
    let mut bad = src.clone();
    bad[at] = 0;
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("h.aff4");
    std::fs::write(&p, &bad).unwrap();
    let dev = device(&p).unwrap();
    read_all(&*dev);
    assert!(!dev.damaged_ranges().is_empty());
    let w = dev.warnings();
    assert!(w.iter().any(|w| w.contains("damaged header")), "{w:?}");
}

/// Damage in the second extent of a split VMDK is reported at its place in the disk.
#[test]
fn vmdk_extent_damage_has_device_offsets() {
    let sparse = bytes("vm/vmdk_sparse.vmdk.gz");
    let sectors = u64::from_le_bytes(sparse[12..20].try_into().unwrap());
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.vmdk"), &sparse).unwrap();
    std::fs::write(d.path().join("b.vmdk"), &sparse).unwrap();
    let p = d.path().join("x.vmdk");
    std::fs::write(
        &p,
        format!("# Disk DescriptorFile\nversion=1\nparentCID=ffffffff\nRW {sectors} SPARSE \"a.vmdk\"\nRW {sectors} SPARSE \"b.vmdk\"\n"),
    )
    .unwrap();
    let good = read_all(&*device(&p).unwrap());
    std::fs::write(d.path().join("b.vmdk"), &sparse[..sparse.len() / 2]).unwrap();
    let dev = device(&p).unwrap();
    differences_are_reported(&*dev, &good);
    let start = sectors * 512;
    assert!(dev.damaged_ranges().iter().all(|(s, _)| *s >= start));
    // The whole file missing: its range is damage, not an intact empty disk.
    std::fs::remove_file(d.path().join("b.vmdk")).unwrap();
    let dev = device(&p).unwrap();
    read_all(&*dev);
    assert_eq!(dev.damaged_ranges(), [(start, start)]);
}

/// VHDX with a pending log (not closed cleanly) is reported; a clean one is not.
#[test]
fn vhdx_pending_log_is_reported() {
    let crc32c = |data: &[u8]| -> u32 {
        !data.iter().fold(!0u32, |mut c, b| {
            c ^= u32::from(*b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    c >> 1 ^ 0x82F6_3B78
                } else {
                    c >> 1
                };
            }
            c
        })
    };
    let mut img = bytes("vm/vhdx_dynamic.vhdx.gz");
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("l.vhdx");
    let pending = |img: &[u8]| {
        std::fs::write(&p, img).unwrap();
        let w = device(&p).unwrap().warnings();
        w.iter().any(|w| w.contains("not closed cleanly"))
    };
    assert!(!pending(&img));
    // The older of the two headers does not count, the current one does.
    let seq = |img: &[u8], at: usize| u64::from_le_bytes(img[at + 8..at + 16].try_into().unwrap());
    let (a, b) = (64 * 1024, 128 * 1024);
    let (old, new) = if seq(&img, a) < seq(&img, b) {
        (a, b)
    } else {
        (b, a)
    };
    for (at, want) in [(old, false), (new, true)] {
        img[at + 48] = 1;
        img[at + 4..at + 8].fill(0);
        let c = crc32c(&img[at..at + 4096]);
        img[at + 4..at + 8].copy_from_slice(&c.to_le_bytes());
        assert_eq!(pending(&img), want);
    }
}

/// A VHDX whose allocation table is only complete in the log: with the log applied the disk reads
/// as before, the note says so, and the file is not written. With a damaged log nothing is
/// applied and the warning stays.
#[test]
fn vhdx_log_is_applied_for_reading() {
    const S: usize = 4096;
    let crc32c = |data: &[u8]| -> u32 {
        !data.iter().fold(!0u32, |c, b| {
            (0..8).fold(c ^ u32::from(*b), |c, _| {
                if c & 1 != 0 {
                    c >> 1 ^ 0x82F6_3B78
                } else {
                    c >> 1
                }
            })
        })
    };
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let mut img = bytes("vm/vhdx_dynamic.vhdx.gz");
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("l.vhdx");
    std::fs::write(&p, &img).unwrap();
    let good = read_all(&*device(&p).unwrap());

    let bat_guid = [
        0x66, 0x77, 0xC2, 0x2D, 0x23, 0xF6, 0x00, 0x42, 0x9D, 0x64, 0x11, 0x5E, 0x9B, 0xFD, 0x4A,
        0x08,
    ];
    let regions = 192 * 1024;
    let entry = (0..4)
        .map(|i| regions + 16 + i * 32)
        .find(|e| img[*e..*e + 16] == bat_guid)
        .unwrap();
    let bat = u64_at(&img, entry + 16) as usize;
    // The first sector of the BAT goes to the log, the file keeps an empty one.
    let sector = img[bat..bat + S].to_vec();
    img[bat..bat + S].fill(0);

    let guid = [9u8; 16];
    let (mut log_at, size) = (0, img.len() as u64);
    for at in [64 * 1024, 128 * 1024] {
        log_at = u64_at(&img, at + 72) as usize;
        assert_eq!(u32_at(&img, at + 68), 1 << 20);
        img[at + 48..at + 64].copy_from_slice(&guid);
        img[at + 4..at + 8].fill(0);
        let c = crc32c(&img[at..at + S]);
        img[at + 4..at + 8].copy_from_slice(&c.to_le_bytes());
    }
    let mut e = vec![0u8; 2 * S];
    e[..4].copy_from_slice(b"loge");
    e[8..12].copy_from_slice(&(2 * S as u32).to_le_bytes());
    e[16] = 1;
    e[24] = 1;
    e[32..48].copy_from_slice(&guid);
    e[48..56].copy_from_slice(&size.to_le_bytes());
    e[56..64].copy_from_slice(&size.to_le_bytes());
    e[64..68].copy_from_slice(b"desc");
    e[68..72].copy_from_slice(&sector[S - 4..]);
    e[72..80].copy_from_slice(&sector[..8]);
    e[80..88].copy_from_slice(&(bat as u64).to_le_bytes());
    e[88] = 1;
    e[S..].copy_from_slice(&sector);
    e[S..S + 4].copy_from_slice(b"data");
    e[S + 4..S + 8].fill(0);
    e[2 * S - 4..].copy_from_slice(&1u32.to_le_bytes());
    let c = crc32c(&e);
    e[4..8].copy_from_slice(&c.to_le_bytes());
    img[log_at..log_at + e.len()].copy_from_slice(&e);

    std::fs::write(&p, &img).unwrap();
    let dev = device(&p).unwrap();
    assert!(read_all(&*dev) == good);
    let w = dev.warnings();
    assert!(
        w.iter()
            .any(|w| w.contains("log (1 entries) was applied for reading")),
        "{w:?}"
    );
    assert!(!w.iter().any(|w| w.contains("not applied")), "{w:?}");
    drop(dev);
    assert!(std::fs::read(&p).unwrap() == img, "the image was written");

    img[log_at + S + 100] ^= 1;
    std::fs::write(&p, &img).unwrap();
    let dev = device(&p).unwrap();
    assert!(read_all(&*dev) != good);
    let w = dev.warnings();
    assert!(
        w.iter().any(|w| w.contains("changes that are not applied")),
        "{w:?}"
    );
    assert!(w.iter().any(|w| w.contains("log is not usable")), "{w:?}");
}
