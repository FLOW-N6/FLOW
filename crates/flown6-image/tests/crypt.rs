//! Encrypted volumes: LUKS1/LUKS2 test images (created with cryptsetup, see
//! tests/data/README.md) and optionally a real BitLocker disk.

#![allow(clippy::unwrap_used)]

use flown6_image::crypt::Keys;
use flown6_image::open_image_with;
use std::path::PathBuf;

/// Real disk: `FLOWN6_TEST_BITLOCKER=<image> FLOWN6_TEST_BITLOCKER_KEY=password:… cargo test -- --ignored`.
#[test]
#[ignore]
fn real_bitlocker_image() {
    let Ok(path) = std::env::var("FLOWN6_TEST_BITLOCKER") else {
        return;
    };
    let key = std::env::var("FLOWN6_TEST_BITLOCKER_KEY").expect("FLOWN6_TEST_BITLOCKER_KEY");
    let none = open_image_with(&PathBuf::from(&path), &Keys::default());
    assert!(none.is_err(), "not readable without a key");
    let keys = Keys::parse_all(&[key]).unwrap();
    let t = std::time::Instant::now();
    let img = open_image_with(&PathBuf::from(&path), &keys).unwrap();
    eprintln!(
        "{} – {} files in {:?}",
        img.kind(),
        img.entries().len(),
        t.elapsed()
    );
    for e in img.entries().iter().take(30) {
        eprintln!("  {} {}", e.path, e.size);
    }
    eprintln!("{:#?}", img.encrypted());
    assert!(img.kind().contains("bitlocker"));
    // Regular files must have meaningful content (image signatures or similar).
    use std::io::Read;
    for e in img
        .entries()
        .iter()
        .filter(|e| !e.path.contains('$') && e.size > 16)
        .take(5)
    {
        let mut head = [0u8; 16];
        img.open(&e.path).unwrap().read_exact(&mut head).unwrap();
        eprintln!("  {} → {:02x?}", e.path, &head[..12]);
    }
    assert!(!img.entries().is_empty());
}

fn unpack(name: &str) -> (tempfile::TempDir, PathBuf) {
    use std::io::Read;
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/crypt")
        .join(format!("{name}.img.gz"));
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(&src).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join(format!("{name}.img"));
    std::fs::write(&p, out).unwrap();
    (dir, p)
}

fn check_luks(name: &str, scheme: &str) {
    use flown6_image::ImageError;
    use std::io::Read;
    let (_d, p) = unpack(name);
    match open_image_with(&p, &Keys::default()) {
        Err(ImageError::Encrypted(m)) => assert!(m.contains(scheme), "{m}"),
        Err(e) => panic!("{name}: {e}"),
        Ok(_) => panic!("{name}: opened without a key"),
    }
    let wrong = Keys::parse_all(&["password:falsch"]).unwrap();
    assert!(matches!(
        open_image_with(&p, &wrong),
        Err(ImageError::KeyRejected(_))
    ));
    let keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let img = open_image_with(&p, &keys).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(img.kind().starts_with("raw+"), "{}", img.kind());
    assert!(
        img.kind().contains(&scheme.to_lowercase()),
        "{}",
        img.kind()
    );
    let mut s = String::new();
    img.open("readme.txt")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "hallo buddler luks\n");
    let enc = img.encrypted();
    assert_eq!(enc.len(), 1);
    assert!(enc[0].unlocked);
    assert_eq!(enc[0].unlocked_with.as_deref(), Some("password"));
    // Keyfile with the same content as the password.
    let dir = tempfile::tempdir().unwrap();
    let kf = dir.path().join("key");
    std::fs::write(&kf, "buddler-test").unwrap();
    let keys = Keys::parse_all(&[format!("keyfile:{}", kf.display())]).unwrap();
    assert!(open_image_with(&p, &keys).is_ok());
}

/// LUKS volume in a GPT partition of type "Linux LUKS" (as e.g. Fedora and systemd-repart
/// create it): readable with a key, `Encrypted` without one. Previously the type check
/// rejected the partition before the key was tried.
#[test]
fn luks_in_gpt_partition_of_type_luks() {
    use flown6_image::ImageError;
    use std::io::Read;
    let (dir, p) = unpack("luks1");
    let vol = std::fs::read(&p).unwrap();
    let sectors = vol.len().div_ceil(512);
    let first = 64usize;
    let mut img = vec![0u8; (first + sectors + 34) * 512];
    img[446 + 4] = 0xEE;
    img[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    let last = (first + sectors + 33) as u32;
    img[446 + 12..446 + 16].copy_from_slice(&last.to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;
    // One entry: type CA7D7CCB-63ED-4C53-861C-1742536059CC, name "crypt".
    let e = &mut img[1024..1024 + 128];
    e[..16].copy_from_slice(&[
        0xCB, 0x7C, 0x7D, 0xCA, 0xED, 0x63, 0x53, 0x4C, 0x86, 0x1C, 0x17, 0x42, 0x53, 0x60, 0x59,
        0xCC,
    ]);
    e[32..40].copy_from_slice(&(first as u64).to_le_bytes());
    e[40..48].copy_from_slice(&((first + sectors - 1) as u64).to_le_bytes());
    for (k, u) in "crypt".encode_utf16().enumerate() {
        e[56 + 2 * k..58 + 2 * k].copy_from_slice(&u.to_le_bytes());
    }
    let mut h = vec![0u8; 92];
    h[..8].copy_from_slice(b"EFI PART");
    h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    h[12..16].copy_from_slice(&92u32.to_le_bytes());
    h[72..80].copy_from_slice(&2u64.to_le_bytes());
    h[80..84].copy_from_slice(&128u32.to_le_bytes());
    h[84..88].copy_from_slice(&128u32.to_le_bytes());
    let mut c = flate2::Crc::new();
    c.update(&img[1024..1024 + 128 * 128]);
    h[88..92].copy_from_slice(&c.sum().to_le_bytes());
    let mut c = flate2::Crc::new();
    c.update(&h);
    h[16..20].copy_from_slice(&c.sum().to_le_bytes());
    img[512..604].copy_from_slice(&h);
    img[first * 512..first * 512 + vol.len()].copy_from_slice(&vol);
    let disk = dir.path().join("disk.img");
    std::fs::write(&disk, img).unwrap();

    assert!(matches!(
        open_image_with(&disk, &Keys::default()),
        Err(ImageError::Encrypted(_))
    ));
    let keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let src = open_image_with(&disk, &keys).unwrap();
    assert!(src.kind().starts_with("raw+gpt+luks1+"), "{}", src.kind());
    let mut s = String::new();
    src.open("crypt/readme.txt")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "hallo buddler luks\n");
    let enc = src.encrypted();
    assert_eq!(enc.len(), 1);
    assert_eq!(enc[0].location, "p1");
    assert!(enc[0].unlocked);
}

#[test]
fn luks1_xts_pbkdf2_sha256() {
    check_luks("luks1", "LUKS1");
}

#[test]
fn luks1_cbc_essiv_sha1() {
    check_luks("luks1-essiv", "LUKS1");
}

#[test]
fn luks2_argon2id_4k_sectors() {
    check_luks("luks2", "LUKS2");
}

/// Damaged LUKS headers (fixed seed): random bytes of header, JSON area and key slot area
/// overwritten, then opened with the right password and every file read. Expected: no panic,
/// no hang (the PBKDF2 iteration fields of LUKS1 are kept, otherwise a single mutation can
/// cost hours of key derivation).
#[test]
fn luks_damaged_headers_never_panic() {
    use std::io::Read;
    let keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let iters: usize = std::env::var("FLOWN6_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    for name in ["luks1", "luks2"] {
        let (dir, p) = unpack(name);
        let orig = std::fs::read(&p).unwrap();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ name.len() as u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in 0..iters {
            let mut img = orig.clone();
            // LUKS1 header + first key material, or LUKS2 binary header + JSON.
            let span = if name == "luks1" { 8192 } else { 32768 };
            for _ in 0..1 + next() % 8 {
                let at = (next() as usize) % span;
                img[at] = next() as u8;
            }
            if name == "luks1" {
                // Keep the iteration counts of the digest and of the 8 key slots.
                img[164..168].copy_from_slice(&orig[164..168]);
                for s in 0..8 {
                    let o = 208 + 48 * s + 4;
                    img[o..o + 4].copy_from_slice(&orig[o..o + 4]);
                }
            }
            let q = dir.path().join(format!("{name}-{i}.img"));
            std::fs::write(&q, &img).unwrap();
            let t = std::time::Instant::now();
            if let Ok(src) = open_image_with(&q, &keys) {
                let paths: Vec<String> = src.entries().iter().map(|e| e.path.clone()).collect();
                for path in paths {
                    if let Ok(mut r) = src.open(&path) {
                        let mut v = Vec::new();
                        let _ = r.read_to_end(&mut v);
                    }
                }
            }
            assert!(
                t.elapsed() < std::time::Duration::from_secs(30),
                "{name} variant {i} took {:?}",
                t.elapsed()
            );
            std::fs::remove_file(&q).unwrap();
        }
    }
}
