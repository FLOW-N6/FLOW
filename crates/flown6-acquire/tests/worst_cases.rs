//! Worst cases during imaging: the disk disappears, delivers only errors, is shorter than
//! reported, reads extremely slowly; target full; report/map not writable; damaged images as
//! source; logical acquisition with unreadable files and a broken file system. Always expected:
//! no panic, no hang, a clean end (finished or resumable) and a compact
//! `<name>.errors.jsonl`.
#![allow(clippy::unwrap_used)]

use flown6_acquire::source::{Source, SourceInfo};
use flown6_acquire::{Event, Format, Options, Repair, acquire, acquire_from};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn data(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    (0..len)
        .map(|i| {
            if (i / 65536) % 3 == 0 {
                (i % 253) as u8
            } else {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            }
        })
        .collect()
}

fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn quiet() -> impl FnMut(Event) {
    |_| {}
}

fn info(size: u64) -> SourceInfo {
    SourceInfo {
        path: "/dev/sim".into(),
        kind: "disk".into(),
        size,
        sector_size: 512,
        read_only: Some(true),
        ..SourceInfo::default()
    }
}

fn opts(target: PathBuf, f: Format, repair: Repair) -> Options {
    let mut o = Options::new(PathBuf::from("/dev/sim"), target, f);
    o.repair = repair;
    o.device_wait_secs = Some(0);
    o
}

/// Lines of the error log.
fn errors(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn kinds(path: &Path) -> Vec<String> {
    errors(path)
        .iter()
        .filter(|v| v["type"] == "problem")
        .map(|v| v["kind"].as_str().unwrap_or("").to_string())
        .collect()
}

fn read_image(first: &Path) -> Vec<u8> {
    let c = flown6_image::open_container(first).unwrap();
    let flown6_image::Container::Block { device, .. } = c else {
        panic!("no block image");
    };
    let mut v = vec![0u8; device.size() as usize];
    device.read_exact_at(0, &mut v).unwrap();
    v
}

// ------------------------------------------------------------------ Error-injecting sources

/// From `gone_at` on the disk is gone: reading reports ENXIO, reopening fails.
struct Disappearing {
    info: SourceInfo,
    data: Vec<u8>,
    gone_at: u64,
}

impl Source for Disappearing {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset + buf.len() as u64 > self.gone_at {
            self.gone_at = 0; // einmal weg, immer weg
            return Err(io::Error::from_raw_os_error(6));
        }
        buf.copy_from_slice(&self.data[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
    fn reopen(&mut self) -> io::Result<()> {
        if self.gone_at == 0 {
            Err(io::Error::new(io::ErrorKind::NotFound, "device removed"))
        } else {
            Ok(())
        }
    }
}

/// Healthy, from a buffer.
struct Healthy {
    info: SourceInfo,
    data: Vec<u8>,
}

impl Source for Healthy {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let o = offset as usize;
        let d = self
            .data
            .get(o..o + buf.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Ende"))?;
        buf.copy_from_slice(d);
        Ok(())
    }
}

/// Every read fails with an I/O error.
struct Dead {
    info: SourceInfo,
}

impl Source for Dead {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, _offset: u64, _buf: &mut [u8]) -> io::Result<()> {
        Err(io::Error::other("Input/output error (simulated)"))
    }
}

/// Reads very slowly (`delay` per read).
struct Slow {
    info: SourceInfo,
    delay: Duration,
}

impl Source for Slow {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, _offset: u64, buf: &mut [u8]) -> io::Result<()> {
        std::thread::sleep(self.delay);
        buf.fill(0x5A);
        Ok(())
    }
}

// ------------------------------------------------------------------ Disk disappears

/// Stream mode, raw: abort after a short wait, partial image + map stay, resuming succeeds.
#[test]
fn device_disappears_raw_stream_is_resumable() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(6 << 20);
    let mut src = Disappearing {
        info: info(d.len() as u64),
        data: d.clone(),
        gone_at: (3 << 20) + 4096,
    };
    let o = opts(dir.path().join("weg.raw"), Format::Raw, Repair::Auto);
    let t0 = Instant::now();
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(20), "does not hang");
    assert_eq!(r.state, "failed");
    let err = r.error.clone().unwrap();
    assert!(err.contains("resume"), "{err}");
    assert!(dir.path().join("weg.map").is_file());
    assert!(dir.path().join("weg.raw").is_file());
    let errs = dir.path().join("weg.errors.jsonl");
    assert!(
        kinds(&errs).iter().any(|k| k == "device-gone"),
        "{:?}",
        errors(&errs)
    );
    assert_eq!(r.errors_file.as_deref(), Some(errs.to_str().unwrap()));
    // Disk back again: resume.
    let mut o = o;
    o.resume = true;
    let mut ok = Healthy {
        info: info(d.len() as u64),
        data: d.clone(),
    };
    let r = acquire_from(&o, &mut ok, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.hashes.unwrap().sha256, sha256(&d));
    assert_eq!(std::fs::read(dir.path().join("weg.raw")).unwrap(), d);
}

/// Rescue to E01: abort, working image + map stay, resuming yields the correct image.
#[test]
fn device_disappears_during_rescue_is_resumable() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(4 << 20);
    let mut src = Disappearing {
        info: info(d.len() as u64),
        data: d.clone(),
        gone_at: 2 << 20,
    };
    let mut o = opts(dir.path().join("r"), Format::E01, Repair::Rescue);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "failed");
    assert!(dir.path().join("r.rescue.map").is_file());
    assert!(dir.path().join("r.rescue.raw").is_file());
    assert!(!dir.path().join("r.E01").exists());
    assert!(kinds(&dir.path().join("r.errors.jsonl")).contains(&"device-gone".to_string()));
    o.resume = true;
    let mut ok = Healthy {
        info: info(d.len() as u64),
        data: d.clone(),
    };
    let r = acquire_from(&o, &mut ok, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(read_image(&dir.path().join("r.E01")), d);
}

// ------------------------------------------------------------------ Errors only

/// Every read fails: in every mode a finished (empty) image, everything recorded as unreadable,
/// errors grouped instead of one line per sector.
#[test]
fn every_read_fails_finishes_in_all_modes() {
    for (i, repair) in [
        Repair::Auto,
        Repair::Sector,
        Repair::Rescue,
        Repair::Intensive,
    ]
    .into_iter()
    .enumerate()
    {
        let dir = tempfile::tempdir().unwrap();
        let size = 1u64 << 20;
        let mut src = Dead { info: info(size) };
        let mut o = opts(dir.path().join(format!("t{i}")), Format::E01, repair);
        o.retries = Some(1);
        let t0 = Instant::now();
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(30), "{repair:?}");
        assert_eq!(r.state, "done", "{repair:?}: {:?}", r.error);
        assert_eq!(r.repair.bad_bytes, size, "{repair:?}");
        let errs = errors(&dir.path().join(format!("t{i}.errors.jsonl")));
        assert!(errs.len() < 100, "compact: {}", errs.len());
        assert!(errs.iter().any(|v| v["type"] == "summary"));
    }
}

/// A dead disk is given up after the configured time instead of scraping it sector by sector:
/// end with a note, the map stays.
#[test]
fn dead_device_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    let size = 64u64 << 20;
    let mut src = Dead { info: info(size) };
    let mut o = opts(dir.path().join("tot"), Format::Aff4, Repair::Rescue);
    o.give_up_secs = Some(0);
    let t0 = Instant::now();
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(30));
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.repair.bad_bytes, size);
    assert!(
        r.warnings.iter().any(|w| w.contains("given up")),
        "{:?}",
        r.warnings
    );
    assert!(dir.path().join("tot.rescue.map").is_file());
    // Intermediate image stays: resumable.
    assert!(dir.path().join("tot.rescue.raw").is_file());
    assert!(kinds(&dir.path().join("tot.errors.jsonl")).contains(&"device-dead".to_string()));

    // Sector mode: likewise.
    let mut src = Dead { info: info(size) };
    let mut o = opts(dir.path().join("tot2.raw"), Format::Raw, Repair::Sector);
    o.give_up_secs = Some(0);
    let t0 = Instant::now();
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(30));
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.repair.bad_bytes, size);
}

// ------------------------------------------------------------------ Wrong size

/// The source reports more than it delivers: the rest is an unreadable end, no hang.
#[test]
fn source_shorter_than_reported() {
    let d = data((3 << 20) + 512);
    let reported = 40u64 << 20;
    for (i, (f, repair)) in [
        (Format::Raw, Repair::Auto),
        (Format::E01, Repair::Rescue),
        (Format::Raw, Repair::Sector),
        (Format::Aff4, Repair::Intensive),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = tempfile::tempdir().unwrap();
        let mut src = Healthy {
            info: info(reported),
            data: d.clone(),
        };
        let o = opts(dir.path().join(format!("k{i}")), f, repair);
        let t0 = Instant::now();
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(30), "{f:?}/{repair:?}");
        assert_eq!(r.state, "done", "{f:?}/{repair:?}: {:?}", r.error);
        assert_eq!(
            r.repair.bad_bytes,
            reported - d.len() as u64,
            "{f:?}/{repair:?}"
        );
        assert!(
            r.warnings.iter().any(|w| w.contains("but delivers only")),
            "{:?}",
            r.warnings
        );
        let img = read_image(Path::new(&r.target.files[0]));
        assert_eq!(&img[..d.len()], &d[..]);
        assert!(img[d.len()..].iter().all(|b| *b == 0));
        let errs = dir.path().join(format!("k{i}.errors.jsonl"));
        assert!(kinds(&errs).contains(&"short-source".to_string()));
    }
}

/// A file as source that is truncated after opening (truncated raw image).
#[test]
fn truncated_file_source() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(4 << 20);
    let p = dir.path().join("q.raw");
    std::fs::write(&p, &d).unwrap();
    let mut src = flown6_acquire::source::FileSource::open(&p).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_len(1 << 20)
        .unwrap();
    let mut o = Options::new(p.clone(), dir.path().join("z.raw"), Format::Raw);
    o.device_wait_secs = Some(0);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.repair.bad_bytes, 3 << 20);
    let out = std::fs::read(dir.path().join("z.raw")).unwrap();
    assert_eq!(&out[..1 << 20], &d[..1 << 20]);
}

/// Size 0 and an implausible size: no panic, no huge allocation.
#[test]
fn zero_and_absurd_size() {
    let dir = tempfile::tempdir().unwrap();
    for f in [Format::Raw, Format::E01, Format::Aff4] {
        let mut src = Healthy {
            info: info(0),
            data: Vec::new(),
        };
        let o = opts(
            dir.path().join(format!("leer-{}", f.as_str())),
            f,
            Repair::Auto,
        );
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert!(r.state == "done" || r.state == "failed", "{f:?}");
        assert!(r.warnings.iter().any(|w| w.contains("size 0")));
    }
    let mut src = Healthy {
        info: info(u64::MAX),
        data: Vec::new(),
    };
    let o = opts(dir.path().join("riesig.raw"), Format::Raw, Repair::Auto);
    assert!(acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).is_err());
    // Implausible sector size.
    let mut i = info(1 << 20);
    i.sector_size = u32::MAX;
    let mut src = Healthy {
        info: i,
        data: data(1 << 20),
    };
    let o = opts(dir.path().join("sektor.raw"), Format::Raw, Repair::Rescue);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
}

// ------------------------------------------------------------------ Slow, cancellation

/// Extremely slow: progress keeps coming, cancellation takes effect within seconds.
#[test]
fn slow_device_reports_progress_and_cancels() {
    for repair in [Repair::Sector, Repair::Rescue] {
        let dir = tempfile::tempdir().unwrap();
        let mut src = Slow {
            info: info(1 << 30),
            delay: Duration::from_millis(400),
        };
        let o = opts(dir.path().join("lahm.raw"), Format::Raw, repair);
        let cancel = AtomicBool::new(false);
        let mut progress = 0;
        let cancelled_at = std::sync::Mutex::new(None);
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_secs(3));
                cancel.store(true, Ordering::Relaxed);
                *cancelled_at.lock().unwrap() = Some(Instant::now());
            });
            acquire_from(
                &o,
                &mut src,
                &mut |e| {
                    if matches!(e, Event::Progress { .. }) {
                        progress += 1;
                    }
                },
                &cancel,
            )
            .unwrap()
        });
        // Measured from the cancellation, not from the start: on a busy machine the setup
        // (temp files, first reads) may take longer, that is not what is tested here. One
        // block (400 ms) plus writing map and report; generous for heavily loaded machines.
        let since = cancelled_at.lock().unwrap().expect("cancelled").elapsed();
        assert!(since < Duration::from_secs(4), "{repair:?}: {since:?}");
        assert_eq!(r.state, "cancelled");
        assert!(progress >= 2, "{repair:?}: {progress}");
    }
}

/// Cancellation while waiting for a vanished disk.
#[test]
fn cancel_while_waiting_for_device() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(2 << 20);
    let mut src = Disappearing {
        info: info(d.len() as u64),
        data: d,
        gone_at: 1 << 20,
    };
    let mut o = opts(dir.path().join("w.raw"), Format::Raw, Repair::Rescue);
    o.device_wait_secs = Some(600);
    let cancel = AtomicBool::new(false);
    let cancelled_at = std::sync::Mutex::new(None);
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            cancel.store(true, Ordering::Relaxed);
            *cancelled_at.lock().unwrap() = Some(Instant::now());
        });
        acquire_from(&o, &mut src, &mut quiet(), &cancel).unwrap()
    });
    // The wait for the device (600 s) ends on cancellation, not after its timeout.
    let since = cancelled_at.lock().unwrap().expect("cancelled").elapsed();
    assert!(since < Duration::from_secs(4), "{since:?}");
    assert_eq!(r.state, "cancelled", "{:?}", r.error);
    assert!(dir.path().join("w.map").is_file());
}

// ------------------------------------------------------------------ Target

/// Map, error log and report not writable (a folder is in their place): the
/// image is created nevertheless, the problems appear as notes in the result, and the result
/// names no report file. Something already in the report's place refuses the start.
#[test]
fn map_and_report_not_writable() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(2 << 20);
    let mut src = Healthy {
        info: info(d.len() as u64),
        data: d.clone(),
    };
    let o = opts(dir.path().join("m"), Format::E01, Repair::Rescue);
    std::fs::create_dir(dir.path().join("m.acquire.json")).unwrap();
    assert!(acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).is_err());
    std::fs::remove_dir(dir.path().join("m.acquire.json")).unwrap();
    std::fs::create_dir(dir.path().join("m.rescue.map.tmp")).unwrap();
    std::fs::create_dir(dir.path().join("m.errors.jsonl.tmp")).unwrap();
    // The report becomes unwritable during the verification (its temporary file is blocked).
    let tmp = dir.path().join("m.acquire.json.tmp");
    let mut on = |e: Event| {
        if let Event::Phase { phase, .. } = e
            && phase == "verify"
        {
            std::fs::create_dir(&tmp).unwrap();
        }
    };
    let r = acquire_from(&o, &mut src, &mut on, &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.report_file, None);
    assert!(
        r.warnings.iter().any(|w| w.contains("Map file")),
        "{:?}",
        r.warnings
    );
    assert!(
        r.warnings
            .iter()
            .any(|w| w.contains("could not be written"))
    );
    assert!(r.warnings.iter().any(|w| w.contains("Error log")));
    assert_eq!(read_image(&dir.path().join("m.E01")), d);
}

/// Target full in the middle of the acquisition (file size limit of the process): clean abort, the
/// raw partial image stays with the map, the report names the reason, resuming succeeds. Runs in a
/// child process because the limit applies to the whole process.
#[cfg(target_os = "linux")]
#[test]
fn target_full_keeps_partial_raw_for_resume() {
    const ENV: &str = "FLOWN6_TEST_TARGET_FULL";
    let Ok(dir) = std::env::var(ENV) else {
        let dir = tempfile::tempdir().unwrap();
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "target_full_keeps_partial_raw_for_resume",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(ENV, dir.path())
            .status()
            .unwrap();
        assert!(st.success());
        // Resume without limit.
        let d = data(6 << 20);
        let mut o = opts(dir.path().join("voll.raw"), Format::Raw, Repair::Auto);
        o.resume = true;
        let mut src = Healthy {
            info: info(d.len() as u64),
            data: d.clone(),
        };
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "done", "{:?}", r.error);
        assert_eq!(std::fs::read(dir.path().join("voll.raw")).unwrap(), d);
        return;
    };
    let dir = PathBuf::from(dir);
    // SAFETY: ignoring the signal and setting the limit only affects this child process.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let lim = libc::rlimit {
            rlim_cur: 2 << 20,
            rlim_max: 2 << 20,
        };
        libc::setrlimit(libc::RLIMIT_FSIZE, &lim);
    }
    let d = data(6 << 20);
    let mut src = Healthy {
        info: info(d.len() as u64),
        data: d,
    };
    let o = opts(dir.join("voll.raw"), Format::Raw, Repair::Auto);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "failed");
    let err = r.error.unwrap();
    assert!(
        err.contains("Writing failed") && err.contains("resume"),
        "{err}"
    );
    assert!(dir.join("voll.map").is_file());
    assert!(std::fs::metadata(dir.join("voll.raw")).unwrap().len() > 0);
    assert!(kinds(&dir.join("voll.errors.jsonl")).contains(&"target-write".to_string()));
}

// ------------------------------------------------------------------ Damaged images as source

/// Convert an E01 with destroyed chunks and a missing segment: runs through, the damage is in the
/// report and in the error log.
#[test]
fn damaged_e01_conversion_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(40 << 20);
    let q = dir.path().join("q.bin");
    std::fs::write(&q, &d).unwrap();
    let cancel = AtomicBool::new(false);
    let mut o = Options::new(q, dir.path().join("orig"), Format::E01);
    o.compression = flown6_acquire::Compression::None;
    o.segment_size = Some(16 << 20);
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert!(r.target.files.len() >= 3, "{:?}", r.target.files);
    let first = PathBuf::from(&r.target.files[0]);

    // 1) Destroy chunks in the first segment (data and checksums).
    let mut seg = std::fs::read(&first).unwrap();
    let mut x: u64 = 7;
    for _ in 0..2000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let i = 4096 + (x as usize % (seg.len() - 8192));
        seg[i] ^= 0xFF;
    }
    std::fs::write(&first, &seg).unwrap();
    // 2) A segment is missing.
    std::fs::remove_file(&r.target.files[1]).unwrap();

    for f in [Format::Raw, Format::Aff4, Format::E01] {
        let out = dir.path().join(format!("neu-{}", f.as_str()));
        let mut o = Options::new(first.clone(), out.clone(), f);
        o.device_wait_secs = Some(0);
        let t0 = Instant::now();
        let r = acquire(&o, &mut quiet(), &cancel).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(60));
        assert_eq!(r.state, "done", "{f:?}: {:?}", r.error);
        assert!(
            r.warnings.iter().any(|w| w.starts_with("Source damaged")),
            "{f:?}: {:?}",
            r.warnings
        );
        let errs = PathBuf::from(r.errors_file.clone().unwrap());
        assert!(
            kinds(&errs).contains(&"source-damage".to_string()),
            "{:?}",
            errors(&errs)
        );
    }
}

/// Convert a truncated E01 (last segment halved).
#[test]
fn truncated_e01_conversion_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let d = data(4 << 20);
    let q = dir.path().join("q.bin");
    std::fs::write(&q, &d).unwrap();
    let cancel = AtomicBool::new(false);
    let mut o = Options::new(q, dir.path().join("orig"), Format::E01);
    o.compression = flown6_acquire::Compression::None;
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    let first = PathBuf::from(&r.target.files[0]);
    let len = std::fs::metadata(&first).unwrap().len();
    for cut in [len / 2, len * 3 / 4, len - 100] {
        let src = dir.path().join(format!("cut{cut}.E01"));
        let mut b = std::fs::read(&first).unwrap();
        b.truncate(cut as usize);
        std::fs::write(&src, b).unwrap();
        let mut o = Options::new(src, dir.path().join(format!("aus{cut}.raw")), Format::Raw);
        o.device_wait_secs = Some(0);
        // A truncated E01 is either readable (rest zeros, note) or is
        // rejected as an input error – never a panic or hang.
        match acquire(&o, &mut quiet(), &cancel) {
            Ok(r) => assert_eq!(r.state, "done", "{cut}: {:?}", r.error),
            Err(e) => assert!(matches!(e, flown6_acquire::AcquireError::Input(_)), "{e}"),
        }
    }
}

// ------------------------------------------------------------------ Logical acquisition

/// Unreadable files (no permissions) are skipped and logged, the rest is acquired.
#[cfg(unix)]
#[test]
fn logical_skips_unreadable_files() {
    use flown6_acquire::browse::Browser;
    use flown6_acquire::logical::{LogicalOptions, Part, acquire_logical};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    if unsafe { libc::geteuid() } == 0 {
        return; // root liest alles
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("q");
    std::fs::create_dir_all(src.join("zu")).unwrap();
    std::fs::write(src.join("a.txt"), b"lesbar").unwrap();
    std::fs::write(src.join("geheim.txt"), b"nein").unwrap();
    std::fs::write(src.join("zu/b.txt"), b"x").unwrap();
    std::fs::set_permissions(
        src.join("geheim.txt"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    std::fs::set_permissions(src.join("zu"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let o = LogicalOptions::new(
        vec![Part {
            source: src.clone(),
            paths: vec![String::new()],
            ..Part::default()
        }],
        dir.path().join("out/L"),
    );
    let r = acquire_logical(
        &o,
        &mut |p| {
            Ok(Arc::new(Browser::open(
                &p.source,
                None,
                None,
                &Default::default(),
            )?))
        },
        &mut quiet(),
        &AtomicBool::new(false),
    );
    std::fs::set_permissions(src.join("zu"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = r.unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    let l = r.logical.unwrap();
    assert_eq!(l.files, 1);
    assert_eq!(l.skipped_total, 2, "{:?}", l.skipped);
    let errs = PathBuf::from(r.errors_file.unwrap());
    assert!(
        kinds(&errs).iter().all(|k| k == "permission"),
        "{:?}",
        errors(&errs)
    );
}

/// Logical acquisition from a damaged file system image: no panic, no hang.
#[test]
fn logical_from_damaged_filesystem() {
    use flown6_acquire::browse::Browser;
    use flown6_acquire::logical::{LogicalOptions, Part, acquire_logical};
    use std::io::Read;
    use std::sync::Arc;
    let gz =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../flown6-image/tests/data/fs/fat16.img.gz");
    let mut img = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(gz).unwrap())
        .read_to_end(&mut img)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut x: u64 = 0x1234_5678;
    for round in 0..12 {
        let mut b = img.clone();
        match round % 3 {
            0 => {
                for _ in 0..200 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let i = x as usize % b.len();
                    b[i] ^= 1 << (x % 8);
                }
            }
            1 => {
                let start = (x as usize) % b.len();
                let end = (start + 16384).min(b.len());
                b[start..end].fill(if round % 2 == 0 { 0 } else { 0xFF });
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            }
            _ => b.truncate(b.len() * (round + 1) / 14),
        }
        let p = dir.path().join(format!("fs{round}.img"));
        std::fs::write(&p, &b).unwrap();
        let o = LogicalOptions::new(
            vec![Part {
                source: p.clone(),
                paths: vec![String::new()],
                ..Part::default()
            }],
            dir.path().join(format!("out/L{round}")),
        );
        let t0 = Instant::now();
        let r = acquire_logical(
            &o,
            &mut |p| {
                Ok(Arc::new(Browser::open(
                    &p.source,
                    None,
                    None,
                    &Default::default(),
                )?))
            },
            &mut quiet(),
            &AtomicBool::new(false),
        );
        assert!(t0.elapsed() < Duration::from_secs(20), "round {round}");
        match r {
            Ok(r) => assert!(r.state == "done" || r.state == "failed", "{round}"),
            Err(e) => assert!(
                matches!(e, flown6_acquire::AcquireError::Input(_)),
                "{round}: {e}"
            ),
        }
    }
}

// ------------------------------------------------------------------ Pulled, reports only I/O errors

/// Like a pulled USB disk under Linux: from `gone_at` on every read fails with an
/// ordinary I/O error (not ENXIO/ENODEV), only reopening reports "not present".
struct Unplugged {
    info: SourceInfo,
    data: Vec<u8>,
    gone_at: u64,
    gone: bool,
}

impl Source for Unplugged {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.gone || offset + buf.len() as u64 > self.gone_at {
            self.gone = true;
            return Err(io::Error::from_raw_os_error(5));
        }
        buf.copy_from_slice(&self.data[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
    fn reopen(&mut self) -> io::Result<()> {
        if self.gone {
            Err(io::Error::new(io::ErrorKind::NotFound, "device removed"))
        } else {
            Ok(())
        }
    }
}

/// The pulled disk is recognised as "gone" (abort, resumable) instead of being recorded
/// sector by sector as unreadable – in stream mode as well as in rescue.
#[test]
fn unplugged_device_with_plain_io_errors_is_recognised() {
    for (name, format, repair, map) in [
        ("u1.raw", Format::Raw, Repair::Auto, "u1.map"),
        ("u2", Format::E01, Repair::Rescue, "u2.rescue.map"),
        ("u3.raw", Format::Raw, Repair::Sector, "u3.map"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let d = data(6 << 20);
        let mut src = Unplugged {
            info: info(d.len() as u64),
            data: d.clone(),
            gone_at: (3 << 20) + 8192,
            gone: false,
        };
        let o = opts(dir.path().join(name), format, repair);
        let t0 = Instant::now();
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "{name}: does not hang"
        );
        assert_eq!(r.state, "failed", "{name}: not reported as finished");
        let base = name.trim_end_matches(".raw");
        let errs = dir.path().join(format!("{base}.errors.jsonl"));
        assert!(
            kinds(&errs).iter().any(|k| k == "device-gone"),
            "{name}: {:?}",
            errors(&errs)
        );
        assert!(dir.path().join(map).is_file(), "{name}: map missing");
        // Disk back again: resuming yields the complete image.
        let mut o = o;
        o.resume = true;
        let mut ok = Healthy {
            info: info(d.len() as u64),
            data: d.clone(),
        };
        let r = acquire_from(&o, &mut ok, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "done", "{name}: {:?}", r.error);
        assert_eq!(r.repair.bad_bytes, 0, "{name}");
        assert_eq!(r.hashes.unwrap().sha256, sha256(&d), "{name}");
        assert_eq!(read_image(Path::new(&r.target.files[0])), d, "{name}");
    }
}

// ------------------------------------------------------------------ Resuming E01/AFF4, ranges (ADR 0065)

/// Healthy, remembers the smallest offset read (resuming does not read from the start).
struct Tracked {
    info: SourceInfo,
    data: Vec<u8>,
    min_read: u64,
}

impl Source for Tracked {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.min_read = self.min_read.min(offset);
        let o = offset as usize;
        buf.copy_from_slice(&self.data[o..o + buf.len()]);
        Ok(())
    }
}

/// Single unreadable ranges.
struct BadAt {
    info: SourceInfo,
    data: Vec<u8>,
    bad: Vec<(u64, u64)>,
}

impl Source for BadAt {
    fn info(&self) -> &SourceInfo {
        &self.info
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = offset + buf.len() as u64;
        if self.bad.iter().any(|(o, l)| *o < end && o + l > offset) {
            return Err(io::Error::other("Input/output error (simulated)"));
        }
        let o = offset as usize;
        buf.copy_from_slice(&self.data[o..o + buf.len()]);
        Ok(())
    }
}

fn ranges_lines(path: &Path, kind: &str) -> Vec<serde_json::Value> {
    errors(path)
        .into_iter()
        .filter(|v| v["type"] == "ranges" && v["kind"] == kind)
        .collect()
}

/// `-` lines of a map as (offset, length).
fn map_bad(path: &Path) -> Vec<(u64, u64)> {
    let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap();
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|p| p.len() == 3 && p[2] == "-")
        .map(|p| (hex(p[0]), hex(p[1])))
        .collect()
}

/// E01 (segmented, zlib) and AFF4 (snappy) in stream mode: the disk disappears. The
/// partial image stays up to the last saved state with `<name>.resume.json` and map
/// (AFF4 as a valid zip). Resuming – for AFF4 after moving it to another target –
/// reads the source only from the saved state and yields a complete, verified
/// image; compression and segments stay those of the partial image.
#[test]
fn device_disappears_e01_aff4_stream_is_resumable() {
    let d = data(100 << 20);
    for (f, seg, other) in [
        (
            Format::E01,
            Some(16u64 << 20),
            flown6_acquire::Compression::Best,
        ),
        (Format::Aff4, None, flown6_acquire::Compression::Lz4),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut src = Disappearing {
            info: info(d.len() as u64),
            data: d.clone(),
            gone_at: 90 << 20,
        };
        let mut o = opts(dir.path().join("teil"), f, Repair::Auto);
        o.segment_size = seg;
        o.hashes = flown6_acquire::HashSet {
            md5: true,
            sha1: false,
        };
        let comp = o.compression;
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "failed", "{f:?}");
        let err = r.error.clone().unwrap();
        assert!(err.contains("resume"), "{f:?}: {err}");
        let rp = dir.path().join("teil.resume.json");
        assert!(rp.is_file(), "{f:?}");
        assert_eq!(r.repair.resume_file.as_deref(), Some(rp.to_str().unwrap()));
        let st: serde_json::Value = serde_json::from_slice(&std::fs::read(&rp).unwrap()).unwrap();
        let kept = st["kept"].as_u64().unwrap();
        assert!((32 << 20..=90 << 20).contains(&kept), "{f:?}: {kept}");
        assert!(dir.path().join("teil.map").is_file());
        assert!(kinds(&dir.path().join("teil.errors.jsonl")).contains(&"device-gone".to_string()));
        let target = if f == Format::Aff4 {
            let ar =
                zip::ZipArchive::new(std::fs::File::open(dir.path().join("teil.aff4")).unwrap())
                    .unwrap();
            assert!(ar.len() >= 3, "version.txt, bevy and index: {}", ar.len());
            let neu = dir.path().join("neu");
            std::fs::create_dir(&neu).unwrap();
            for n in ["teil.aff4", "teil.resume.json", "teil.map"] {
                std::fs::rename(dir.path().join(n), neu.join(n)).unwrap();
            }
            neu
        } else {
            assert!(dir.path().join("teil.E02").is_file());
            dir.path().to_path_buf()
        };
        let mut o = opts(target.join("teil"), f, Repair::Auto);
        o.resume = true;
        o.compression = other;
        o.hashes = flown6_acquire::HashSet {
            md5: true,
            sha1: false,
        };
        let mut ok = Tracked {
            info: info(d.len() as u64),
            data: d.clone(),
            min_read: u64::MAX,
        };
        let r = acquire_from(&o, &mut ok, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "done", "{f:?}: {:?}", r.error);
        assert_eq!(r.verification.ok, Some(true), "{f:?}");
        assert_eq!(r.hashes.as_ref().unwrap().sha256, sha256(&d));
        assert_eq!(r.target.compression, comp.as_str(), "{f:?}");
        assert!(ok.min_read >= kept, "{f:?}: {} < {kept}", ok.min_read);
        assert_eq!(read_image(Path::new(&r.target.files[0])), d, "{f:?}");
        assert!(!target.join("teil.resume.json").exists());
        assert!(!target.join("teil.map").exists(), "outdated map removed");
        assert!(r.repair.resume_file.is_none());
    }
}

/// Resuming with a partial image that does not match the state (modified): input error, the
/// partial image stays unchanged.
#[test]
fn resume_rejects_tampered_partial() {
    let d = data(80 << 20);
    let dir = tempfile::tempdir().unwrap();
    let mut src = Disappearing {
        info: info(d.len() as u64),
        data: d.clone(),
        gone_at: 70 << 20,
    };
    let mut o = opts(dir.path().join("x"), Format::E01, Repair::Auto);
    o.compression = flown6_acquire::Compression::None;
    o.segment_size = Some(0);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "failed");
    let seg = dir.path().join("x.E01");
    let mut b = std::fs::read(&seg).unwrap();
    b[4 << 20] ^= 0xFF;
    std::fs::write(&seg, &b).unwrap();
    o.resume = true;
    let mut ok = Healthy {
        info: info(d.len() as u64),
        data: d,
    };
    let e = acquire_from(&o, &mut ok, &mut quiet(), &AtomicBool::new(false)).unwrap_err();
    assert!(e.to_string().contains("Resuming not possible"), "{e}");
    assert_eq!(std::fs::read(&seg).unwrap(), b);
}

/// Resuming with another disk of the same size (different serial number) is refused: the
/// image would otherwise consist of two disks. The same disk resumes, and the report says
/// which part comes from the earlier run.
#[test]
fn resume_rejects_another_disk() {
    let d = data(80 << 20);
    let dir = tempfile::tempdir().unwrap();
    let with_serial = |s: &str| SourceInfo {
        serial: Some(s.into()),
        ..info(d.len() as u64)
    };
    let mut src = Disappearing {
        info: with_serial("DISK-A"),
        data: d.clone(),
        gone_at: 70 << 20,
    };
    let mut o = opts(dir.path().join("y"), Format::E01, Repair::Auto);
    o.segment_size = Some(0);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "failed");
    let seg = dir.path().join("y.E01");
    let before = std::fs::read(&seg).unwrap();
    o.resume = true;
    let mut other = Healthy {
        info: with_serial("DISK-B"),
        data: d.clone(),
    };
    let e = acquire_from(&o, &mut other, &mut quiet(), &AtomicBool::new(false)).unwrap_err();
    assert!(e.to_string().contains("serial number"), "{e}");
    assert_eq!(
        std::fs::read(&seg).unwrap(),
        before,
        "partial image untouched"
    );
    let mut same = Healthy {
        info: with_serial("DISK-A"),
        data: d.clone(),
    };
    let r = acquire_from(&o, &mut same, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.hashes.as_ref().unwrap().sha256, sha256(&d));
    assert!(
        r.warnings
            .iter()
            .any(|w| w.starts_with("Resumed acquisition")),
        "{:?}",
        r.warnings
    );
}

/// Target full (file size limit) when writing E01 and AFF4 directly: the partial image is
/// truncated to the last saved state and stays with the resume state; resumed without the limit
/// the complete image is created. Child process because the limit applies process-wide.
#[cfg(target_os = "linux")]
#[test]
fn target_full_e01_aff4_resumable() {
    const ENV: &str = "FLOWN6_TEST_TARGET_FULL_CONTAINER";
    let formats = [Format::E01, Format::Aff4];
    let d = || data(100 << 20);
    let opts_for = |dir: &Path, f: Format| {
        let mut o = opts(dir.join(format!("voll-{}", f.as_str())), f, Repair::Auto);
        o.compression = flown6_acquire::Compression::None;
        o.segment_size = Some(0);
        o.hashes = flown6_acquire::HashSet {
            md5: false,
            sha1: false,
        };
        o
    };
    let Ok(dir) = std::env::var(ENV) else {
        let dir = tempfile::tempdir().unwrap();
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "target_full_e01_aff4_resumable",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(ENV, dir.path())
            .status()
            .unwrap();
        assert!(st.success());
        let d = d();
        for f in formats {
            let mut o = opts_for(dir.path(), f);
            o.resume = true;
            let mut src = Healthy {
                info: info(d.len() as u64),
                data: d.clone(),
            };
            let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
            assert_eq!(r.state, "done", "{f:?}: {:?}", r.error);
            assert_eq!(r.verification.ok, Some(true));
            assert_eq!(read_image(Path::new(&r.target.files[0])), d, "{f:?}");
        }
        return;
    };
    let dir = PathBuf::from(dir);
    // SAFETY: ignoring the signal and setting the limit only affects this child process.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let lim = libc::rlimit {
            rlim_cur: 80 << 20,
            rlim_max: 80 << 20,
        };
        libc::setrlimit(libc::RLIMIT_FSIZE, &lim);
    }
    let d = d();
    for f in formats {
        let mut src = Healthy {
            info: info(d.len() as u64),
            data: d.clone(),
        };
        let o = opts_for(&dir, f);
        let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
        assert_eq!(r.state, "failed", "{f:?}");
        let err = r.error.unwrap();
        assert!(
            err.contains("Writing failed") && err.contains("resume"),
            "{f:?}: {err}"
        );
        let base = dir.join(format!("voll-{}", f.as_str()));
        let rs = PathBuf::from(format!("{}.resume.json", base.display()));
        let st: serde_json::Value = serde_json::from_slice(&std::fs::read(&rs).unwrap()).unwrap();
        assert_eq!(st["kept"].as_u64(), Some(64 << 20), "{f:?}");
        let first = PathBuf::from(&r.target.files.first().cloned().unwrap_or_else(|| {
            format!(
                "{}.{}",
                base.display(),
                if f == Format::E01 { "E01" } else { "aff4" }
            )
        }));
        let len = std::fs::metadata(&first).unwrap().len();
        assert!(len < 70 << 20, "{f:?}: truncated to the state ({len})");
        assert!(
            kinds(&PathBuf::from(format!("{}.errors.jsonl", base.display())))
                .contains(&"target-write".to_string())
        );
    }
}

/// Single unreadable sectors in stream mode: exact byte ranges in map, report and
/// error log; in the error log at most 1000 ranges and the total count.
#[test]
fn bad_ranges_with_offsets_in_map_report_and_errors() {
    let n = 1500u64;
    let size = n * 8192;
    let bad: Vec<(u64, u64)> = (0..n).map(|i| (i * 8192 + 1024, 512)).collect();
    let dir = tempfile::tempdir().unwrap();
    let mut src = BadAt {
        info: info(size),
        data: data(size as usize),
        bad: bad.clone(),
    };
    let mut o = opts(dir.path().join("b"), Format::E01, Repair::Sector);
    o.retries = Some(0);
    let r = acquire_from(&o, &mut src, &mut quiet(), &AtomicBool::new(false)).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    assert_eq!(r.repair.bad_range_count, n);
    assert_eq!(r.repair.bad_ranges, bad);
    let map = dir.path().join("b.map");
    assert_eq!(r.repair.map_file.as_deref(), Some(map.to_str().unwrap()));
    assert_eq!(map_bad(&map), bad);
    let l = ranges_lines(&dir.path().join("b.errors.jsonl"), "bad-sector");
    assert_eq!(l.len(), 1, "{l:?}");
    assert_eq!(l[0]["total"], n);
    assert_eq!(l[0]["listed"], 1000);
    assert_eq!(l[0]["bytes"], n * 512);
    assert_eq!(l[0]["ranges"][0], serde_json::json!([1024, 512]));
    assert_eq!(l[0]["ranges"].as_array().unwrap().len(), 1000);
    // Report as text: the ranges with offset.
    let txt = std::fs::read_to_string(dir.path().join("b.acquire.txt")).unwrap();
    assert!(txt.contains("            1024  512"), "{txt}");
}

/// A damaged image as source: the ranges read as zeros appear with offset in the
/// report, the error log and the map.
#[test]
fn source_damage_ranges_in_map_report_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    // Well compressible: every chunk is zlib-compressed.
    let d: Vec<u8> = (0..8usize << 20).map(|i| (i % 251) as u8).collect();
    let q = dir.path().join("q.bin");
    std::fs::write(&q, &d).unwrap();
    let cancel = AtomicBool::new(false);
    let o = Options::new(q, dir.path().join("orig"), Format::E01);
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    assert_eq!(r.state, "done", "{:?}", r.error);
    let first = PathBuf::from(&r.target.files[0]);
    // Destroy the compressed data of some chunks in the middle.
    let mut seg = std::fs::read(&first).unwrap();
    let mid = seg.len() / 2;
    seg[mid..mid + 3000].fill(0xEE);
    std::fs::write(&first, &seg).unwrap();
    let mut o = Options::new(first, dir.path().join("neu.raw"), Format::Raw);
    o.device_wait_secs = Some(0);
    let r = acquire(&o, &mut quiet(), &cancel).unwrap();
    // The data read no longer matches the hashes stored in the source E01: the new image is a
    // faithful copy of a damaged source, which fails the verification.
    assert_eq!(r.state, "failed", "{:?}", r.error);
    assert_eq!(r.verification.source_stored, Some(false));
    assert!(r.repair.damaged_range_count >= 1, "{:?}", r.repair);
    assert_eq!(
        r.repair.damaged_bytes,
        r.repair.damaged_ranges.iter().map(|x| x.1).sum::<u64>()
    );
    for (off, len) in &r.repair.damaged_ranges {
        assert_eq!(off % 32768, 0, "at chunk boundaries");
        assert!(*len >= 32768);
    }
    let map = dir.path().join("neu.map");
    assert_eq!(map_bad(&map), r.repair.damaged_ranges);
    let errs = PathBuf::from(r.errors_file.clone().unwrap());
    let l = ranges_lines(&errs, "source-damage");
    assert_eq!(l.len(), 1, "{:?}", errors(&errs));
    assert_eq!(l[0]["total"], r.repair.damaged_range_count);
}

/// Give-up time and waiting time can be set via environment variables (default 1 h and
/// 60 s; a value in the options takes precedence). Child process because the environment applies process-wide.
#[test]
fn give_up_and_device_wait_from_environment() {
    const ENV: &str = "FLOWN6_TEST_GIVE_UP_ENV";
    let o = Options::new(PathBuf::from("/dev/sim"), PathBuf::from("/x"), Format::Raw);
    if std::env::var(ENV).is_err() {
        if std::env::var("FLOWN6_GIVE_UP_SECS").is_err() {
            assert_eq!(o.give_up(), Duration::from_secs(3600));
        }
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "give_up_and_device_wait_from_environment",
                "--test-threads=1",
            ])
            .env(ENV, "1")
            .env("FLOWN6_GIVE_UP_SECS", "120")
            .env("FLOWN6_DEVICE_WAIT_SECS", " 7 ")
            .status()
            .unwrap();
        assert!(st.success());
        return;
    }
    assert_eq!(o.give_up(), Duration::from_secs(120));
    assert_eq!(o.device_wait(), Duration::from_secs(7));
    let mut o = o;
    o.give_up_secs = Some(5);
    assert_eq!(o.give_up(), Duration::from_secs(5));
}
