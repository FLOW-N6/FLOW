//! Integration tests of the file system readers against small self-made images
//! (see `tests/data/fs/README.md`), plus fuzz-like negative tests: truncated and
//! bit-flipped images must never lead to a panic, endless loop or unbounded memory.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, ImageError, MemDevice};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

const T_HELLO: i64 = 1_614_834_366; // 2021-03-04T05:06:06Z
const T_OTHER: i64 = 1_600_000_000; // 2020-09-13T12:26:40Z
const UNICODE_NFC: &str = "\u{fc}n\u{ef}c\u{f6}d\u{e9}-\u{6587}\u{4ef6}.txt";
/// HFS+ stores names decomposed (NFD).
const UNICODE_NFD: &str = "u\u{308}ni\u{308}co\u{308}de\u{301}-\u{6587}\u{4ef6}.txt";
/// SHA-256 of big.bin (pattern from make_tree.py), checked in the test independently of the generator.
const BIG_SHA256: &str = "7746f603692a686cd64102485f55a005fd9521e026974d885676c0a486c0b2ae";

fn load(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fs")
        .join(format!("{name}.img.gz"));
    let f = std::fs::File::open(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut out = Vec::new();
    GzDecoder::new(f).read_to_end(&mut out).unwrap();
    out
}

fn open_fs(name: &str) -> Box<dyn FileSystem> {
    let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(load(name)));
    probe(dev)
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .expect("file system recognised")
}

fn big() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i * 31) + (i >> 8)) as u8)
        .collect()
}

/// Content and mtime of the files from `scripts/make_tree.py` (without symlink).
fn expected_tree() -> BTreeMap<String, (Vec<u8>, i64)> {
    let mut m = BTreeMap::new();
    m.insert("hello.txt".into(), (b"Hello, Wombyte!\n".to_vec(), T_HELLO));
    m.insert("empty.txt".into(), (Vec::new(), T_OTHER));
    m.insert(
        "dir1/dir2/nested.txt".into(),
        (b"nested file\n".to_vec(), T_OTHER),
    );
    m.insert("big.bin".into(), (big(), T_OTHER));
    m.insert(
        UNICODE_NFC.into(),
        ("unicode \u{2713}\n".as_bytes().to_vec(), T_OTHER),
    );
    let mut sparse = vec![0u8; 1_050_000];
    for k in 0..8usize {
        sparse[k * 131_072..k * 131_072 + 4096].fill(k as u8 + 1);
    }
    m.insert("sparse.bin".into(), (sparse, T_OTHER));
    for i in 0..150 {
        let p = format!("many/entry_with_a_fairly_long_name_{i:04}.txt");
        m.insert(p, (format!("file {i}\n").into_bytes(), T_OTHER));
    }
    m
}

/// frag/a.bin and frag/b.bin from `scripts/extras.py frag`.
fn frag() -> Vec<(&'static str, Vec<u8>)> {
    let a = (0..256usize)
        .flat_map(|i| (0..4096usize).map(move |k| (i * 7 + k) as u8))
        .collect();
    let b = (0..256usize)
        .flat_map(|i| (0..4096usize).map(move |k| (i * 13 + k * 3) as u8))
        .collect();
    vec![("frag/a.bin", a), ("frag/b.bin", b)]
}

fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn read_all(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
    let mut r = fs.open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    let mut out = Vec::new();
    r.read_to_end(&mut out)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    out
}

struct Expect {
    image: &'static str,
    kind: &'static str,
    /// Name of the Unicode file as stored on the disk.
    unicode: &'static str,
    /// Additionally expected files (path, content or None for "only present").
    extra: Vec<(&'static str, Option<Vec<u8>>)>,
    /// Further paths that may occur (prefix), e.g. NTFS system files.
    allowed_prefix: &'static [&'static str],
    btime: bool,
    /// far.bin (9 GiB, sparse) expected.
    far: bool,
}

fn plain(image: &'static str, kind: &'static str) -> Expect {
    Expect {
        image,
        kind,
        unicode: UNICODE_NFC,
        extra: vec![],
        allowed_prefix: &[],
        btime: false,
        far: false,
    }
}

fn check(exp: Expect) {
    let fs = open_fs(exp.image);
    let img = exp.image;
    assert_eq!(fs.kind(), exp.kind);
    let entries = fs.entries();
    assert!(
        entries.windows(2).all(|w| w[0].path < w[1].path),
        "{img}: sorted and unique"
    );
    let mut tree = expected_tree();
    if let Some(v) = tree.remove(UNICODE_NFC) {
        tree.insert(exp.unicode.to_string(), v);
    }
    let find = |path: &str| {
        entries
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("{img}: {path} missing"))
    };
    for (path, (content, mtime)) in &tree {
        let e = find(path);
        assert_eq!(e.size, content.len() as u64, "{img}: size {path}");
        assert_eq!(
            sha256(&read_all(fs.as_ref(), path)),
            sha256(content),
            "{img}: content {path}"
        );
        assert_eq!(e.mtime, Some(*mtime), "{img}: mtime {path}");
        assert!(!exp.btime || e.btime.is_some(), "{img}: btime {path}");
        assert!(e.inode.is_some(), "{img}: inode {path}");
    }
    assert_eq!(
        sha256(&read_all(fs.as_ref(), "big.bin")),
        BIG_SHA256,
        "{img}: big.bin"
    );
    for (path, content) in &exp.extra {
        let e = find(path);
        if let Some(c) = content {
            assert_eq!(e.size, c.len() as u64, "{img}: size {path}");
            assert_eq!(
                sha256(&read_all(fs.as_ref(), path)),
                sha256(c),
                "{img}: content {path}"
            );
        }
    }
    if exp.far {
        let e = find("far.bin");
        assert_eq!(e.size, (9 << 30) + 4096, "{img}: size far.bin");
        let mut r = fs.open("far.bin").unwrap();
        let mut buf = vec![0u8; 8192];
        for (off, val) in [
            (0u64, 0x11u8),
            (5 << 20, 0x22),
            (13 << 20, 0x33),
            (9 << 30, 0x44),
        ] {
            r.seek(SeekFrom::Start(off)).unwrap();
            r.read_exact(&mut buf[..4096]).unwrap();
            assert!(
                buf[..4096].iter().all(|&b| b == val),
                "{img}: far.bin at {off}"
            );
            r.seek(SeekFrom::Start(off.saturating_sub(4096))).unwrap();
            r.read_exact(&mut buf[..4096]).unwrap();
            assert!(
                off == 0 || buf[..4096].iter().all(|&b| b == 0),
                "{img}: hole before {off}"
            );
        }
        r.seek(SeekFrom::End(0)).unwrap();
        assert_eq!(r.read(&mut buf).unwrap(), 0, "{img}: far.bin end");
    }
    for e in entries {
        let known = tree.contains_key(&e.path)
            || exp.extra.iter().any(|(p, _)| *p == e.path)
            || (exp.far && e.path == "far.bin")
            || exp.allowed_prefix.iter().any(|p| e.path.starts_with(p));
        assert!(known, "{img}: unexpected file {}", e.path);
        assert_eq!(
            flown6_image::normalize_path(&e.path).as_deref(),
            Some(e.path.as_str()),
            "{img}: path"
        );
    }
    assert!(
        !entries.iter().any(|e| e.path == "link"),
        "{img}: symlinks are skipped"
    );
    assert!(matches!(
        fs.open("does/not/exist"),
        Err(ImageError::NoSuchFile(_))
    ));
}

#[test]
fn ext4_image() {
    check(Expect {
        btime: true,
        far: true,
        ..plain("ext4", "ext4")
    });
}

#[test]
fn ext2_image() {
    check(Expect {
        far: true,
        ..plain("ext2", "ext2")
    });
}

#[test]
fn f2fs_image() {
    check(Expect {
        btime: true,
        far: true,
        ..plain("f2fs", "f2fs")
    });
}

fn fat(image: &'static str, kind: &'static str) -> Expect {
    Expect {
        extra: vec![("SHORT.TXT", Some(b"short\n".to_vec()))],
        btime: true,
        ..plain(image, kind)
    }
}

/// Label and UUID (ADR 0057) from the superblocks, as given to mkfs; for a
/// UDF bridge disc the label comes from the ISO 9660 volume.
#[test]
fn volume_info_of_btrfs_f2fs_and_bridge() {
    let info = open_fs("btrfs").volume_info();
    assert_eq!(info.label.as_deref(), Some("wombyte"));
    assert_eq!(
        info.uuid.as_deref(),
        Some("01234567-89ab-cdef-0123-456789abcdef")
    );
    let img = load("f2fs");
    let info = open_fs("f2fs").volume_info();
    assert_eq!(info.label.as_deref(), Some("wombyte"));
    let hex: String = img[1024 + 108..1024 + 124]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(info.uuid.map(|u| u.replace('-', "")), Some(hex));
    let bridge = open_fs("udf-bridge");
    assert_eq!(bridge.kind(), "udf,iso9660");
    assert_eq!(bridge.volume_info().label.as_deref(), Some("WOMBYTE"));
}

#[test]
fn fat12_image() {
    check(fat("fat12", "fat12"));
}

#[test]
fn fat16_image() {
    check(fat("fat16", "fat16"));
}

#[test]
fn fat32_image() {
    check(fat("fat32", "fat32"));
}

#[test]
fn exfat_image() {
    check(Expect {
        btime: true,
        ..plain("exfat", "exfat")
    });
}

#[test]
fn ntfs_image() {
    let text = b"The quick brown fox jumps over the lazy dog.\n".repeat(2000);
    // attrlist.txt: 80 streams, spread over extension entries ($ATTRIBUTE_LIST)
    let streams: Vec<(&'static str, Option<Vec<u8>>)> = (0..80)
        .map(|i| {
            let p: &'static str = format!("attrlist.txt:stream{i:02}").leak();
            (p, Some(format!("value of stream {i:02}").into_bytes()))
        })
        .collect();
    check(Expect {
        btime: true,
        extra: [
            ("attrlist.txt", Some(b"attribute list\n".to_vec())),
            ("hello.txt:secret", Some(b"hidden stream data".to_vec())),
            ("compressed/text.txt", Some(text)),
            ("compressed/big.bin", Some(big())),
            ("$MFT", None),
            ("$UpCase:$Info", None),
        ]
        .into_iter()
        .chain(streams)
        .collect(),
        allowed_prefix: &["$", "[deleted]/mft-slack/"],
        ..plain("ntfs", "ntfs")
    });
}

fn hfs(image: &'static str, kind: &'static str) -> Expect {
    let extra = frag().into_iter().map(|(p, c)| (p, Some(c))).collect();
    Expect {
        btime: true,
        unicode: UNICODE_NFD,
        extra,
        allowed_prefix: &["cmp/"],
        ..plain(image, kind)
    }
}

#[test]
fn hfsplus_image() {
    check(hfs("hfsplus", "hfsplus"));
}

#[test]
fn hfsx_image() {
    check(hfs("hfsx", "hfsx"));
}

#[test]
fn apfs_image() {
    check(Expect {
        btime: true,
        allowed_prefix: &["cmp/"],
        ..plain("apfs", "apfs")
    });
}

// --- APFS: manipulations of the real image -----------------------------------------------

fn fletcher64(data: &[u8]) -> u64 {
    let m: u64 = 0xFFFF_FFFF;
    let (mut s1, mut s2) = (0u64, 0u64);
    for c in data.as_chunks::<4>().0 {
        s1 = (s1 + u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as u64) % m;
        s2 = (s2 + s1) % m;
    }
    let c1 = m - ((s1 + s2) % m);
    let c2 = m - ((s1 + c1) % m);
    (c2 << 32) | c1
}

fn reseal(block: &mut [u8]) {
    let c = fletcher64(&block[8..]);
    block[..8].copy_from_slice(&c.to_le_bytes());
}

/// Changes all objects with `magic` at offset 32 via `f` and recomputes the checksum.
fn patch_apfs(img: &mut [u8], magic: &[u8; 4], f: impl Fn(&mut [u8])) -> usize {
    let mut n = 0;
    for b in img.as_chunks_mut::<4096>().0 {
        if &b[32..36] == magic
            && fletcher64(&b[8..]) == u64::from_le_bytes(b[..8].try_into().unwrap())
        {
            f(b);
            reseal(b);
            n += 1;
        }
    }
    n
}

#[test]
fn apfs_encrypted_volume_is_rejected() {
    let mut img = load("apfs");
    // Clear APFS_FS_UNENCRYPTED (bit 0 of apfs_fs_flags @264)
    let n = patch_apfs(&mut img, b"APSB", |b| b[264] &= !1);
    assert!(n > 0);
    match probe(Arc::new(MemDevice(img))) {
        Err(ImageError::Encrypted(msg)) => assert!(msg.contains("Data"), "{msg}"),
        other => panic!(
            "expected Encrypted, got {:?}",
            other.map(|o| o.map(|f| f.kind()))
        ),
    }
}

#[test]
fn apfs_multiple_volumes_get_prefixes() {
    let mut img = load("apfs");
    // nx_fs_oid[1] = nx_fs_oid[0]: the same volume registered a second time (mkapfs
    // can only create one volume); equal names are made unique with `-<index>`
    let n = patch_apfs(&mut img, b"NXSB", |b| {
        let oid: [u8; 8] = b[184..192].try_into().unwrap();
        b[192..200].copy_from_slice(&oid);
        b[180..184].copy_from_slice(&2u32.to_le_bytes()); // nx_max_file_systems
    });
    assert!(n > 0);
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    let paths: Vec<&str> = fs.entries().iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"Data/hello.txt"), "{paths:?}");
    assert!(paths.contains(&"Data-1/hello.txt"), "{paths:?}");
    assert!(!paths.contains(&"hello.txt"));
    assert_eq!(
        read_all(fs.as_ref(), "Data-1/dir1/dir2/nested.txt"),
        b"nested file\n"
    );
}

// --- decmpfs (transparent compression) ---------------------------------------------------
// The images contain cmp/* with real decmpfs attributes and resource forks written by the kernel
// driver (scripts/extras.py decmpfs). Linux cannot set UF_COMPRESSED; the test
// does that by patching the inode (APFS, with a new checksum) or the catalog entry.

const UF_COMPRESSED: u8 = 0x20;

fn inode_of(img: &[u8], path: &str) -> u64 {
    let fs = probe(Arc::new(MemDevice(img.to_vec()))).unwrap().unwrap();
    let e = fs
        .entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"));
    e.inode.as_ref().unwrap().parse().unwrap()
}

/// `with_rsrc`: cmp/rsrc.bin (type 4, resource fork) present – only APFS, because Linux cannot
/// write HFS+ resource forks (there the unit test in decmpfs.rs covers type 4).
fn check_decmpfs(img: Vec<u8>, with_rsrc: bool) {
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    let size = |p: &str| fs.entries().iter().find(|e| e.path == p).map(|e| e.size);
    let inline = b"compressed inline data\n".repeat(20);
    let rsrc: Vec<u8> = (0..150_000u32)
        .map(|i| ((i * 7) + (i / 300)) as u8)
        .collect();
    assert_eq!(size("cmp/inline.txt"), Some(inline.len() as u64));
    assert_eq!(read_all(fs.as_ref(), "cmp/inline.txt"), inline);
    if with_rsrc {
        assert_eq!(size("cmp/rsrc.bin"), Some(150_000));
        assert_eq!(
            sha256(&read_all(fs.as_ref(), "cmp/rsrc.bin")),
            sha256(&rsrc)
        );
        let mut r = fs.open("cmp/rsrc.bin").unwrap();
        r.seek(SeekFrom::Start(131_070)).unwrap();
        let mut b = [0u8; 4];
        r.read_exact(&mut b).unwrap();
        assert_eq!(&b, &rsrc[131_070..131_074]);
    }
    // Damaged LZFSE stream (`bvx2junk`): the size from the header, opening reports the damage.
    assert_eq!(size("cmp/lzfse.bin"), Some(10));
    assert!(matches!(
        fs.open("cmp/lzfse.bin"),
        Err(ImageError::Corrupt { .. })
    ));
}

#[test]
fn apfs_decmpfs() {
    let mut img = load("apfs");
    for name in ["inline.txt", "rsrc.bin", "lzfse.bin"] {
        let ino = inode_of(&img, &format!("cmp/{name}"));
        let mut patched = 0;
        for blk in img.as_chunks_mut::<4096>().0 {
            let ty = u32::from_le_bytes(blk[24..28].try_into().unwrap()) & 0xFFFF;
            let flags = u16::from_le_bytes([blk[32], blk[33]]);
            let sealed = fletcher64(&blk[8..]) == u64::from_le_bytes(blk[..8].try_into().unwrap());
            // valid leaf node with variable keys (file system tree)
            if !(ty == 2 || ty == 3) || flags & 0x2 == 0 || flags & 0x4 != 0 || !sealed {
                continue;
            }
            let nkeys = u32::from_le_bytes(blk[36..40].try_into().unwrap()) as usize;
            let toc = 56 + u16::from_le_bytes([blk[40], blk[41]]) as usize;
            let keys = toc + u16::from_le_bytes([blk[42], blk[43]]) as usize;
            let vals_end = if flags & 1 != 0 { 4096 - 40 } else { 4096 };
            for i in 0..nkeys {
                let t = toc + i * 8;
                let k = keys + u16::from_le_bytes([blk[t], blk[t + 1]]) as usize;
                let v = vals_end - u16::from_le_bytes([blk[t + 4], blk[t + 5]]) as usize;
                if u64::from_le_bytes(blk[k..k + 8].try_into().unwrap()) == (3 << 60) | ino {
                    blk[v + 68] |= UF_COMPRESSED; // bsd_flags
                    patched += 1;
                }
            }
            if patched > 0 {
                reseal(blk);
            }
        }
        assert!(patched > 0, "inode {ino} not found");
    }
    check_decmpfs(img, true);
}

fn hfs_decmpfs(image: &str) {
    let mut img = load(image);
    for name in ["inline.txt", "lzfse.bin"] {
        let id = inode_of(&img, &format!("cmp/{name}")) as u32;
        // Catalog file record: recordType 2, reserved1 0, fileID, data fork size 0
        let pos = (0..img.len() - 248)
            .step_by(2)
            .find(|&p| {
                img[p..p + 2] == [0, 2]
                    && img[p + 4..p + 8] == [0; 4]
                    && img[p + 8..p + 12] == id.to_be_bytes()
                    && img[p + 88..p + 96] == [0; 8]
            })
            .unwrap_or_else(|| panic!("catalog entry {id} not found"));
        img[pos + 41] |= UF_COMPRESSED; // BSD ownerFlags
    }
    check_decmpfs(img, false);
}

#[test]
fn hfsplus_decmpfs() {
    hfs_decmpfs("hfsplus");
}

#[test]
fn hfsx_decmpfs() {
    hfs_decmpfs("hfsx");
}

#[test]
fn unknown_data_is_not_a_file_system() {
    assert!(
        probe(Arc::new(MemDevice(vec![0u8; 65536])))
            .unwrap()
            .is_none()
    );
    assert!(
        probe(Arc::new(MemDevice(vec![0x5Au8; 100])))
            .unwrap()
            .is_none()
    );
}

// --- Hostile input (regressions) ---------------------------------------------------------

/// An HFS wrapper whose embedded "HFS+" starts at offset 0 contains itself.
/// `open` used to recurse endlessly (stack overflow, process abort).
#[test]
fn hfs_wrapper_pointing_to_itself_is_rejected() {
    let mut img = vec![0u8; 8192];
    let mdb = 1024;
    img[mdb..mdb + 2].copy_from_slice(&0x4244u16.to_be_bytes()); // drSigWord "BD"
    img[mdb + 0x14..mdb + 0x18].copy_from_slice(&512u32.to_be_bytes()); // drAlBlkSiz
    img[mdb + 0x7C..mdb + 0x7E].copy_from_slice(&0x482Bu16.to_be_bytes()); // drEmbedSigWord
    img[mdb + 0x80..mdb + 0x82].copy_from_slice(&16u16.to_be_bytes()); // blockCount, Start 0
    assert!(matches!(
        probe(Arc::new(MemDevice(img))),
        Err(ImageError::Corrupt { .. })
    ));
}

fn find_utf16(img: &[u8], s: &str) -> Vec<usize> {
    let pat: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    (0..img.len() - pat.len())
        .filter(|&p| img[p..p + pat.len()] == pat[..])
        .collect()
}

/// Names of alternate data streams come from the image; `/` and `..` in them must not
/// produce path segments (entry paths are free of `..` by contract).
#[test]
fn ntfs_stream_name_cannot_inject_path_segments() {
    let mut img = load("ntfs");
    let hits = find_utf16(&img, "secret");
    assert!(!hits.is_empty());
    let evil: Vec<u8> = "../../".encode_utf16().flat_map(u16::to_le_bytes).collect();
    for p in hits {
        img[p..p + evil.len()].copy_from_slice(&evil);
    }
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    assert!(fs.entries().iter().any(|e| e.path == "hello.txt"));
    assert!(!fs.entries().iter().any(|e| e.path == "hello.txt:secret"));
    for e in fs.entries() {
        assert_eq!(
            flown6_image::normalize_path(&e.path).as_deref(),
            Some(e.path.as_str()),
            "path {}",
            e.path
        );
    }
}

/// exFAT has no sparse files: a DataLength beyond the cluster heap is broken
/// and must not be readable as a file of 2^62 zeros.
#[test]
fn exfat_oversized_file_is_rejected() {
    let mut img = load("exfat");
    let mut n = 0;
    for p in (0..img.len() - 32).step_by(32) {
        let le = |o: usize| u64::from_le_bytes(img[p + o..p + o + 8].try_into().unwrap());
        // Stream extension of hello.txt: ValidDataLength = DataLength = 16
        if img[p] == 0xC0 && le(8) == 16 && le(24) == 16 {
            img[p + 24..p + 32].copy_from_slice(&(1u64 << 62).to_le_bytes());
            n += 1;
        }
    }
    assert!(n > 0);
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    assert!(matches!(
        fs.open("hello.txt"),
        Err(ImageError::Corrupt { .. })
    ));
    assert_eq!(
        read_all(fs.as_ref(), "dir1/dir2/nested.txt"),
        b"nested file\n"
    );
}

/// The same for HFS+: a fork cannot be larger than the volume.
#[test]
fn hfsplus_oversized_fork_is_rejected() {
    let mut img = load("hfsplus");
    let id = inode_of(&img, "hello.txt") as u32;
    let pos = (0..img.len() - 248)
        .step_by(2)
        .find(|&p| {
            img[p..p + 2] == [0, 2]
                && img[p + 8..p + 12] == id.to_be_bytes()
                && img[p + 88..p + 96] == 16u64.to_be_bytes()
        })
        .expect("catalog entry of hello.txt");
    img[pos + 88..pos + 96].copy_from_slice(&(1u64 << 60).to_be_bytes());
    let fs = probe(Arc::new(MemDevice(img))).unwrap().unwrap();
    assert!(matches!(
        fs.open("hello.txt"),
        Err(ImageError::Corrupt { .. })
    ));
    assert_eq!(
        read_all(fs.as_ref(), "dir1/dir2/nested.txt"),
        b"nested file\n"
    );
}

/// `allocated()` (for skipping completely empty huge files, ADR 0008) returns
/// only the allocated bytes for sparse files.
#[test]
fn allocated_counts_only_mapped_blocks() {
    for image in ["ext4", "ext2", "f2fs", "apfs"] {
        let fs = open_fs(image);
        let far = fs.allocated("far.bin");
        if fs.entries().iter().any(|e| e.path == "far.bin") {
            assert_eq!(far, Some(4 * 4096), "{image}: far.bin");
        }
        let sparse = fs.allocated("sparse.bin").unwrap();
        // (the F2FS image contains sparse.bin without holes)
        assert!(
            (8 * 4096..=1_052_672).contains(&sparse),
            "{image}: sparse.bin {sparse}"
        );
        let big = fs.allocated("big.bin").unwrap();
        assert!((300_000..=304_128).contains(&big), "{image}: big.bin {big}");
        assert_eq!(fs.allocated("does/not/exist"), None, "{image}");
    }
}

// --- Fuzz-like negative tests -------------------------------------------------------------

/// Device with overlay (flipped bytes) and truncation, without copying the image.
struct Mutated {
    base: Arc<Vec<u8>>,
    len: usize,
    flips: Vec<(usize, u8)>,
}

impl BlockDevice for Mutated {
    fn size(&self) -> u64 {
        self.len as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(off) = usize::try_from(offset) else {
            return Ok(0);
        };
        if off >= self.len {
            return Ok(0);
        }
        let n = buf.len().min(self.len - off);
        buf[..n].copy_from_slice(&self.base[off..off + n]);
        for &(p, v) in &self.flips {
            if p >= off && p < off + n {
                buf[p - off] ^= v;
            }
        }
        Ok(n)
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

/// Reads all files (bounded); errors are allowed, panics are not.
fn exercise(dev: Arc<dyn BlockDevice>) {
    let Ok(Some(fs)) = probe(dev) else { return };
    let mut budget: u64 = 64 << 20;
    let mut buf = vec![0u8; 65536];
    for e in fs.entries().iter().take(2000) {
        let Ok(mut r) = fs.open(&e.path) else {
            continue;
        };
        let mut file_budget: u64 = 4 << 20;
        while file_budget > 0 && budget > 0 {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    file_budget = file_budget.saturating_sub(n as u64);
                    budget = budget.saturating_sub(n as u64);
                }
            }
        }
    }
}

fn fuzz(image: &'static str, iterations: usize) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = Arc::new(load(image));
        // Prefer metadata: skip empty and uniform sectors as well as the big.bin pattern.
        let targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| {
                let b = &base[s * 512..(s + 1) * 512];
                let uniform = b.iter().all(|&x| x == b[0]);
                let pattern = b
                    .windows(2)
                    .filter(|w| matches!(w[1].wrapping_sub(w[0]), 31 | 32))
                    .count()
                    > 400;
                !uniform && !pattern
            })
            .collect();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ image.len() as u64);
        for frac in [0usize, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89] {
            let len = base.len() * frac / 100;
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len,
                flips: vec![],
            }));
        }
        for _ in 0..iterations {
            let n = 1 + (rng.next() % 16) as usize;
            let flips = (0..n)
                .map(|_| {
                    let s = targets[(rng.next() % targets.len() as u64) as usize];
                    (
                        s * 512 + (rng.next() % 512) as usize,
                        1u8 << (rng.next() % 8),
                    )
                })
                .collect();
            exercise(Arc::new(Mutated {
                base: base.clone(),
                len: base.len(),
                flips,
            }));
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("{image}: fuzz run hangs or crashed"));
}

/// APFS variant: bit flips in checksum-protected objects, then Fletcher-64 recomputed
/// – so the errors reach the parsers instead of only the checksum check.
#[test]
fn fuzz_apfs_resealed() {
    let n = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300usize);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = load("apfs");
        let objects: Vec<usize> = (0..base.len() / 4096)
            .filter(|&b| {
                let blk = &base[b * 4096..(b + 1) * 4096];
                blk[..8] != [0; 8]
                    && fletcher64(&blk[8..]) == u64::from_le_bytes(blk[..8].try_into().unwrap())
            })
            .collect();
        let mut rng = Rng(0xA9F5_0123_4567_89AB);
        for _ in 0..n {
            let mut img = base.clone();
            for _ in 0..1 + rng.next() % 4 {
                let b = objects[(rng.next() % objects.len() as u64) as usize];
                let off = b * 4096 + 8 + (rng.next() % 4088) as usize;
                img[off] ^= 1 << (rng.next() % 8);
                reseal(&mut img[b * 4096..(b + 1) * 4096]);
            }
            exercise(Arc::new(MemDevice(img)));
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .unwrap_or_else(|_| panic!("apfs: fuzz run hangs or crashed"));
}

macro_rules! fuzz_tests {
    ($($name:ident: $img:literal,)*) => {
        $(
            #[test]
            fn $name() {
                // FLOWN6_FUZZ_ITERS allows longer runs (e.g. 20000 in release mode).
                let n = std::env::var("FLOWN6_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
                fuzz($img, n);
            }
        )*
    };
}

fuzz_tests! {
    fuzz_ext4: "ext4",
    fuzz_ext2: "ext2",
    fuzz_f2fs: "f2fs",
    fuzz_fat12: "fat12",
    fuzz_fat16: "fat16",
    fuzz_fat32: "fat32",
    fuzz_exfat: "exfat",
    fuzz_ntfs: "ntfs",
    fuzz_hfsplus: "hfsplus",
    fuzz_hfsx: "hfsx",
    fuzz_apfs: "apfs",
}
