//! Names of deleted files from `$UsnJrnl:$J`, `$I30` slack and `$LogFile` (ADR 0028) against
//! `tests/data/fs/ntfs-journals.img.gz` (`scripts/stage_ntfs_journals.sh`).
//!
//! Real in the image: files, directories and index blocks (kernel driver ntfs3), the deletion
//! (ntfs3) and the reallocation of the MFT entries (ntfs-3g) – hence also the `$I30` slack.
//! Simulated: the content of `$UsnJrnl:$J` and `$LogFile` (`scripts/ntfs_journals.py`, following
//! the format description; no Linux driver writes these journals). The references in them
//! come from the image before the deletion.

#![allow(clippy::unwrap_used)]

use flate2::read::GzDecoder;
use flown6_image::fs::{FileSystem, probe};
use flown6_image::{BlockDevice, Entry, MemDevice};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const T: i64 = 1_600_000_000;
/// Logical start of the allocated part of `$J` (sparse before it) and its length.
const J_START: u64 = 3 << 20;
const J_ALLOC: u64 = 32768;

fn load() -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/ntfs-journals.img.gz");
    let mut img = Vec::new();
    GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut img)
        .unwrap();
    img
}

fn open(img: Vec<u8>) -> Box<dyn FileSystem> {
    probe(Arc::new(MemDevice(img))).unwrap().unwrap()
}

fn find<'a>(fs: &'a dyn FileSystem, path: &str) -> &'a Entry {
    fs.entries()
        .iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} missing"))
}

/// Paths of the deleted files of a state, without `[deleted]/<state>/`. A further file with the
/// same path carries its discriminator in the state: `#<disc>/<path>`.
fn state<'a>(fs: &'a dyn FileSystem, state: &str) -> Vec<&'a str> {
    let prefix = format!("[deleted]/{state}");
    fs.entries()
        .iter()
        .filter(|e| e.deleted.as_deref() == Some(state))
        .map(|e| {
            let rest = e.path.strip_prefix(&prefix).expect("path under the state");
            rest.strip_prefix('/').unwrap_or(rest)
        })
        .collect()
}

/// Full path of a path from [`state`].
fn full(state: &str, p: &str) -> String {
    if p.starts_with('#') {
        format!("[deleted]/{state}{p}")
    } else {
        format!("[deleted]/{state}/{p}")
    }
}

fn report(i: u32) -> String {
    format!("docs/report-{i:02}-quarterly-figures.txt")
}

/// Offset of the allocated part of `$J` in the image: the first record (V2) carries its
/// offset in `$J` as its USN.
fn journal_offset(img: &[u8]) -> usize {
    (0..img.len() - 0x40)
        .step_by(4096)
        .find(|&o| {
            img[o + 4..o + 8] == [2, 0, 0, 0]
                && u64::from_le_bytes(img[o + 0x18..o + 0x20].try_into().unwrap()) == J_START
        })
        .expect("$J in the image")
}

#[test]
fn deleted_names_from_all_three_sources() {
    let fs = open(load());
    let entries = fs.entries();
    assert!(entries.windows(2).all(|w| w[0].path < w[1].path));

    // Allocated files unchanged, none of them duplicated as deleted.
    for p in ["docs/keep.txt", "proj/keep.txt", "stay.txt"] {
        assert!(find(fs.as_ref(), p).deleted.is_none());
    }
    assert!(find(fs.as_ref(), &report(48)).deleted.is_none());

    // State mft: free MFT entries. ntfs3 removes the name on deletion (report-55).
    let mft = state(fs.as_ref(), "mft");
    assert_eq!(mft.len(), 2, "{mft:?}");
    assert!(mft[0].starts_with("[orphan]/inode-"));
    assert_eq!(mft[1], "late.txt");

    // State usn: MFT entry reallocated, name and parent directory from the journal.
    let usn = state(fs.as_ref(), "usn");
    // The second file with the same path keeps it; its reference goes into the state
    // (`[deleted]/usn#<entry>-<sequence>/…`, ADR 0064 addendum 2026-11-27).
    let twice = usn
        .iter()
        .find(|p| p.starts_with('#'))
        .expect("second file with the same path");
    assert!(twice.ends_with(&format!("/{}", report(10))), "{twice}");
    // Entries are in path order: `[deleted]/usn#…` before `[deleted]/usn/…`.
    let mut want = vec![twice.to_string(), "[orphan]/x.txt".to_string()];
    want.push(report(10));
    want.extend((11..25).map(report));
    // Directory old is deleted and its MFT entry reallocated: name from the journal.
    want.extend(["old/a.txt", "old/b.txt", "proj/after.txt"].map(String::from));
    assert_eq!(usn, want);
    for p in &usn {
        let e = find(fs.as_ref(), &full("usn", p));
        // The journal's timestamp is the time of deletion, not a file time.
        assert_eq!(
            (e.size, e.mtime, e.ctime, e.atime, e.btime),
            (0, None, None, None, None)
        );
        assert!(e.inode.is_some());
        assert_eq!(fs.allocated(&e.path), Some(0));
        assert_eq!(fs.data_offset(&e.path), None);
        let mut content = Vec::new();
        fs.open(&e.path).unwrap().read_to_end(&mut content).unwrap();
        assert!(content.is_empty());
    }
    // Same path twice: the second one carries entry and sequence number.
    let first = find(fs.as_ref(), &format!("[deleted]/usn/{}", report(10)));
    let disc = format!("#{}-", first.inode.as_deref().unwrap());
    assert!(twice.starts_with(&disc), "{twice}");

    // State i30: real slack of the driver. report-50/52: whole index entries (with reference).
    // report-26 and the former name renamed-before.txt: entry header overwritten, only the
    // $FILE_NAME (without reference). The other names in the slack belong to allocated files, files
    // of the states mft/usn or the file usn.tmp moved to $Extend (same
    // creation time as $UsnJrnl) and do not appear.
    let i30 = state(fs.as_ref(), "i30");
    assert_eq!(
        i30,
        [
            report(26).as_str(),
            report(50).as_str(),
            report(52).as_str(),
            "proj/renamed-before.txt"
        ]
    );
    for (p, with_ref, mtime) in [
        (report(26), false, Some(T + 26)),
        (report(50), true, None),
        (report(52), true, None),
        ("proj/renamed-before.txt".to_string(), false, Some(T)),
    ] {
        let e = find(fs.as_ref(), &format!("[deleted]/i30/{p}"));
        assert_eq!(e.size, 0);
        assert_eq!(e.inode.is_some(), with_ref, "{p}");
        assert!(e.btime.is_some() && e.ctime.is_some() && e.atime.is_some());
        if let Some(m) = mtime {
            assert_eq!(e.mtime, Some(m), "{p}");
        }
    }

    // State logfile (simulated): index entries from redo/undo data, a whole MFT entry
    // across a page boundary (log-b), the last name after renaming (log-c), a
    // page copy before the first log page (log-d), directory name only in the log.
    let log = state(fs.as_ref(), "logfile");
    assert_eq!(
        log,
        [
            "logdir/y.txt",
            "proj/log-a.txt",
            "proj/log-b.txt",
            "proj/log-c-renamed.txt",
            "proj/log-d.txt"
        ]
    );
    let e = find(fs.as_ref(), "[deleted]/logfile/proj/log-a.txt");
    assert_eq!(
        (e.btime, e.mtime, e.ctime, e.atime),
        (Some(T + 777), Some(T + 778), Some(T + 779), Some(T + 780))
    );
    let e = find(fs.as_ref(), "[deleted]/logfile/proj/log-b.txt");
    assert_eq!((e.size, e.mtime), (0, Some(T + 100)));
    let e = find(fs.as_ref(), "[deleted]/logfile/proj/log-c-renamed.txt");
    assert_eq!(e.btime, Some(T + 900));

    // No file twice: each entry number at most once per sequence, and what one state
    // returns, no lower-ranking state returns again.
    // Without the MFT slack (ADR 0037): remnants in allocated entries, no deleted files.
    let all = entries
        .iter()
        .filter(|e| e.deleted.as_deref().is_some_and(|d| d != "mft-slack"))
        .count();
    assert_eq!(all, mft.len() + usn.len() + i30.len() + log.len());
    for name in ["stale.txt", "ghost.txt", "usn.tmp", "late.txt", "stay.txt"] {
        let hits = entries
            .iter()
            .filter(|e| e.deleted.is_some() && e.path.ends_with(name))
            .count();
        assert_eq!(hits, usize::from(name == "late.txt"), "{name}");
    }
}

/// `$UsnJrnl:$J` and `$LogFile` are readable as normal files; the sparse start of `$J`
/// is a hole.
#[test]
fn journals_are_regular_files() {
    let fs = open(load());
    let j = find(fs.as_ref(), "$Extend/$UsnJrnl:$J");
    assert!(j.deleted.is_none());
    assert_eq!(j.size, J_START + J_ALLOC);
    assert_eq!(fs.allocated(&j.path), Some(J_ALLOC));
    let mut r = fs.open(&j.path).unwrap();
    let mut head = [0xFFu8; 4096];
    r.read_exact(&mut head).unwrap();
    assert!(head.iter().all(|&b| b == 0));
    r.seek(SeekFrom::Start(J_START)).unwrap();
    let mut rec = [0u8; 0x20];
    r.read_exact(&mut rec).unwrap();
    // First record: version 2, USN = offset.
    assert_eq!(&rec[4..8], &[2, 0, 0, 0]);
    assert_eq!(
        u64::from_le_bytes(rec[0x18..0x20].try_into().unwrap()),
        J_START
    );

    let log = find(fs.as_ref(), "$LogFile");
    assert_eq!(log.size, 2 << 20);
    let mut magic = [0u8; 4];
    fs.open("$LogFile").unwrap().read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"RSTR");
}

/// Without the journal the next source moves up: report-10 is also in the log.
#[test]
fn lower_sources_fill_in_when_the_journal_is_gone() {
    let mut img = load();
    let at = journal_offset(&img);
    img[at..at + J_ALLOC as usize].fill(0);
    let fs = open(img);
    assert!(state(fs.as_ref(), "usn").is_empty());
    let log = state(fs.as_ref(), "logfile");
    assert!(log.contains(&report(10).as_str()), "{log:?}");
    // lost/x.txt was only known to the journal; old/ can no longer be resolved, but that is not needed either.
    assert!(!fs.entries().iter().any(|e| e.path.ends_with("/x.txt")));
    // Names without reference whose file previously belonged to state usn also move up.
    let i30 = state(fs.as_ref(), "i30");
    assert!(i30.len() > 4, "{i30:?}");
    assert!(
        i30.iter()
            .all(|p| p.starts_with("docs/report-") || *p == "proj/renamed-before.txt")
    );
    assert!(i30.contains(&report(26).as_str()) && i30.contains(&report(50).as_str()));

    // Both restart pages of the log unusable: no state logfile.
    let mut img = load();
    let rstr: Vec<usize> = (0..img.len())
        .step_by(4096)
        .filter(|&o| &img[o..o + 4] == b"RSTR")
        .collect();
    assert_eq!(rstr.len(), 2);
    for o in rstr {
        img[o..o + 4].copy_from_slice(b"BAAD");
    }
    let fs = open(img);
    assert!(state(fs.as_ref(), "logfile").is_empty());
    assert_eq!(state(fs.as_ref(), "usn").len(), 20);
}

/// A record only counts if its USN field matches the offset, and only with reason FILE_DELETE.
#[test]
fn journal_records_are_checked() {
    let mut img = load();
    let at = journal_offset(&img);
    // Shift all USN fields by 8: no record is valid any more.
    let mut p = at;
    let mut shifted = 0;
    while p + 0x40 <= at + J_ALLOC as usize {
        let len = u32::from_le_bytes(img[p..p + 4].try_into().unwrap()) as usize;
        if len == 0 {
            p = (p / 4096 + 1) * 4096;
            continue;
        }
        let major = u16::from_le_bytes([img[p + 4], img[p + 5]]);
        let usn_at = if major == 2 { p + 0x18 } else { p + 0x28 };
        let usn = u64::from_le_bytes(img[usn_at..usn_at + 8].try_into().unwrap());
        img[usn_at..usn_at + 8].copy_from_slice(&(usn + 8).to_le_bytes());
        shifted += 1;
        p += len;
    }
    assert!(shifted > 100, "{shifted} records");
    let fs = open(img);
    assert!(state(fs.as_ref(), "usn").is_empty());
}

struct Cut(Vec<u8>, usize);
impl BlockDevice for Cut {
    fn size(&self) -> u64 {
        self.1 as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let off = off as usize;
        if off >= self.1 {
            return Ok(0);
        }
        let n = buf.len().min(self.1 - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
}

fn exercise(dev: Arc<dyn BlockDevice>) {
    let Ok(Some(fs)) = probe(dev) else { return };
    let mut buf = vec![0u8; 65536];
    for e in fs
        .entries()
        .iter()
        .filter(|e| e.deleted.is_some())
        .take(500)
    {
        let _ = fs.data_offset(&e.path);
        let _ = fs.allocated(&e.path);
        if let Ok(mut r) = fs.open(&e.path) {
            let _ = r.read(&mut buf);
        }
    }
}

/// Truncated and bit-flipped images (preferably in the journals and index blocks):
/// no panic, no endless loop.
#[test]
fn robust_against_damage() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = load();
        for frac in [0usize, 2, 9, 20, 37, 50, 77, 93] {
            exercise(Arc::new(Cut(base.clone(), base.len() * frac / 100)));
        }
        let j = journal_offset(&base);
        let log = (0..base.len())
            .step_by(4096)
            .find(|&o| &base[o..o + 4] == b"RSTR")
            .unwrap();
        let mut targets: Vec<usize> = (0..base.len() / 512)
            .filter(|&s| matches!(&base[s * 512..s * 512 + 4], b"INDX" | b"FILE" | b"RCRD"))
            .collect();
        targets.extend((j / 512..(j + J_ALLOC as usize) / 512).filter(|s| {
            let b = &base[s * 512..(s + 1) * 512];
            b.iter().any(|&x| x != 0)
        }));
        targets.extend(log / 512..log / 512 + 16);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..300 {
            let mut img = base.clone();
            for _ in 0..1 + next() % 24 {
                let s = targets[(next() % targets.len() as u64) as usize];
                // Also hit the sectors behind it (entries, records, page content).
                let s = s + (next() % 8) as usize;
                let at = (s * 512 + (next() % 512) as usize).min(img.len() - 1);
                img[at] ^= 1 << (next() % 8);
            }
            exercise(Arc::new(MemDevice(img)));
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(600))
        .expect("fuzz run hangs or crashed");
}
