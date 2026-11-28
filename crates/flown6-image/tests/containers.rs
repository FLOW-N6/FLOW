//! Integration tests of the container layer against the test data in `tests/data/`
//! (generation: `tests/data/generate.sh`, description: `tests/data/README.md`).
//!
//! Main check: container → bytes must match the raw source image byte for byte.

#![allow(clippy::unwrap_used)]

use flown6_image::{BlockDevice, Container, ImageError, ImageSource, open_container, open_image};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

fn raw_gpt() -> Vec<u8> {
    gunzip(&data("raw/disk_gpt.img.gz"))
}

/// Reads the whole device in odd-sized pieces (checks chunk boundaries).
fn read_dev(dev: &dyn BlockDevice) -> std::io::Result<Vec<u8>> {
    let mut out = vec![0u8; dev.size() as usize];
    let mut off = 0usize;
    while off < out.len() {
        let end = (off + 7777).min(out.len());
        dev.read_exact_at(off as u64, &mut out[off..end])?;
        off = end;
    }
    Ok(out)
}

fn block(path: &Path) -> (Arc<dyn BlockDevice>, String, Vec<PathBuf>) {
    match open_container(path) {
        Ok(Container::Block {
            device,
            kind,
            files,
        }) => (device, kind, files),
        Ok(Container::Files(s)) => panic!(
            "{}: file container {} instead of block device",
            path.display(),
            s.kind()
        ),
        Err(e) => panic!("{}: {e}", path.display()),
    }
}

fn files(path: &Path) -> Box<dyn ImageSource> {
    match open_container(path) {
        Ok(Container::Files(s)) => s,
        Ok(Container::Block { kind, .. }) => {
            panic!("{}: block device {kind} instead of files", path.display())
        }
        Err(e) => panic!("{}: {e}", path.display()),
    }
}

/// Checks that the device starts with `raw` and contains only zeros after it.
fn assert_bytes(path: &Path, kind: &str, raw: &[u8], exact: bool) {
    let (dev, k, _) = block(path);
    assert_eq!(k, kind, "{}", path.display());
    let got = read_dev(dev.as_ref()).unwrap();
    if exact {
        assert_eq!(got.len(), raw.len(), "{}: size", path.display());
    }
    assert!(got.len() >= raw.len(), "{}: zu klein", path.display());
    assert!(
        got[..raw.len()] == raw[..],
        "{}: bytes differ",
        path.display()
    );
    assert!(
        got[raw.len()..].iter().all(|b| *b == 0),
        "{}: rest not empty",
        path.display()
    );
    // Reading past the end returns 0 bytes.
    let mut b = [0u8; 16];
    assert_eq!(dev.read_at(dev.size(), &mut b).unwrap(), 0);
}

/// Unpacks `name.gz` (or copies `name`) to `dir/target`.
fn stage(dir: &Path, src: &str, target: &str) -> PathBuf {
    let p = dir.join(target);
    if src.ends_with(".gz") {
        std::fs::write(&p, gunzip(&data(src))).unwrap();
    } else {
        std::fs::copy(data(src), &p).unwrap();
    }
    p
}

fn read_file(src: &dyn ImageSource, p: &str) -> Vec<u8> {
    let mut r = src.open(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let mut v = Vec::new();
    r.read_to_end(&mut v).unwrap();
    v
}

fn paths(src: &dyn ImageSource) -> Vec<String> {
    src.entries().iter().map(|e| e.path.clone()).collect()
}

// ------------------------------------------------------------------ Block containers

#[test]
fn ewf_e01_and_smart() {
    let raw = raw_gpt();
    assert_bytes(&data("e01/e01_deflate.E01"), "e01", &raw, true);
    assert_bytes(&data("e01/s01_smart.s01"), "e01", &raw, true);
}

#[test]
fn ewf_ex01() {
    assert_bytes(&data("e01/ex01_deflate.Ex01"), "ex01", &raw_gpt(), true);
}

/// The MD5 the acquiring tool stored in the image (EWF1 `hash`/`digest`, EWF2 `MD5 hash`)
/// is read and matches the content.
#[test]
fn ewf_stored_hashes() {
    let want = "6981daacaa6eb9102a62bc34a6353774";
    for p in [
        "e01/e01_deflate.E01",
        "e01/s01_smart.s01",
        "e01/ex01_deflate.Ex01",
    ] {
        let h = flown6_image::stored_hashes(&data(p)).unwrap_or_else(|| panic!("{p}: none"));
        assert_eq!(h.md5.as_deref(), Some(want), "{p}");
    }
    // Multi-segment: the hash is in the last segment.
    let d = tempfile::tempdir().unwrap();
    let e01 = stage(d.path(), "e01/e01_multi.E01.gz", "img.E01");
    stage(d.path(), "e01/e01_multi.E02.gz", "img.E02");
    let h = flown6_image::stored_hashes(&e01).unwrap();
    assert_eq!(h.md5.as_deref(), Some(want));
    // Formats without stored hashes.
    assert!(flown6_image::stored_hashes(&data("raw/disk_gpt.img.gz")).is_none());
}

#[test]
fn ewf_multi_segment() {
    let d = tempfile::tempdir().unwrap();
    let e01 = stage(d.path(), "e01/e01_multi.E01.gz", "img.E01");
    let e02 = stage(d.path(), "e01/e01_multi.E02.gz", "img.E02");
    let (_, _, f) = block(&e01);
    assert_eq!(f.len(), 2);
    assert_bytes(&e01, "e01", &raw_gpt(), true);
    // Missing follow-up segment: the image still opens, the missing part reads as
    // zeros and is reported.
    std::fs::remove_file(e02).unwrap();
    let (dev, _, f) = block(&e01);
    assert_eq!(f.len(), 1);
    let w = dev.warnings();
    assert!(w.iter().any(|x| x.contains("Series incomplete")), "{w:?}");
    let got = read_dev(dev.as_ref()).unwrap();
    let raw = raw_gpt();
    assert_eq!(got.len(), raw.len());
    // The start (first segment) is correct, zeros after it; the gap is reported.
    assert_eq!(got[..4096], raw[..4096]);
    assert!(
        dev.warnings()
            .iter()
            .any(|x| x.contains("unreadable ranges"))
    );
}

/// Damage per file (ADR 0065 addendum 2026-11-27): with an E01 cut short, every file whose
/// content changed reports the damaged image ranges it was read from; the intact image
/// reports none.
#[test]
fn damage_per_file_e01_truncated() {
    let fat = gunzip(&data("raw/fat.img.gz"));
    if !matches!(
        flown6_image::fs::probe(Arc::new(flown6_image::MemDevice(fat))),
        Ok(Some(_))
    ) {
        eprintln!("FAT not available – skipped");
        return;
    }
    let hash_all = |p: &Path| {
        let src = open_image(p).unwrap();
        src.entries()
            .iter()
            .filter(|e| e.size > 0)
            .map(|e| {
                let (h, d) = flown6_image::damage::track(|| {
                    src.hash_with_readers(&e.path, flown6_image::HashAlgos::default(), 1)
                });
                (e.path.clone(), h.map(|h| h.sha256).ok(), d)
            })
            .collect::<Vec<_>>()
    };
    let good = hash_all(&data("e01/e01_deflate.E01"));
    assert!(good.iter().all(|(_, _, d)| d.is_empty()), "{good:?}");
    let dir = tempfile::tempdir().unwrap();
    let cut = dir.path().join("cut.E01");
    let bytes = std::fs::read(data("e01/e01_deflate.E01")).unwrap();
    std::fs::write(&cut, &bytes[..bytes.len() * 97 / 100]).unwrap();
    let bad = hash_all(&cut);
    let mut changed = 0;
    for (path, h, d) in &bad {
        let before = good.iter().find(|g| &g.0 == path).and_then(|g| g.1.clone());
        if before.is_some() && h != &before {
            changed += 1;
            assert!(
                !d.is_empty(),
                "{path}: content changed but no damage reported"
            );
            assert!(d.zeroed_bytes > 0 && d.ranges.iter().all(|r| &*r.device == "e01"));
            assert!(d.message().contains("read as zeros"), "{}", d.message());
        }
    }
    assert!(changed > 0, "the cut does not reach any file: {bad:?}");
}

#[test]
fn raw_split_and_gzip() {
    let raw = raw_gpt();
    let d = tempfile::tempdir().unwrap();
    for (i, c) in raw.chunks(600_000).enumerate() {
        std::fs::write(d.path().join(format!("disk.{:03}", i + 1)), c).unwrap();
    }
    let (_, _, f) = block(&d.path().join("disk.001"));
    assert_eq!(f.len(), 3);
    assert_bytes(&d.path().join("disk.001"), "raw", &raw, true);
    for (i, c) in raw.chunks(700_000).enumerate() {
        std::fs::write(d.path().join(format!("x.a{}", (b'a' + i as u8) as char)), c).unwrap();
    }
    assert_bytes(&d.path().join("x.aa"), "raw", &raw, true);
    assert_bytes(&data("raw/disk_gpt.img.gz"), "gzip", &raw, true);
}

#[test]
fn vmdk_variants() {
    let raw = raw_gpt();
    let d = tempfile::tempdir().unwrap();
    for f in ["vmdk_sparse", "vmdk_stream"] {
        let p = stage(d.path(), &format!("vm/{f}.vmdk.gz"), &format!("{f}.vmdk"));
        assert_bytes(&p, "vmdk", &raw, true);
    }
    let p = stage(d.path(), "vm/vmdk_flat.vmdk", "vmdk_flat.vmdk");
    std::fs::write(d.path().join("vmdk_flat-flat.vmdk"), &raw).unwrap();
    assert_bytes(&p, "vmdk", &raw, true);
    let (_, _, f) = block(&p);
    assert_eq!(f.len(), 2);
    let p = stage(d.path(), "vm/vmdk_split.vmdk", "vmdk_split.vmdk");
    stage(
        d.path(),
        "vm/vmdk_split-s001.vmdk.gz",
        "vmdk_split-s001.vmdk",
    );
    assert_bytes(&p, "vmdk", &raw, true);
}

#[test]
fn vmdk_descriptor_cannot_escape() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("evil.vmdk");
    std::fs::write(
        &p,
        "# Disk DescriptorFile\nversion=1\nparentCID=ffffffff\nRW 1 FLAT \"/etc/passwd\" 0\n",
    )
    .unwrap();
    assert!(open_container(&p).is_err());
    std::fs::write(
        &p,
        "# Disk DescriptorFile\nversion=1\nparentCID=ffffffff\nRW 1 FLAT \"../x\" 0\n",
    )
    .unwrap();
    assert!(open_container(&p).is_err());
    std::fs::write(
        &p,
        "# Disk DescriptorFile\nversion=1\nparentCID=12345678\nRW 1 ZERO\n",
    )
    .unwrap();
    assert!(matches!(
        open_container(&p),
        Err(ImageError::Unsupported(_))
    ));
}

#[test]
fn vhd_vhdx_qcow2() {
    let raw = raw_gpt();
    let d = tempfile::tempdir().unwrap();
    for (f, kind, exact) in [
        ("vhd_dynamic.vhd", "vhd", false),
        ("vhd_fixed.vhd", "vhd", true),
        ("vhdx_dynamic.vhdx", "vhdx", true),
        ("qcow2_plain.qcow2", "qcow2", true),
        ("qcow2_compressed.qcow2", "qcow2", true),
        ("qcow2_v2.qcow2", "qcow2", true),
        ("vdi_dynamic.vdi", "vdi", true),
        ("vdi_static.vdi", "vdi", true),
    ] {
        let p = stage(d.path(), &format!("vm/{f}.gz"), f);
        assert_bytes(&p, kind, &raw, exact);
    }
}

#[test]
fn aff4_variants() {
    let raw = raw_gpt();
    for f in ["aff4_snappy", "aff4_lz4_map", "aff4_deflate", "aff4_zlib"] {
        assert_bytes(&data(&format!("aff4/{f}.aff4")), "aff4", &raw, true);
    }
    assert_bytes(&data("aff4/aff4_none.aff4"), "aff4", &raw[..262_144], true);
}

#[test]
fn aff1_and_logical_rejected() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("x.aff");
    std::fs::write(&p, b"AFF10\r\n\0rest").unwrap();
    match open_image(&p) {
        Err(ImageError::Unsupported(m)) => assert!(m.contains("affconvert")),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("AFF1 akzeptiert"),
    }
    std::fs::write(&p, b"LVF\x09\x0d\x0a\xff\x00\x01\x01\x00\x00\x00").unwrap();
    assert!(matches!(open_image(&p), Err(ImageError::Unsupported(_))));
}

/// Logical AFF4 (AFF4-L, ADR 0061) from pyaff4 0.34: zip segments, a file > 1 MiB as
/// `aff4:ImageStream` (snappy), member names relative to the volume URN, sizes without
/// quotes and names as Python `bytes` (`b'…'`).
#[test]
fn aff4_logical_from_pyaff4() {
    use sha2::{Digest, Sha256};
    let img = open_image(&data("aff4/pyaff4_logical.aff4")).unwrap();
    assert_eq!(img.kind(), "aff4-l");
    let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["Ordner/gross.bin", "Ordner/grüsse.txt", "eins.txt"]);
    for (p, want) in [
        (
            "Ordner/gross.bin",
            "5596d05b12f12e268d4d9418b201f81533c985c09d28f2b91c2b013174e1be48",
        ),
        (
            "Ordner/grüsse.txt",
            "1e3b7b050b84f9cf8d25ddfe9aecbb8192b47feb928c2c80f6a19310d9434200",
        ),
        (
            "eins.txt",
            "b98443f17c844606d588e19969377dc514651fa984cc2d10b1574a522a49a2d5",
        ),
    ] {
        let mut v = Vec::new();
        img.open(p).unwrap().read_to_end(&mut v).unwrap();
        let got: String = Sha256::digest(&v)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(got, want, "{p}");
    }
}

/// AFF4-L: a file name climbing out of the container is kept under `[unsafe]/` with a note
/// (ADR 0065 addendum 2026-11-27) instead of being dropped.
#[test]
fn aff4_logical_unsafe_name_kept() {
    let src = std::fs::File::open(data("aff4/pyaff4_logical.aff4")).unwrap();
    let mut ar = zip::ZipArchive::new(src).unwrap();
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("u.aff4");
    let mut w = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
    for i in 0..ar.len() {
        let f = ar.by_index_raw(i).unwrap();
        if f.name().unwrap() == "information.turtle" {
            drop(f);
            let mut t = String::new();
            ar.by_index(i).unwrap().read_to_string(&mut t).unwrap();
            let t = t.replace("\"b'eins.txt'\"", "\"b'../../eins.txt'\"");
            assert!(t.contains("../../eins.txt"));
            w.start_file(
                "information.turtle",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            std::io::Write::write_all(&mut w, t.as_bytes()).unwrap();
        } else {
            w.raw_copy_file(f).unwrap();
        }
    }
    w.finish().unwrap();
    let img = open_image(&p).unwrap();
    assert_eq!(
        paths(img.as_ref()),
        [
            "Ordner/gross.bin",
            "Ordner/grüsse.txt",
            "[unsafe]/[..]/[..]/eins.txt"
        ]
    );
    let mut v = Vec::new();
    img.open("[unsafe]/[..]/[..]/eins.txt")
        .unwrap()
        .read_to_end(&mut v)
        .unwrap();
    assert!(!v.is_empty());
    let w = img.warnings();
    assert!(
        w.iter().any(
            |x| x.starts_with("AFF4-L: 1 unsafe entry kept under [unsafe]/")
                && x.contains("\"../../eins.txt\"")
        ),
        "{w:?}"
    );
}

#[test]
fn image_hash_is_container_hash() {
    use sha2::{Digest, Sha256};
    let p = data("e01/e01_deflate.E01");
    let want: String = Sha256::digest(std::fs::read(&p).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let (dev, kind, files) = block(&p);
    let src = flown6_image::VolumeSource::open_with(dev, &kind, files, &|_| Ok(None));
    // without a file system there is no source; we check the hash via a source with a test probe
    assert!(src.is_err());
    let src = files_source_for_hash(&p);
    assert_eq!(src.image_hash().unwrap(), want);
}

/// A VolumeSource with a dummy file system, only to check `image_hash`.
fn files_source_for_hash(p: &Path) -> flown6_image::VolumeSource {
    struct Dummy;
    impl flown6_image::fs::FileSystem for Dummy {
        fn kind(&self) -> &'static str {
            "dummy"
        }
        fn entries(&self) -> &[flown6_image::Entry] {
            &[]
        }
        fn open(&self, path: &str) -> flown6_image::Result<Box<dyn flown6_image::ReadSeek + '_>> {
            Err(ImageError::NoSuchFile(path.into()))
        }
    }
    let (dev, kind, files) = block(p);
    let src =
        flown6_image::VolumeSource::open_with(dev, &kind, files, &|_| Ok(Some(Box::new(Dummy))))
            .unwrap();
    assert_eq!(src.kind(), "e01+gpt+dummy");
    src
}

// ------------------------------------------------------------------ Partitions + file systems

#[test]
fn partition_tables() {
    use flown6_image::MemDevice;
    use flown6_image::partition::{Scheme, read_table};
    let (s, p) = read_table(&MemDevice(raw_gpt())).unwrap().unwrap();
    assert_eq!(s, Scheme::Gpt);
    let got: Vec<_> = p
        .iter()
        .map(|p| (p.index, p.start, p.len, p.name.clone().unwrap_or_default()))
        .collect();
    assert_eq!(
        got,
        vec![
            (1, 64 * 512, 2048 * 512, "userdata".into()),
            (2, 2112 * 512, 1024 * 512, "system".into())
        ]
    );
    let (s, p) = read_table(&MemDevice(gunzip(&data("raw/disk_mbr.img.gz"))))
        .unwrap()
        .unwrap();
    assert_eq!(s, Scheme::Mbr);
    let got: Vec<_> = p
        .iter()
        .map(|p| (p.index, p.start / 512, p.len / 512))
        .collect();
    assert_eq!(got, vec![(1, 64, 1024), (5, 1164, 1024), (6, 2252, 900)]);
    assert!(
        read_table(&MemDevice(gunzip(&data("raw/fat.img.gz"))))
            .unwrap()
            .is_none()
    );
}

/// Full chain down to the files, as soon as the FAT file system is available.
#[test]
fn full_chain_with_filesystem() {
    let fat = gunzip(&data("raw/fat.img.gz"));
    let probe = flown6_image::fs::probe(Arc::new(flown6_image::MemDevice(fat)));
    if !matches!(probe, Ok(Some(_))) {
        eprintln!("FAT not available yet – chain test skipped");
        return;
    }
    let src = open_image(&data("e01/e01_deflate.E01")).unwrap();
    assert!(src.kind().starts_with("e01+gpt+"), "{}", src.kind());
    let ps = paths(src.as_ref());
    assert!(ps.contains(&"userdata/readme.txt".to_string()), "{ps:?}");
    assert!(
        ps.contains(&"system/data/com.example.app/databases/notes.txt".to_string()),
        "{ps:?}"
    );
    assert_eq!(
        read_file(
            src.as_ref(),
            "userdata/data/com.example.app/databases/notes.txt"
        ),
        b"hallo wombyte\n"
    );
    let d = tempfile::tempdir().unwrap();
    let p = stage(d.path(), "raw/fat.img.gz", "fat.img");
    let src = open_image(&p).unwrap();
    assert!(src.entries().iter().any(|e| e.path == "readme.txt"));
    let p = stage(d.path(), "raw/disk_mbr.img.gz", "mbr.img");
    let src = open_image(&p).unwrap();
    let ps = paths(src.as_ref());
    for pre in ["p1", "p5", "p6"] {
        assert!(ps.contains(&format!("{pre}/readme.txt")), "{ps:?}");
    }
}

/// `OpenOptions::abort` (detection of an image nobody waits for any more): once set, opening fails
/// instead of enumerating the file systems; unset, the same image opens normally.
#[test]
fn abandoned_opening_stops() {
    use std::sync::atomic::AtomicBool;
    let d = tempfile::tempdir().unwrap();
    let p = stage(d.path(), "raw/disk_mbr.img.gz", "mbr.img");
    let opts = |abort: bool| flown6_image::OpenOptions {
        abort: Some(Arc::new(AtomicBool::new(abort))),
        ..Default::default()
    };
    assert!(flown6_image::open_image_opts(&p, &opts(true), &mut |_| {}).is_err());
    let src = flown6_image::open_image_opts(&p, &opts(false), &mut |_| {}).unwrap();
    assert!(paths(src.as_ref()).contains(&"p1/readme.txt".to_string()));
}

// ------------------------------------------------------------------ Archives and backups

#[test]
fn tar_and_tgz() {
    for (f, kind) in [("archive/ffs.tar", "tar"), ("archive/ffs.tar.gz", "tar.gz")] {
        let src = open_image(&data(f)).unwrap();
        assert_eq!(src.kind(), kind);
        assert_eq!(
            paths(src.as_ref()),
            vec![
                "[deleted]/copy-1/dup.txt",
                "[unsafe]/[..]/evil.txt",
                "[unsafe]/hl_out",
                "[unsafe]/link",
                "big.bin",
                "data/x.txt",
                "dup.txt",
                "hl.txt",
                "private/var/mobile/Library/SMS/sms.db"
            ]
        );
        // Entries that would leave the archive are kept under `[unsafe]/` with a counted note
        // (ADR 0065 addendum 2026-11-27); links hold their target.
        assert_eq!(
            read_file(src.as_ref(), "[unsafe]/[..]/evil.txt"),
            b"darf nicht erscheinen"
        );
        assert_eq!(read_file(src.as_ref(), "[unsafe]/link"), b"/etc/passwd");
        assert_eq!(src.entry("[unsafe]/link").unwrap().size, 11);
        assert_eq!(read_file(src.as_ref(), "[unsafe]/hl_out"), b"../nope");
        let w = src.warnings();
        assert!(
            w.iter()
                .any(|x| x.contains("3 unsafe entries kept under [unsafe]/")
                    && x.contains("1 name climbing")
                    && x.contains("1 symbolic link")
                    && x.contains("1 hard link")
                    && x.contains("\"../evil.txt\"")),
            "{w:?}"
        );
        // The last copy is effective; the earlier one is kept as a version (ADR 0064 addendum).
        assert_eq!(read_file(src.as_ref(), "dup.txt"), b"second");
        assert_ne!(
            read_file(src.as_ref(), "[deleted]/copy-1/dup.txt"),
            b"second"
        );
        assert_eq!(read_file(src.as_ref(), "hl.txt"), b"x-inhalt\n");
        assert_eq!(read_file(src.as_ref(), "big.bin").len(), 10240);
        let e = src.entry("private/var/mobile/Library/SMS/sms.db").unwrap();
        assert_eq!(
            (e.mtime, e.atime, e.ctime),
            (
                Some(1_790_000_123),
                Some(1_790_000_200),
                Some(1_790_000_300)
            )
        );
        assert_eq!(src.entry("data/x.txt").unwrap().mtime, Some(1_790_000_000));
        let mut r = src.open("big.bin").unwrap();
        use std::io::{Seek, SeekFrom};
        r.seek(SeekFrom::Start(300)).unwrap();
        let mut b = [0u8; 2];
        r.read_exact(&mut b).unwrap();
        assert_eq!(b, [44, 45]);
        assert_eq!(src.image_hash().unwrap().len(), 64);
    }
}

#[test]
fn zip_archive() {
    let src = files(&data("archive/ffs.zip"));
    assert_eq!(src.kind(), "zip");
    assert_eq!(
        paths(src.as_ref()),
        vec![
            "[unsafe]/[..]/evil.txt",
            "[unsafe]/symlink",
            "filesystem1/private/var/mobile/a.txt",
            "stored.bin"
        ]
    );
    assert_eq!(read_file(src.as_ref(), "[unsafe]/[..]/evil.txt"), b"nein");
    assert_eq!(read_file(src.as_ref(), "[unsafe]/symlink"), b"/etc/passwd");
    let w = src.warnings();
    assert!(
        w.iter().any(|x| x.starts_with("zip: 2 unsafe entries")
            && x.contains("1 name climbing")
            && x.contains("1 symbolic link")),
        "{w:?}"
    );
    assert_eq!(
        read_file(src.as_ref(), "filesystem1/private/var/mobile/a.txt"),
        b"deflated ".repeat(100)
    );
    assert_eq!(
        read_file(src.as_ref(), "stored.bin"),
        (0..=255u8).collect::<Vec<_>>()
    );
    assert_eq!(src.entry("stored.bin").unwrap().mtime, Some(1_790_000_000));
    // 2026-10-28 12:34:56 (DOS time, read as UTC)
    assert_eq!(
        src.entry("filesystem1/private/var/mobile/a.txt")
            .unwrap()
            .mtime,
        Some(1_793_190_896)
    );
}

#[test]
fn itunes_backups() {
    let src = open_image(&data("backup/itunes_db")).unwrap();
    assert_eq!(src.kind(), "itunes-backup");
    let ps = paths(src.as_ref());
    for p in [
        "private/var/mobile/Library/SMS/sms.db",
        "private/var/mobile/Containers/Data/Application/com.example.app/Documents/data.json",
        "private/var/mobile/Containers/Shared/AppGroup/group.com.example/Library/x.plist",
        "private/var/mobile/Containers/Data/PluginKitPlugin/com.example.app.widget/Library/w.txt",
        "private/var/wireless/Library/Preferences/com.apple.commcenter.plist",
        "private/var/mobile/Media/DCIM/100APPLE/IMG_0001.JPG",
        "private/var/preferences/SystemConfiguration/preferences.plist",
        "private/var/Keychains/keychain-backup.plist",
        "private/var/Managed Preferences/mobile/x.plist",
        "unmapped-domains/UnknownFancyDomain/a/b.txt",
    ] {
        assert!(ps.contains(&p.to_string()), "{p} missing in {ps:?}");
    }
    assert_eq!(ps.len(), 10, "{ps:?}");
    assert_eq!(
        read_file(src.as_ref(), "private/var/mobile/Library/SMS/sms.db"),
        b"synthetic sms db"
    );
    let e = src.entry("private/var/mobile/Library/SMS/sms.db").unwrap();
    assert_eq!(
        (e.mtime, e.btime, e.ctime, e.size),
        (
            Some(1_790_000_000),
            Some(1_789_999_900),
            Some(1_790_000_005),
            16
        )
    );
    assert_eq!(src.image_hash().unwrap().len(), 64);

    let src = open_image(&data("backup/itunes_mbdb")).unwrap();
    assert_eq!(paths(src.as_ref()).len(), 3);
    assert_eq!(
        read_file(
            src.as_ref(),
            "private/var/mobile/Containers/Data/Application/com.example.app/Documents/data.json"
        ),
        b"{\"a\": 1}"
    );
    assert_eq!(
        src.entry("private/var/mobile/Library/SMS/sms.db")
            .unwrap()
            .mtime,
        Some(1_790_000_000)
    );

    assert!(matches!(
        open_image(&data("backup/itunes_encrypted")),
        Err(ImageError::Encrypted(_))
    ));
    // Runs (allow_empty, ADR 0065): continue without a password, as a folder with a note.
    let opts = flown6_image::OpenOptions {
        allow_empty: true,
        ..Default::default()
    };
    let src = flown6_image::open_image_opts(&data("backup/itunes_encrypted"), &opts, &mut |_| {})
        .unwrap();
    assert!(
        src.warnings()
            .iter()
            .any(|w| w.contains("encrypted iTunes"))
    );
    assert!(
        src.entries()
            .iter()
            .any(|e| e.path.ends_with("Manifest.plist"))
    );
}

/// A damaged entry of an iTunes backup in a zip leaves out that file only (with a note),
/// not the whole backup structure.
#[test]
fn itunes_backup_in_zip_with_damaged_entry() {
    use std::io::Write;
    let root = data("backup/itunes_db");
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((format!("bk/{rel}"), std::fs::read(&p).unwrap()));
            }
        }
    }
    files.sort();
    let sms = "bk/3d/3d0d7e5fb2ce288813306e4d4636395e047a3d28";
    assert!(files.iter().any(|(n, _)| n == sms));
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in &files {
        w.start_file(name.as_str(), opts).unwrap();
        w.write_all(bytes).unwrap();
    }
    let mut z = w.finish().unwrap().into_inner();
    // Corrupt the compressed data of sms.db.
    let start = {
        let mut ar = zip::ZipArchive::new(std::io::Cursor::new(&z)).unwrap();
        let i = ar.index_for_name(sms).unwrap();
        ar.by_index_raw(i).unwrap().data_start().unwrap() as usize
    };
    for b in &mut z[start..start + 4] {
        *b ^= 0x5a;
    }
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("backup.zip");
    std::fs::write(&path, z).unwrap();
    let src = open_image(&path).unwrap();
    assert_eq!(src.kind(), "itunes-backup");
    let ps = paths(src.as_ref());
    assert!(!ps.contains(&"private/var/mobile/Library/SMS/sms.db".to_string()));
    assert!(ps.contains(&"private/var/mobile/Media/DCIM/100APPLE/IMG_0001.JPG".to_string()));
    let w = src.warnings();
    assert!(
        w.iter()
            .any(|x| x.contains("damaged entries") && x.contains("3d0d7e")),
        "{w:?}"
    );
}

#[test]
fn adb_backups() {
    for f in ["backup/adb_compressed.ab", "backup/adb_plain.ab"] {
        let src = open_image(&data(f)).unwrap();
        assert_eq!(src.kind(), "adb-backup");
        assert_eq!(
            paths(src.as_ref()),
            vec![
                "[unsafe]/apps/[..]/[..]/evil",
                "adb-backup/apps/com.example.app/_manifest",
                "adb-backup/apps/com.example.app/k/keyvalue",
                "data/data/com.example.app/app_webview/x",
                "data/data/com.example.app/cache/cache.bin",
                "data/data/com.example.app/databases/notes.db",
                "data/data/com.example.app/files/file.txt",
                "data/data/com.example.app/shared_prefs/prefs.xml",
                "storage/emulated/0/Android/data/com.example.app/files/ext.txt",
                "storage/emulated/0/DCIM/img.jpg",
            ]
        );
        assert_eq!(
            read_file(
                src.as_ref(),
                "data/data/com.example.app/shared_prefs/prefs.xml"
            ),
            b"<map/>"
        );
    }
    assert!(matches!(
        open_image(&data("backup/adb_encrypted.ab")),
        Err(ImageError::Encrypted(_))
    ));
}

// ------------------------------------------------------------------ Robustness

/// All container test files (uncompressed) with the extension under which they are recognised.
fn corpus() -> Vec<(String, Vec<u8>)> {
    let mut v = Vec::new();
    for f in [
        "e01/e01_deflate.E01",
        "e01/s01_smart.s01",
        "e01/ex01_deflate.Ex01",
        "aff4/aff4_snappy.aff4",
        "aff4/aff4_lz4_map.aff4",
        "aff4/aff4_deflate.aff4",
        "archive/ffs.tar",
        "archive/ffs.tar.gz",
        "archive/ffs.zip",
        "backup/adb_compressed.ab",
        "backup/adb_plain.ab",
    ] {
        v.push((
            f.rsplit('/').next().unwrap_or(f).to_string(),
            std::fs::read(data(f)).unwrap(),
        ));
    }
    for f in [
        "vm/vmdk_sparse.vmdk",
        "vm/vmdk_stream.vmdk",
        "vm/vhd_dynamic.vhd",
        "vm/vhd_fixed.vhd",
        "vm/vhdx_dynamic.vhdx",
        "vm/qcow2_plain.qcow2",
        "vm/qcow2_compressed.qcow2",
        "vm/vdi_dynamic.vdi",
    ] {
        v.push((
            f.rsplit('/').next().unwrap_or(f).to_string(),
            gunzip(&data(&format!("{f}.gz"))),
        ));
    }
    v
}

/// Opens and reads everything; result Ok/Err does not matter, only no panic. `false` if an error
/// occurred or the device reports damage (degraded open, hardening).
fn exercise(p: &Path) -> bool {
    match open_container(p) {
        Err(_) => false,
        Ok(Container::Block { device, .. }) => {
            // Corrupted size fields can be huge: read at most 16 MiB.
            let mut buf = vec![0u8; 1 << 16];
            let end = device.size().min(16 << 20);
            let mut off = 0;
            while off < end {
                if device
                    .read_exact_at(off, &mut buf[..(end - off).min(1 << 16) as usize])
                    .is_err()
                {
                    return false;
                }
                off += 1 << 16;
            }
            device.warnings().is_empty()
        }
        Ok(Container::Files(src)) => {
            let ps = paths(src.as_ref());
            ps.iter().all(|x| {
                src.open(x)
                    .and_then(|mut r| {
                        let mut v = Vec::new();
                        r.read_to_end(&mut v)?;
                        Ok(v)
                    })
                    .is_ok()
            })
        }
    }
}

#[test]
fn truncated_inputs_never_panic() {
    let d = tempfile::tempdir().unwrap();
    for (name, bytes) in corpus() {
        let p = d.path().join(&name);
        let mut errors = 0;
        let mut cuts: Vec<usize> = (0..40).map(|i| bytes.len() * i / 40).collect();
        cuts.extend([
            1,
            7,
            13,
            64,
            511,
            513,
            1024,
            bytes.len().saturating_sub(1),
            bytes.len().saturating_sub(513),
        ]);
        for cut in cuts {
            std::fs::write(&p, &bytes[..cut.min(bytes.len())]).unwrap();
            if !exercise(&p) {
                errors += 1;
            }
        }
        assert!(
            errors > 0,
            "{name}: not a single truncation led to an error"
        );
    }
}

#[test]
fn corrupted_inputs_never_panic() {
    let d = tempfile::tempdir().unwrap();
    let mut seed = 0x2545_f491u64;
    for (name, bytes) in corpus() {
        let p = d.path().join(&name);
        for round in 0..12 {
            let mut b = bytes.clone();
            // Corrupt the header area and random positions.
            for _ in 0..(8 + round * 4) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let region = if round % 2 == 0 {
                    b.len().min(4096)
                } else {
                    b.len()
                };
                let i = (seed as usize) % region.max(1);
                if let Some(x) = b.get_mut(i) {
                    *x ^= (seed >> 32) as u8 | 1;
                }
            }
            std::fs::write(&p, &b).unwrap();
            let _ = exercise(&p);
        }
    }
}

/// QCOW2 overlay with 512-byte clusters over `name` (backing file): cluster 2 own data (0xAA),
/// cluster 3 zero cluster, the rest unallocated.
fn qcow2_overlay(name: &str, size: u64) -> Vec<u8> {
    let mut f = vec![0u8; 2048];
    f[..4].copy_from_slice(b"QFI\xfb");
    f[4..8].copy_from_slice(&3u32.to_be_bytes());
    f[8..16].copy_from_slice(&104u64.to_be_bytes());
    f[16..20].copy_from_slice(&(name.len() as u32).to_be_bytes());
    f[20..24].copy_from_slice(&9u32.to_be_bytes());
    f[24..32].copy_from_slice(&size.to_be_bytes());
    f[36..40].copy_from_slice(&1u32.to_be_bytes());
    f[40..48].copy_from_slice(&512u64.to_be_bytes());
    f[96..100].copy_from_slice(&4u32.to_be_bytes());
    f[100..104].copy_from_slice(&104u32.to_be_bytes());
    f[104..104 + name.len()].copy_from_slice(name.as_bytes());
    f[512..520].copy_from_slice(&(1024u64 | 1 << 63).to_be_bytes());
    f[1024 + 16..1024 + 24].copy_from_slice(&(1536u64 | 1 << 63).to_be_bytes());
    f[1024 + 24..1024 + 32].copy_from_slice(&1u64.to_be_bytes());
    f[1536..2048].fill(0xAA);
    f
}

#[test]
fn qcow2_backing_file() {
    let d = tempfile::tempdir().unwrap();
    let base: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8 + 1).collect();
    std::fs::write(d.path().join("userdata-qemu.img"), &base).unwrap();
    // Emulators store the absolute path of the creator – the search happens in the same folder.
    let p = d.path().join("userdata-qemu.img.qcow2");
    std::fs::write(
        &p,
        qcow2_overlay("C:\\Users\\x\\.android\\avd\\userdata-qemu.img", 4096),
    )
    .unwrap();
    let mut want = base.clone();
    want[1024..1536].fill(0xAA);
    want[1536..2048].fill(0);
    assert_bytes(&p, "qcow2", &want, true);
    let (_, _, files) = block(&p);
    assert_eq!(files.len(), 2, "base disk belongs to the image files");
    // Chain: overlay on top of an overlay.
    let top = d.path().join("top.qcow2");
    std::fs::write(&top, qcow2_overlay("userdata-qemu.img.qcow2", 4096)).unwrap();
    assert_bytes(&top, "qcow2", &want, true);
    // Missing base disk: rejected with a clear message.
    let lone = d.path().join("lone.qcow2");
    std::fs::write(&lone, qcow2_overlay("fehlt.img", 4096)).unwrap();
    assert!(matches!(
        open_container(&lone),
        Err(ImageError::Unsupported(_))
    ));
}

#[test]
fn volumes_with_label_and_serial() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("disk_gpt.img");
    std::fs::write(&p, raw_gpt()).unwrap();
    let opts = flown6_image::OpenOptions {
        volumes_file: true,
        ..Default::default()
    };
    let img = flown6_image::open_image_opts(&p, &opts, &mut |_| {}).unwrap();
    let v = img.volumes();
    assert_eq!(v.len(), 2, "{v:?}");
    // No generated file without the option.
    assert!(
        open_image(&p)
            .unwrap()
            .entry(flown6_image::VOLUMES_FILE)
            .is_none()
    );
    // Prefix = GPT partition name, if usable as a path.
    let p1 = v.iter().find(|x| x.location == "userdata").unwrap();
    assert_eq!(p1.label.as_deref(), Some("USERDATA"));
    assert_eq!(p1.serial.as_deref(), Some("1234-5678"));
    assert_eq!(p1.partition_name.as_deref(), Some("userdata"));
    assert!(p1.filesystem.starts_with("fat"));
    assert_eq!(p1.offset, 64 * 512);
    assert_eq!(
        v.iter()
            .find(|x| x.location == "system")
            .unwrap()
            .label
            .as_deref(),
        Some("SYSTEM")
    );
    // The overview is readable as a generated file.
    let mut s = String::new();
    img.open(flown6_image::VOLUMES_FILE)
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert!(s.contains("\"USERDATA\""), "{s}");
}
