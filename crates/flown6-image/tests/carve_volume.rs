//! Carving via [`VolumeSource`] (ADR 0028): unallocated space of a real FAT file system,
//! leaves without a file system, opening carved files via their path.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::probe;
use flown6_image::{
    BlockDevice, CarveOptions, ImageError, ImageSource, MemDevice, OpenOptions, VolumeSource,
};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn png(fill: u8, n: usize) -> Vec<u8> {
    fn chunk(v: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        v.extend((data.len() as u32).to_be_bytes());
        v.extend(ty);
        v.extend(data);
        let mut h = crc32fast::Hasher::new();
        h.update(ty);
        h.update(data);
        v.extend(h.finalize().to_be_bytes());
    }
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut v, b"IHDR", &[0, 0, 0, 64, 0, 0, 0, 64, 8, 0, 0, 0, 0]);
    let mut data = vec![0x78, 0x9C];
    data.resize(n, fill);
    chunk(&mut v, b"IDAT", &data);
    chunk(&mut v, b"IEND", &[]);
    v
}

fn open(dev: Vec<u8>, carve: Option<CarveOptions>) -> flown6_image::Result<VolumeSource> {
    let opts = OpenOptions {
        carve,
        ..Default::default()
    };
    VolumeSource::open_opts(
        Arc::new(MemDevice(dev)),
        "raw",
        Vec::new(),
        &opts,
        &mut |_| {},
    )
}

fn read(src: &VolumeSource, path: &str) -> Vec<u8> {
    let mut v = Vec::new();
    src.open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

#[test]
fn carves_free_space_of_a_file_system() {
    let mut img = load("deleted-fat16");
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img.clone()));
    let fs = probe(dev).unwrap().unwrap();
    let free = fs.unallocated().unwrap();
    let block = u64::from(free.block);
    // Avoid the starts of the deleted files found via their directory entries.
    let taken: Vec<u64> = fs
        .entries()
        .iter()
        .filter_map(|e| fs.data_offset(&e.path))
        .collect();
    // Put a complete PNG and a truncated one into the last free area.
    let &(start, len) = free.ranges.iter().max_by_key(|r| r.1).unwrap();
    let whole = png(0x11, 3000);
    let mut cut = png(0x22, 9000);
    cut.truncate(5000);
    let a = start + len - 64 * block;
    let b = a + (whole.len() as u64).div_ceil(block) * block + block;
    assert!(len >= 128 * block && taken.iter().all(|&t| t < a));
    assert!(
        img[a as usize..(a + 64 * block) as usize]
            .iter()
            .all(|&x| x == 0)
    );
    img[a as usize..a as usize + whole.len()].copy_from_slice(&whole);
    img[b as usize..b as usize + cut.len()].copy_from_slice(&cut);
    drop(fs);

    let plain = open(img.clone(), None).unwrap();
    assert!(plain.carving().is_none());
    assert!(plain.entries().iter().all(|e| !e.path.contains("carved")));

    let strict = open(img.clone(), Some(CarveOptions::default())).unwrap();
    let carved: Vec<_> = strict
        .entries()
        .iter()
        .filter(|e| e.path.starts_with("[deleted]/carved"))
        .collect();
    let path = format!("[deleted]/carved/png/f{a:014}-{}.png", whole.len());
    assert_eq!(carved.iter().map(|e| &e.path).collect::<Vec<_>>(), [&path]);
    assert_eq!(carved[0].deleted.as_deref(), Some("carved"));
    assert_eq!(read(&strict, &path), whole);
    assert_eq!(strict.kind(), plain.kind());
    let sum = strict.carving().unwrap();
    assert_eq!(
        (sum.files, sum.fragment_files, sum.fragments),
        (1, 0, false)
    );
    assert_eq!(sum.scanned_bytes, free.bytes());
    // Everything else stays as it is without carving.
    let rest: Vec<_> = strict
        .entries()
        .iter()
        .filter(|e| !e.path.starts_with("[deleted]/carved"))
        .collect();
    assert_eq!(rest, plain.entries().iter().collect::<Vec<_>>());

    let loose = open(
        img,
        Some(CarveOptions {
            fragments: true,
            threads: 1,
            ..Default::default()
        }),
    )
    .unwrap();
    let frags: Vec<_> = loose
        .entries()
        .iter()
        .filter(|e| e.deleted.as_deref() == Some("carved-fragment"))
        .collect();
    assert_eq!(frags.len(), 1, "{frags:?}");
    assert!(
        frags[0]
            .path
            .starts_with(&format!("[deleted]/carved-fragment/png/f{b:014}-"))
    );
    assert!(read(&loose, &frags[0].path).starts_with(&cut));
    assert_eq!(read(&loose, &path), whole);
    assert_eq!(loose.carving().unwrap().fragment_files, 1);

    // A viewer that later opens the image without carving can read the finds via the path.
    assert_eq!(read(&plain, &path), whole);
    assert!(matches!(
        plain.open("[deleted]/carved/png/f99999999999999-10.png"),
        Err(ImageError::NoSuchFile(_))
    ));
    assert!(matches!(
        plain.open("[deleted]/other/png/f00000000000000-10.png"),
        Err(ImageError::NoSuchFile(_))
    ));
}

#[test]
fn image_without_file_system_is_carved_as_a_whole() {
    let mut dev = vec![0u8; 256 * 1024];
    let p = png(0x33, 2000);
    dev[8192..8192 + p.len()].copy_from_slice(&p);
    // Without carving the previous error remains.
    assert!(matches!(
        open(dev.clone(), None),
        Err(ImageError::Unsupported(_))
    ));
    let src = open(dev.clone(), Some(CarveOptions::default())).unwrap();
    assert_eq!(src.kind(), "raw+carved");
    assert_eq!(src.entries().len(), 1);
    assert_eq!(read(&src, &src.entries()[0].path), p);
    // Nothing found: still the error.
    assert!(matches!(
        open(vec![0u8; 256 * 1024], Some(CarveOptions::default())),
        Err(ImageError::Unsupported(_))
    ));
}

#[test]
fn partitions_keep_their_prefix() {
    // MBR with one partition without a file system from sector 64.
    let mut dev = vec![0u8; 512 * 1024];
    let e = 446;
    dev[e + 4] = 0x83;
    dev[e + 8..e + 12].copy_from_slice(&64u32.to_le_bytes());
    dev[e + 12..e + 16].copy_from_slice(&900u32.to_le_bytes());
    dev[510] = 0x55;
    dev[511] = 0xAA;
    let p = png(0x44, 1500);
    let at = 64 * 512 + 4096;
    dev[at..at + p.len()].copy_from_slice(&p);
    let src = open(dev.clone(), Some(CarveOptions::default())).unwrap();
    let path = format!("p1/[deleted]/carved/png/f{:014}-{}.png", 4096, p.len());
    assert_eq!(
        src.entries()
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        [path.as_str()]
    );
    assert_eq!(read(&src, &path), p);
}

#[test]
fn lost_file_system_in_unpartitioned_space() {
    // MBR with one partition (FAT12) at 1 MiB; behind it, without a table entry, a FAT16
    // file system on a MiB boundary (deleted partition) and a PNG in the rest.
    const MIB: usize = 1 << 20;
    let (p1, lost) = (load("deleted-fat12"), load("deleted-fat16"));
    let p1_len = p1.len().div_ceil(MIB) * MIB;
    let lost_at = MIB + p1_len + 3 * MIB;
    let total = lost_at + lost.len().div_ceil(MIB) * MIB + MIB;
    let mut dev = vec![0u8; total];
    let e = 446;
    dev[e + 4] = 0x01;
    dev[e + 8..e + 12].copy_from_slice(&((MIB / 512) as u32).to_le_bytes());
    dev[e + 12..e + 16].copy_from_slice(&((p1_len / 512) as u32).to_le_bytes());
    dev[510] = 0x55;
    dev[511] = 0xAA;
    dev[MIB..MIB + p1.len()].copy_from_slice(&p1);
    dev[lost_at..lost_at + lost.len()].copy_from_slice(&lost);
    let p = png(0x55, 2500);
    let png_at = MIB + p1_len + MIB + 4096;
    dev[png_at..png_at + p.len()].copy_from_slice(&p);

    let prefix = format!("unpartitioned-{}", lost_at / 512);
    let src = open(dev.clone(), None).unwrap();
    assert_eq!(src.kind(), "raw+mbr+unpartitioned+fat12,fat16");
    assert!(src.warnings().is_empty(), "{:?}", src.warnings());
    assert_eq!(
        read(&src, "p1/keep.txt"),
        read(&src, &format!("{prefix}/keep.txt"))
    );
    assert!(
        src.entries()
            .iter()
            .any(|e| e.path.starts_with(&format!("{prefix}/[deleted]/dirent/")))
    );
    assert!(src.entries().iter().all(|e| !e.path.contains("carved")));

    // With carving the rest of the gap is searched.
    let src = open(dev, Some(CarveOptions::default())).unwrap();
    let gap = format!("unpartitioned-{}", (MIB + p1_len) / 512);
    let want = format!(
        "{gap}/[deleted]/carved/png/f{:014}-{}.png",
        MIB + 4096,
        p.len()
    );
    assert!(src.entries().iter().any(|e| e.path == want), "{want}");
    assert_eq!(read(&src, &want), p);
}

#[test]
fn external_ext_journal_is_found_in_another_partition() {
    // MBR: partition 1 = ext4 with an external journal, partition 2 = the journal device.
    const MIB: usize = 1 << 20;
    let (fs, journal) = (load("ext4xj"), load("ext4xj-journal"));
    let (a, b) = (MIB, MIB + fs.len().div_ceil(MIB) * MIB);
    let mk = |with_journal: bool| {
        let mut dev = vec![0u8; b + journal.len().div_ceil(MIB) * MIB];
        for (i, (start, len)) in [(a, fs.len()), (b, journal.len())].into_iter().enumerate() {
            if i == 1 && !with_journal {
                continue;
            }
            let e = 446 + 16 * i;
            dev[e + 4] = 0x83;
            dev[e + 8..e + 12].copy_from_slice(&((start / 512) as u32).to_le_bytes());
            dev[e + 12..e + 16].copy_from_slice(&((len / 512) as u32).to_le_bytes());
        }
        dev[510] = 0x55;
        dev[511] = 0xAA;
        dev[a..a + fs.len()].copy_from_slice(&fs);
        if with_journal {
            dev[b..b + journal.len()].copy_from_slice(&journal);
        }
        dev
    };
    let src = open(mk(true), None).unwrap();
    assert!(src.warnings().is_empty(), "{:?}", src.warnings());
    let deleted: Vec<_> = src
        .entries()
        .iter()
        .filter(|e| e.path.starts_with("p1/[deleted]/journal/"))
        .collect();
    assert!(
        deleted
            .iter()
            .any(|e| e.path.ends_with("gone/big.bin") && e.size > 0),
        "{deleted:?}"
    );
    // Without a journal device: readable, with a note.
    let src = open(mk(false), None).unwrap();
    assert!(
        src.entries()
            .iter()
            .all(|e| !e.path.contains("[deleted]/journal/"))
    );
    assert!(
        src.warnings()
            .iter()
            .any(|w| w.contains("external journal")),
        "{:?}",
        src.warnings()
    );
}
