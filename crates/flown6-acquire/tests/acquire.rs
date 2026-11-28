//! Acquisitions checked against the readers from `flown6-image` (byte by byte), libewf (`ewfverify`, if
//! installed) and a source with simulated read errors.
#![allow(clippy::unwrap_used)]

use flown6_acquire::source::{Source, SourceInfo};
use flown6_acquire::{Compression, Format, Options, Repair, acquire, acquire_from};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Test data: well compressible and random ranges, zero blocks.
fn data(len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for (i, b) in v.iter_mut().enumerate() {
        let zone = (i / (256 << 10)) % 4;
        *b = match zone {
            0 => (i % 251) as u8,
            1 => {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            }
            2 => 0,
            _ => b"FLOWN6."[i % 7],
        };
    }
    v
}

fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn read_back(first: &Path) -> Vec<u8> {
    let c = flown6_image::open_container(first).unwrap();
    let flown6_image::Container::Block { device, .. } = c else {
        panic!("no block image");
    };
    let mut v = vec![0u8; device.size() as usize];
    device.read_exact_at(0, &mut v).unwrap();
    v
}

fn quiet() -> impl FnMut(flown6_acquire::Event) {
    |_| {}
}

fn have(tool: &str) -> bool {
    std::process::Command::new(tool).arg("-V").output().is_ok()
}

fn opts(src: PathBuf, target: PathBuf, f: Format) -> Options {
    let mut o = Options::new(src, target, f);
    o.metadata.case_number = "2026-0815".into();
    o.metadata.evidence_number = "A1".into();
    o.metadata.examiner = "Prüferin Test".into();
    o.metadata.description = "Testdatenträger".into();
    o
}

#[test]
fn file_to_all_formats_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(5 << 20);
    let src = dir.path().join("quelle.bin");
    std::fs::write(&src, &d).unwrap();
    let cancel = AtomicBool::new(false);
    for (f, comp, seg) in [
        (Format::E01, Compression::Fast, None),
        (Format::E01, Compression::None, None),
        (Format::E01, Compression::Best, Some(16u64 << 20)),
        (Format::E01, Compression::Fast, Some(0)),
        (Format::Aff4, Compression::Snappy, None),
        (Format::Aff4, Compression::Lz4, None),
        (Format::Aff4, Compression::Deflate, None),
        (Format::Aff4, Compression::None, None),
        (Format::Raw, Compression::None, None),
        (Format::Raw, Compression::None, Some(2 << 20)),
    ] {
        let name = format!("img-{}-{}-{:?}", f.as_str(), comp.as_str(), seg);
        let mut o = opts(src.clone(), dir.path().join(&name), f);
        o.compression = comp;
        o.segment_size = seg;
        let r = acquire(&o, &mut quiet(), &cancel).unwrap();
        assert_eq!(r.state, "done", "{name}: {:?}", r.error);
        assert_eq!(r.verification.ok, Some(true), "{name}");
        // Read past the file cache, or (file system without uncached reads) with a note.
        assert!(r.verification.uncached.is_some(), "{name}");
        assert_eq!(r.hashes.as_ref().unwrap().sha256, sha256(&d), "{name}");
        let first = PathBuf::from(&r.target.files[0]);
        assert_eq!(read_back(&first), d, "{name}");
        if seg == Some(0) {
            assert_eq!(r.target.files.len(), 1, "{name}: {:?}", r.target.files);
        }
        if f == Format::Raw && seg.is_some() {
            assert_eq!(r.target.files.len(), 3, "{name}: {:?}", r.target.files);
        }
        assert!(
            dir.path().join(format!("{name}.acquire.json")).is_file(),
            "{name}"
        );
        if f == Format::E01 && have("ewfverify") {
            let out = std::process::Command::new("ewfverify")
                .arg("-q")
                .arg(&first)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "ewfverify {name}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let info = std::process::Command::new("ewfinfo")
                .arg(&first)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&info.stdout);
            assert!(text.contains("2026-0815"), "ewfinfo {name}: {text}");
            assert!(
                text.contains("Prüferin Test") || text.contains("Pr"),
                "ewfinfo {name}: {text}"
            );
        }
    }
}

/// The report records the compression and segment size actually written, not the requested ones.
#[test]
fn report_records_effective_compression_and_segment_size() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    std::fs::write(&src, data(1 << 20)).unwrap();
    let cancel = AtomicBool::new(false);
    // A compression the format does not have is refused before anything is read.
    let mut o = opts(src.clone(), dir.path().join("x"), Format::E01);
    o.compression = Compression::Lz4;
    assert!(acquire(&o, &mut quiet(), &cancel).is_err());
    let mut o = opts(src.clone(), dir.path().join("e"), Format::E01);
    o.compression = Compression::Fast;
    o.segment_size = Some(1024);
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.target.compression, "fast");
    assert_eq!(r.target.segment_size, Some(16 << 20));
    assert!(
        r.warnings.iter().any(|w| w.contains("minimum")),
        "{:?}",
        r.warnings
    );
    let mut o = opts(src, dir.path().join("a"), Format::Aff4);
    o.compression = Compression::Best;
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.target.compression, "deflate");
}

#[test]
fn e01_segments_and_odd_size_padding() {
    let dir = tempfile::tempdir().unwrap();
    // not divisible by 512
    let d = data((40 << 20) + 300);
    let src = dir.path().join("q.bin");
    std::fs::write(&src, &d).unwrap();
    let mut o = opts(src, dir.path().join("seg"), Format::E01);
    o.compression = Compression::None;
    o.segment_size = Some(16 << 20);
    let r = acquire(&o, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert!(r.target.files.len() >= 3, "{:?}", r.target.files);
    assert_eq!(r.media_size % 512, 0);
    let back = read_back(&PathBuf::from(&r.target.files[0]));
    assert_eq!(&back[..d.len()], &d[..]);
    assert!(back[d.len()..].iter().all(|b| *b == 0));
    if have("ewfverify") {
        let out = std::process::Command::new("ewfverify")
            .arg("-q")
            .arg(&r.target.files[0])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Source with broken sectors (always), flaky sectors (the first `flaky` attempts fail)
/// and optionally a zone that reads only very slowly.
struct Faulty {
    info: SourceInfo,
    data: Vec<u8>,
    bad: HashSet<u64>,
    flaky: std::collections::HashMap<u64, u32>,
}

impl Faulty {
    fn new(
        data: Vec<u8>,
        bad: impl IntoIterator<Item = u64>,
        flaky: impl IntoIterator<Item = u64>,
    ) -> Faulty {
        Faulty {
            info: SourceInfo {
                path: "/dev/sim".into(),
                kind: "disk".into(),
                size: data.len() as u64,
                sector_size: 512,
                model: Some("Simulated disk".into()),
                serial: Some("SIM-0001".into()),
                read_only: Some(true),
                ..SourceInfo::default()
            },
            data,
            bad: bad.into_iter().collect(),
            flaky: flaky.into_iter().map(|s| (s, 2)).collect(),
        }
    }
}

impl Source for Faulty {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let first = offset / 512;
        let last = (offset + buf.len() as u64).div_ceil(512);
        for s in first..last {
            if self.bad.contains(&s) {
                return Err(io::Error::other("I/O error (simulated)"));
            }
            if let Some(n) = self.flaky.get_mut(&s)
                && *n > 0
            {
                *n -= 1;
                return Err(io::Error::other("I/O error (transient)"));
            }
        }
        buf.copy_from_slice(&self.data[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
}

fn expected_with_holes(d: &[u8], bad: &[u64]) -> Vec<u8> {
    let mut e = d.to_vec();
    for s in bad {
        let o = (*s * 512) as usize;
        e[o..o + 512].fill(0);
    }
    e
}

#[test]
fn few_bad_sectors_stay_in_stream_mode() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(4 << 20);
    let bad = vec![100u64, 101, 4000, 8191];
    let flaky = vec![2048u64, 5000];
    for f in [Format::E01, Format::Aff4, Format::Raw] {
        let mut src = Faulty::new(d.clone(), bad.clone(), flaky.clone());
        let o = opts(
            PathBuf::from("/dev/sim"),
            dir.path().join(format!("few-{}", f.as_str())),
            f,
        );
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "done", "{f:?}: {:?}", r.error);
        assert_eq!(r.repair.level, 1, "{f:?}");
        assert_eq!(r.repair.bad_sectors, 4, "{f:?}: {:?}", r.repair.bad_ranges);
        assert_eq!(
            r.repair.bad_ranges,
            vec![(100 * 512, 1024), (4000 * 512, 512), (8191 * 512, 512)]
        );
        assert!(r.repair.stats.recovered_sectors >= 1 || r.repair.stats.read_errors > 0);
        let exp = expected_with_holes(&d, &bad);
        assert_eq!(r.hashes.as_ref().unwrap().sha256, sha256(&exp), "{f:?}");
        assert_eq!(read_back(&PathBuf::from(&r.target.files[0])), exp, "{f:?}");
        // The hashes stored in the container match what a reader returns (AFF4: unreadable
        // ranges map to aff4:Zero, ADR 0021 addendum 2026-11-26).
        assert_eq!(r.verification.ok, Some(true), "{f:?}: {:?}", r.verification);
        if f == Format::E01 && have("ewfinfo") {
            let out = std::process::Command::new("ewfinfo")
                .arg("-e")
                .arg(&r.target.files[0])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                text.contains("4000") || text.contains("errors"),
                "ewfinfo -e: {text}"
            );
            let v = std::process::Command::new("ewfverify")
                .arg("-q")
                .arg(&r.target.files[0])
                .output()
                .unwrap();
            assert!(
                v.status.success(),
                "{}{}",
                String::from_utf8_lossy(&v.stdout),
                String::from_utf8_lossy(&v.stderr)
            );
        }
    }
}

#[test]
fn damaged_zone_escalates_to_rescue() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(8 << 20);
    // 2 MiB zone with 300 consecutive broken sectors and scattered errors.
    let mut bad: Vec<u64> = (6000..6300).collect();
    bad.extend([10u64, 12000, 16000]);
    for f in [Format::E01, Format::Aff4, Format::Raw] {
        let mut src = Faulty::new(d.clone(), bad.clone(), [9000u64]);
        let o = opts(
            PathBuf::from("/dev/sim"),
            dir.path().join(format!("zone-{}", f.as_str())),
            f,
        );
        let mut log = Vec::new();
        let r = acquire_from(
            &o,
            &mut src,
            &mut |e| {
                if let flown6_acquire::Event::Log { message } = e {
                    log.push(message);
                }
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(r.state, "done", "{f:?}: {:?}\n{}", r.error, log.join("\n"));
        assert!(r.repair.level >= 2, "{f:?}: {:?}", r.repair.stats.levels);
        assert_eq!(
            r.repair.bad_sectors,
            bad.len() as u64,
            "{f:?}: {:?}",
            r.repair.bad_ranges
        );
        let exp = expected_with_holes(&d, &bad);
        assert_eq!(r.hashes.as_ref().unwrap().sha256, sha256(&exp), "{f:?}");
        assert_eq!(read_back(&PathBuf::from(&r.target.files[0])), exp, "{f:?}");
        assert!(
            r.repair
                .map_file
                .as_ref()
                .is_some_and(|m| Path::new(m).is_file()),
            "{f:?}"
        );
        if f != Format::Raw {
            // Intermediate image removed after successful conversion.
            assert!(
                !dir.path()
                    .join(format!("zone-{}.rescue.raw", f.as_str()))
                    .exists()
            );
        }
        if f == Format::E01 && have("ewfverify") {
            let v = std::process::Command::new("ewfverify")
                .arg("-q")
                .arg(&r.target.files[0])
                .output()
                .unwrap();
            assert!(
                v.status.success(),
                "{}{}",
                String::from_utf8_lossy(&v.stdout),
                String::from_utf8_lossy(&v.stderr)
            );
        }
    }
}

#[test]
fn repair_off_fails_on_first_error() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(1 << 20);
    let mut src = Faulty::new(d, [50u64], []);
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("off"),
        Format::E01,
    );
    o.repair = Repair::Off;
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "failed");
    assert!(
        !dir.path().join("off.E01").exists(),
        "incomplete image is not left behind"
    );
    assert!(dir.path().join("off.acquire.json").is_file());
}

#[test]
fn rescue_resume_after_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(6 << 20);
    let bad: Vec<u64> = vec![3000, 3001];
    let cancel = AtomicBool::new(false);
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("res"),
        Format::Aff4,
    );
    o.repair = Repair::Rescue;
    {
        let mut src = Faulty::new(d.clone(), bad.clone(), []);
        // Cancel as soon as the first rescue pass begins.
        let r = acquire_from(
            &o,
            &mut src,
            &mut |e| {
                if let flown6_acquire::Event::Log { message } = &e
                    && message.starts_with("Pass 1")
                {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(r.state, "cancelled");
    }
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(dir.path().join("res.rescue.map").is_file(), "{names:?}");
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    o.resume = true;
    let mut src = Faulty::new(d.clone(), bad.clone(), []);
    let r = acquire_from(&o, &mut src, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    let exp = expected_with_holes(&d, &bad);
    assert_eq!(read_back(&PathBuf::from(&r.target.files[0])), exp);
}

#[test]
fn convert_existing_image() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(3 << 20);
    let src = dir.path().join("q.bin");
    std::fs::write(&src, &d).unwrap();
    let cancel = AtomicBool::new(false);
    let r = acquire(
        &opts(src, dir.path().join("a"), Format::E01),
        &mut quiet(),
        &cancel,
    )
    .unwrap();
    // E01 → AFF4: the source is the image, the content stays the same.
    let r2 = acquire(
        &opts(
            PathBuf::from(&r.target.files[0]),
            dir.path().join("b"),
            Format::Aff4,
        ),
        &mut quiet(),
        &cancel,
    )
    .unwrap();
    assert_eq!(r2.state, "done", "{:?}", r2.error);
    assert_eq!(r2.source.kind, "image");
    assert_eq!(r2.hashes.unwrap().sha256, r.hashes.unwrap().sha256);
}

/// LUKS1 test image from flown6-image as "disk" (file): both (encrypted +
/// decrypted) and only decrypted (ADR 0023).
#[test]
fn encrypted_source_both_and_only() {
    use flown6_image::crypt::Keys;
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(
        std::fs::File::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../flown6-image/tests/data/crypt/luks1.img.gz"),
        )
        .unwrap(),
    )
    .read_to_end(&mut raw)
    .unwrap();
    let src = dir.path().join("disk.img");
    std::fs::write(&src, &raw).unwrap();
    let cancel = AtomicBool::new(false);

    // Without key: image as on the disk, encryption in the report.
    let o = opts(src.clone(), dir.path().join("plain"), Format::E01);
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done");
    assert_eq!(r.encryption.len(), 1);
    assert_eq!(r.encryption[0].scheme, "luks1");
    assert!(!r.encryption[0].unlocked);
    assert_eq!(r.hashes.unwrap().sha256, sha256(&raw));

    // Decrypted requested, but without key: input error.
    let mut o = opts(src.clone(), dir.path().join("x"), Format::E01);
    o.decrypt = flown6_acquire::Decrypt::Only;
    assert!(acquire(&o, &mut quiet(), &cancel).is_err());

    // Both.
    let mut o = opts(src.clone(), dir.path().join("both"), Format::E01);
    o.decrypt = flown6_acquire::Decrypt::Both;
    o.keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.hashes.as_ref().unwrap().sha256, sha256(&raw));
    let dec = r.related.iter().find(|x| x.role == "decrypted").unwrap();
    assert_eq!(dec.state, "done");
    let dec_file = PathBuf::from(&dec.files[0]);
    assert!(
        dec_file.ends_with("both-decrypted.E01"),
        "{}",
        dec_file.display()
    );
    // The decrypted image is readable without key and contains the file system.
    let img = flown6_image::open_image(&dec_file).unwrap();
    let mut s = String::new();
    img.open("readme.txt")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "hallo buddler luks\n");
    let dec_report: flown6_acquire::Report = serde_json::from_slice(
        &std::fs::read(dir.path().join("both-decrypted.acquire.json")).unwrap(),
    )
    .unwrap();
    assert!(dec_report.decrypted);
    assert_eq!(dec_report.verification.ok, Some(true));
    assert_eq!(dec_report.related[0].role, "encrypted");
    let txt = std::fs::read_to_string(dir.path().join("both.acquire.txt")).unwrap();
    assert!(txt.contains("unlocked with Password"), "{txt}");
    assert!(!txt.contains("buddler-test"));

    // Only decrypted, as raw: same size as the source.
    let mut o = opts(src.clone(), dir.path().join("only.raw"), Format::Raw);
    o.decrypt = flown6_acquire::Decrypt::Only;
    o.keys = Keys::parse_all(&["password:buddler-test"]).unwrap();
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert!(r.decrypted);
    let only = std::fs::read(dir.path().join("only.raw")).unwrap();
    assert_eq!(only.len(), raw.len());
    let img = flown6_image::open_image(&dir.path().join("only.raw")).unwrap();
    assert!(img.entry("readme.txt").is_some());
    for f in walk(dir.path()) {
        if f.extension().is_some_and(|e| e == "json" || e == "txt") {
            assert!(
                !std::fs::read_to_string(&f)
                    .unwrap()
                    .contains("buddler-test")
            );
        }
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect()
}

/// A raw image in segments as source: all segments, not only `.001`.
#[test]
fn split_raw_source_is_read_completely() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(3 << 20);
    for (i, part) in d.chunks(1 << 20).enumerate() {
        std::fs::write(dir.path().join(format!("q.{:03}", i + 1)), part).unwrap();
    }
    let o = opts(
        dir.path().join("q.001"),
        dir.path().join("ganz"),
        Format::E01,
    );
    let r = acquire(&o, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.source_size, d.len() as u64);
    assert_eq!(r.hashes.unwrap().sha256, sha256(&d));
}

/// If the conversion after a rescue fails, no half target image is left behind (the
/// raw intermediate image with the rescued data stays).
#[test]
fn failed_conversion_after_rescue_leaves_no_partial_target() {
    let dir = tempfile::tempdir().unwrap();
    // Random data: not compressible, the E01 needs a second segment.
    let mut x: u64 = 0x1234_5678_9ABC_DEF1;
    let d: Vec<u8> = (0..20usize << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let mut src = Faulty::new(d, [], []);
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("halb"),
        Format::E01,
    );
    o.compression = Compression::None;
    o.segment_size = Some(16 << 20);
    o.repair = Repair::Rescue;
    // A file appears under the second segment's name once the conversion has started (an
    // existing one is refused before the start): writing fails in the middle of it.
    let e02 = dir.path().join("halb.E02");
    let mut on = |e: flown6_acquire::Event| {
        if let flown6_acquire::Event::Phase { phase, .. } = e
            && phase == "convert"
        {
            std::fs::write(&e02, b"fremd").unwrap();
        }
    };
    let r = acquire_from(&o, &mut src, &mut on, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "failed");
    assert!(
        !dir.path().join("halb.E01").exists(),
        "incomplete image is not left behind"
    );
    assert_eq!(
        std::fs::read(dir.path().join("halb.E02")).unwrap(),
        b"fremd"
    );
    assert!(dir.path().join("halb.rescue.raw").is_file());
}

/// `--resume` does not overwrite a finished image or a finished report.
#[test]
fn resume_never_touches_a_finished_image() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(2 << 20);
    let cancel = AtomicBool::new(false);
    // Finished rescue as E01: the map stays, the intermediate image is gone.
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("fertig"),
        Format::E01,
    );
    o.repair = Repair::Rescue;
    let r = acquire_from(
        &o,
        &mut Faulty::new(d.clone(), [], []),
        &mut quiet(),
        &cancel,
    )
    .unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert!(dir.path().join("fertig.rescue.map").is_file());
    let report = std::fs::read(dir.path().join("fertig.acquire.json")).unwrap();
    o.resume = true;
    let again = acquire_from(
        &o,
        &mut Faulty::new(d.clone(), [], []),
        &mut quiet(),
        &cancel,
    );
    assert!(again.is_err(), "finished E01 is an input error");
    assert_eq!(
        std::fs::read(dir.path().join("fertig.acquire.json")).unwrap(),
        report
    );
    assert!(!dir.path().join("fertig.rescue.raw").exists());

    // A finished raw image without its own map (`<name>.map`) is not recreated as the working file of a
    // rescue, even if the map of another acquisition lies next to it.
    std::fs::write(dir.path().join("alt.raw"), b"fertiges Image").unwrap();
    std::fs::write(dir.path().join("alt.rescue.map"), b"# Mapfile\n").unwrap();
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("alt.raw"),
        Format::Raw,
    );
    o.resume = true;
    let r = acquire_from(&o, &mut Faulty::new(d, [], []), &mut quiet(), &cancel);
    assert!(r.is_err());
    assert_eq!(
        std::fs::read(dir.path().join("alt.raw")).unwrap(),
        b"fertiges Image"
    );
}

/// Source that permanently reports "device missing" for one sector, but can be reopened.
struct Vanishing {
    info: SourceInfo,
    data: Vec<u8>,
    gone: u64,
}

impl Source for Vanishing {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let first = offset / 512;
        let last = (offset + buf.len() as u64).div_ceil(512);
        if (first..last).contains(&self.gone) {
            return Err(io::Error::from_raw_os_error(6)); // ENXIO
        }
        buf.copy_from_slice(&self.data[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
}

/// The rescue does not hang in an endless loop if a range still reports "device missing"
/// after reopening: it counts as unreadable.
#[test]
fn rescue_terminates_when_a_sector_stays_gone() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(2 << 20);
    let mut src = Vanishing {
        info: SourceInfo {
            path: "/dev/sim".into(),
            kind: "disk".into(),
            size: d.len() as u64,
            sector_size: 512,
            ..SourceInfo::default()
        },
        data: d.clone(),
        gone: 700,
    };
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("weg.raw"),
        Format::Raw,
    );
    o.repair = Repair::Rescue;
    o.retries = Some(0);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.repair.bad_ranges, vec![(700 * 512, 512)]);
    assert_eq!(
        std::fs::read(dir.path().join("weg.raw")).unwrap(),
        expected_with_holes(&d, &[700])
    );
}

/// A map that does not match the source (different size) does not resume a rescue.
#[test]
fn resume_rejects_map_of_another_source() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(2 << 20);
    std::fs::write(dir.path().join("m.raw"), vec![0u8; 4 << 20]).unwrap();
    std::fs::write(
        dir.path().join("m.map"),
        "# Mapfile\n0x00000000     ?               1\n0x00000000  0x00400000  +\n",
    )
    .unwrap();
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("m.raw"),
        Format::Raw,
    );
    o.resume = true;
    let r = acquire_from(
        &o,
        &mut Faulty::new(d, [], []),
        &mut quiet(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(r.state, "failed", "{:?}", r.hashes);
    assert!(r.error.unwrap_or_default().contains("Map"));
}

/// Rescue of a file: reading bypasses the page cache (Linux `O_DIRECT`), even if the size
/// is not a multiple of the sector or page size.
#[test]
fn rescue_of_file_source_with_odd_size() {
    let dir = tempfile::tempdir().unwrap();
    let d = data((3 << 20) + 700);
    let src = dir.path().join("q.bin");
    std::fs::write(&src, &d).unwrap();
    let mut o = opts(src, dir.path().join("r.raw"), Format::Raw);
    o.repair = Repair::Rescue;
    let r = acquire(&o, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.repair.bad_sectors, 0);
    assert_eq!(r.hashes.unwrap().sha256, sha256(&d));
    assert_eq!(std::fs::read(dir.path().join("r.raw")).unwrap(), d);
}

/// E01 of a source that is not a multiple of the sector size: the image hashes cover the
/// padded medium, the report additionally names the hashes of the source bytes alone, in the
/// normal pass as well as in the rescue (which converts its working image afterwards).
#[test]
fn padded_e01_reports_source_hashes() {
    for repair in [Repair::Auto, Repair::Rescue] {
        let dir = tempfile::tempdir().unwrap();
        let d = data((1 << 20) + 300);
        let src = dir.path().join("q.bin");
        std::fs::write(&src, &d).unwrap();
        let mut o = opts(src, dir.path().join("p"), Format::E01);
        o.repair = repair;
        let r = acquire(&o, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "done", "{repair:?}: {:?}", r.error);
        let mut padded = d.clone();
        padded.resize(d.len().next_multiple_of(512), 0);
        assert_eq!(
            r.hashes.as_ref().unwrap().sha256,
            sha256(&padded),
            "{repair:?}"
        );
        let s = r.source_hashes.as_ref().expect("source hashes");
        assert_eq!(s.sha256, sha256(&d), "{repair:?}");
        assert!(s.md5.is_some(), "{repair:?}");
    }
    // Exactly whole sectors: no second set.
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q.bin");
    std::fs::write(&src, data(1 << 20)).unwrap();
    let o = opts(src, dir.path().join("p"), Format::E01);
    let r = acquire(&o, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert!(r.source_hashes.is_none());
}

/// The uncached verification reads FLOW's own formats itself: a changed byte in the chunk data
/// of an E01/AFF4/raw target is a failure or a different hash, never a pass.
#[test]
fn uncached_verification_detects_a_changed_byte() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(3 << 20);
    let src = dir.path().join("src.bin");
    std::fs::write(&src, &d).unwrap();
    let cancel = AtomicBool::new(false);
    // The media bytes as the flown6-image reader returns them with uncached handles; `None` if
    // the file system does not allow uncached reads.
    let read = |first: &std::path::Path| -> Option<Result<Vec<u8>, String>> {
        let c = match flown6_image::open_container_uncached(first) {
            Ok(c) => c,
            Err(flown6_image::ImageError::Io(e))
                if e.kind() == std::io::ErrorKind::InvalidInput =>
            {
                return None;
            }
            Err(e) => return Some(Err(e.to_string())),
        };
        let flown6_image::Container::Block { device, .. } = c else {
            return Some(Err("no block image".into()));
        };
        let mut out = vec![0u8; device.size() as usize];
        Some(
            device
                .read_exact_at(0, &mut out)
                .map(|()| out)
                .map_err(|e| e.to_string()),
        )
    };
    for (f, comp) in [
        (Format::E01, Compression::None),
        (Format::E01, Compression::Fast),
        (Format::Aff4, Compression::Snappy),
        (Format::Raw, Compression::None),
    ] {
        let name = format!("c-{}-{}", f.as_str(), comp.as_str());
        let mut o = opts(src.clone(), dir.path().join(&name), f);
        o.compression = comp;
        let r = acquire(&o, &mut quiet(), &cancel).unwrap();
        let v = &r.verification;
        let files: Vec<PathBuf> = r.target.files.iter().map(PathBuf::from).collect();
        match read(&files[0]) {
            Some(got) => {
                assert_eq!(v.uncached, Some(true), "{name}");
                assert!(got.unwrap() == d, "{name}");
            }
            // File system without uncached reads: the verification said so.
            None => {
                assert_eq!(v.uncached, Some(false), "{name}");
                return;
            }
        }
        assert_eq!(v.ok, Some(true), "{name}");
        // Change one byte in the middle of the (first) file: chunk data in all formats.
        let mut b = std::fs::read(&files[0]).unwrap();
        let mid = b.len() / 2;
        b[mid] ^= 0x55;
        std::fs::write(&files[0], &b).unwrap();
        if let Some(Ok(got)) = read(&files[0]) {
            assert!(got != d, "{name}: change not seen");
        }
    }
}

/// Ctrl+C during the verification: the image stays complete, the report says the verification
/// was cancelled (not a plain success), and the acquiring host is recorded for a file source.
#[test]
fn cancel_during_verification_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(3 << 20);
    let src = dir.path().join("source.bin");
    std::fs::write(&src, &d).unwrap();
    let cancel = AtomicBool::new(false);
    let o = opts(src, dir.path().join("img"), Format::Raw);
    let mut on = |e: flown6_acquire::Event| {
        if let flown6_acquire::Event::Phase { phase, .. } = &e
            && phase == "verify"
        {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let r = acquire(&o, &mut on, &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert!(r.verification.cancelled, "{:?}", r.verification);
    assert_eq!(r.verification.ok, None);
    assert_eq!(read_back(&PathBuf::from(&r.target.files[0])), d);
    let host = r.host.as_ref().expect("host recorded");
    assert!(!host.os.is_empty() && !host.os_version.is_empty() && !host.tool.is_empty());
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(r.report_file.as_ref().unwrap()).unwrap())
            .unwrap();
    assert_eq!(json["verification"]["cancelled"], true);
    assert_eq!(json["host"]["os"], std::env::consts::OS);
    let txt = std::fs::read_to_string(
        PathBuf::from(r.report_file.as_ref().unwrap()).with_extension("txt"),
    )
    .unwrap();
    assert!(txt.contains("cancelled (image not verified)"), "{txt}");
    assert!(txt.contains("Acquired on host:"), "{txt}");
}

/// The short last chunk of an AFF4 stream, written through the real pipeline: a standard AFF4
/// reader treats a chunk as raw only if its stored length equals the chunk size, so the short
/// chunk must stay compressed even when compression makes it larger (incompressible bytes).
#[test]
fn aff4_short_last_chunk_is_readable_by_standard_readers() {
    const CHUNK: usize = 32 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let mut d = data(3 * CHUNK);
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    d.extend((0..1000).map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    }));
    let src = dir.path().join("odd.bin");
    std::fs::write(&src, &d).unwrap();
    let cancel = AtomicBool::new(false);
    let mut o = opts(src, dir.path().join("odd"), Format::Aff4);
    o.compression = Compression::Snappy;
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    let first = PathBuf::from(&r.target.files[0]);
    assert_eq!(read_back(&first), d);

    // Read the stream like an independent reader: index entries (u64 offset + u32 length).
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&first).unwrap()).unwrap();
    let index_name = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().name().unwrap().to_string())
        .find(|n| n.ends_with("/00000000.index"))
        .expect("bevy index");
    let bevy_name = index_name.trim_end_matches(".index").to_string();
    let read = |zip: &mut zip::ZipArchive<std::fs::File>, name: &str| {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name(name).unwrap(), &mut v).unwrap();
        v
    };
    let index = read(&mut zip, &index_name);
    let bevy = read(&mut zip, &bevy_name);
    let entries: Vec<(usize, usize)> = index
        .as_chunks::<12>()
        .0
        .iter()
        .map(|e| {
            (
                u64::from_le_bytes(e[..8].try_into().unwrap()) as usize,
                u32::from_le_bytes(e[8..].try_into().unwrap()) as usize,
            )
        })
        .collect();
    assert_eq!(entries.len(), 4);
    let mut out = Vec::new();
    for &(off, len) in &entries {
        let stored = &bevy[off..off + len];
        if len == CHUNK {
            out.extend_from_slice(stored);
        } else {
            out.extend(snap::raw::Decoder::new().decompress_vec(stored).unwrap());
        }
    }
    assert_eq!(out, d);
    assert_ne!(
        entries[3].1, 1000,
        "short chunk stored raw: a standard reader would misread it"
    );
}

/// Files of another image under the same name are never overwritten: the report of an E01
/// blocks an AFF4 of the same base name, a foreign later segment blocks the start (before
/// anything is read), and a dotted name or another format's extension still gets `.raw`.
#[test]
fn existing_reports_and_segments_block_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(1 << 20);
    let cancel = AtomicBool::new(false);
    let target = dir.path().join("A1");
    let r = acquire_from(
        &opts(PathBuf::from("/dev/sim"), target.clone(), Format::E01),
        &mut Faulty::new(d.clone(), [], []),
        &mut quiet(),
        &cancel,
    )
    .unwrap();
    assert_eq!(r.state, "done");
    let before = std::fs::read(dir.path().join("A1.acquire.json")).unwrap();
    for f in [Format::Aff4, Format::Raw] {
        let e = acquire_from(
            &opts(PathBuf::from("/dev/sim"), target.clone(), f),
            &mut Faulty::new(d.clone(), [], []),
            &mut quiet(),
            &cancel,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("A1.acquire.json"), "{e}");
    }
    assert_eq!(
        std::fs::read(dir.path().join("A1.acquire.json")).unwrap(),
        before
    );
    assert!(!dir.path().join("A1.aff4").exists() && !dir.path().join("A1.raw").exists());

    // A foreign `.E02` (or `.002`) blocks the start; nothing is written.
    std::fs::write(dir.path().join("S.E02"), b"other").unwrap();
    let mut o = opts(PathBuf::from("/dev/sim"), dir.path().join("S"), Format::E01);
    o.segment_size = Some(16 << 20);
    let e = acquire_from(
        &o,
        &mut Faulty::new(vec![0; 40 << 20], [], []),
        &mut quiet(),
        &cancel,
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("S.E02"), "{e}");
    assert!(!dir.path().join("S.E01").exists());
    std::fs::write(dir.path().join("R.002"), b"other").unwrap();
    let mut o = opts(PathBuf::from("/dev/sim"), dir.path().join("R"), Format::Raw);
    o.segment_size = Some(1 << 20);
    assert!(
        acquire_from(
            &o,
            &mut Faulty::new(vec![0; 3 << 20], [], []),
            &mut quiet(),
            &cancel
        )
        .is_err()
    );
    assert_eq!(std::fs::read(dir.path().join("R.002")).unwrap(), b"other");

    // raw: a dotted name and another format's extension end in `.raw`.
    for (out, file) in [("Case.2026.0815", "Case.2026.0815.raw"), ("X.E01", "X.raw")] {
        let r = acquire_from(
            &opts(PathBuf::from("/dev/sim"), dir.path().join(out), Format::Raw),
            &mut Faulty::new(d.clone(), [], []),
            &mut quiet(),
            &cancel,
        )
        .unwrap();
        assert_eq!(r.state, "done", "{:?}", r.error);
        assert_eq!(r.image().unwrap(), dir.path().join(file));
    }
}

/// The report exists from the start and records what is written, not what was asked for.
#[test]
fn report_records_effective_settings() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let mut o = opts(PathBuf::from("/dev/sim"), dir.path().join("e"), Format::E01);
    o.segment_size = Some(1024);
    let r = acquire_from(
        &o,
        &mut Faulty::new(data(1 << 20), [], []),
        &mut quiet(),
        &cancel,
    )
    .unwrap();
    assert_eq!(r.target.segment_size, Some(16 << 20));
    assert_eq!(r.target.compression, "fast");
    let mut o = opts(
        PathBuf::from("/dev/sim"),
        dir.path().join("a"),
        Format::Aff4,
    );
    o.compression = Compression::Fast;
    let r = acquire_from(
        &o,
        &mut Faulty::new(data(1 << 20), [], []),
        &mut quiet(),
        &cancel,
    )
    .unwrap();
    assert_eq!(r.target.compression, "snappy");
    // Compressions the format does not have are refused.
    for (f, c) in [
        (Format::E01, Compression::Snappy),
        (Format::Raw, Compression::Lz4),
    ] {
        let mut o = opts(PathBuf::from("/dev/sim"), dir.path().join("c"), f);
        o.compression = c;
        assert!(
            acquire_from(
                &o,
                &mut Faulty::new(data(1 << 20), [], []),
                &mut quiet(),
                &cancel
            )
            .is_err()
        );
    }
    // While running, the report is on disk with state `running`.
    let seen = std::cell::Cell::new(false);
    let json = dir.path().join("w.acquire.json");
    let mut on = |e: flown6_acquire::Event| {
        if let flown6_acquire::Event::Phase { phase, .. } = &e
            && (phase == "acquire" || phase == "verify")
            && let Ok(b) = std::fs::read(&json)
        {
            let r: flown6_acquire::Report = serde_json::from_slice(&b).unwrap();
            if phase == "verify" {
                assert_eq!(r.state, "verifying");
                assert!(r.hashes.is_some());
                seen.set(true);
            } else {
                assert_eq!(r.state, "running");
            }
        }
    };
    let o = opts(PathBuf::from("/dev/sim"), dir.path().join("w"), Format::E01);
    let r = acquire_from(
        &o,
        &mut Faulty::new(data(1 << 20), [], []),
        &mut on,
        &cancel,
    )
    .unwrap();
    assert!(seen.get());
    assert_eq!(r.state, "done");
}
