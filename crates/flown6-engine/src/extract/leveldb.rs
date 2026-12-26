//! leveldb extractor: key/value iteration over a copy of the LevelDB directory.
//!
//! `path_glob` matches files in the LevelDB directory (e.g. `…/leveldb/*` or `…/leveldb/CURRENT`);
//! the runner calls the extractor once per directory with `CURRENT` (if present) as the source file.
//! All files of the directory are copied into a temp directory; only the copy is opened.
//! Fields: `key` (text, lossily decoded), `key_hex`, `value` (blob/json/string), `value.<path>`.
//!
//! Hardening (ADR 0065): the LevelDB reader runs with a deadline ([`LimitedDb`]): every read access to
//! the copy and every iteration step checks the activity's budget (`flown6-guard`) and
//! its own time limit (`FLOWN6_LEVELDB_SECONDS`, default 5 min + 2 s per MiB). A
//! pathological LevelDB thus ends with a compact error for this directory; the run
//! continues.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub struct LeveldbExtractor;

/// Directory of a file in the image (`a/b/CURRENT` → `a/b`).
pub fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Files directly in `dir` (`""` = image root) from the path-sorted `all`. Subdirectories are
/// skipped as a whole with a binary search (everything under `sub/` is contiguous), so a
/// LevelDB at the image root does not walk every entry of the image.
pub(crate) fn files_in_dir<'a>(
    all: &'a [flown6_image::Entry],
    dir: &str,
) -> Vec<&'a flown6_image::Entry> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let mut i = all.partition_point(|x| x.path.as_str() < prefix.as_str());
    let mut out = Vec::new();
    while let Some(x) = all.get(i) {
        let Some(rest) = x.path.strip_prefix(prefix.as_str()) else {
            break;
        };
        match rest.find('/') {
            None => {
                out.push(x);
                i += 1;
            }
            Some(k) => {
                // Skip the subtree `prefix + rest[..=k]`.
                let sub = &x.path[..prefix.len() + k + 1];
                i += all[i..].partition_point(|y| y.path.starts_with(sub));
            }
        }
    }
    out
}

/// File names that LevelDB itself creates (without `LOCK`): `CURRENT`, `LOG`, `LOG.old`,
/// `MANIFEST-<n>`, `<n>.log`, `<n>.ldb`, `<n>.sst`. Everything else is not copied.
pub fn is_leveldb_file(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match name {
        "CURRENT" | "LOG" | "LOG.old" => true,
        _ => {
            name.strip_prefix("MANIFEST-").is_some_and(digits)
                || name
                    .rsplit_once('.')
                    .is_some_and(|(stem, ext)| matches!(ext, "log" | "ldb" | "sst") && digits(stem))
        }
    }
}

/// Runs a call into the LevelDB reader. The crate partly uses `unwrap`/`assert` on damaged blocks,
/// lengths or checksums: a panic there is an error of this
/// file, not of the run.
pub(crate) fn guard<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(|_| "LevelDB damaged (reader aborted)".to_string())
}

/// Deadline of a LevelDB reader: its own time limit and the budget of the current activity. The first
/// overrun is remembered: the LevelDB reader partly swallows read errors (the iteration
/// then ends silently), so the callers ask for it.
struct Limit {
    until: Option<Instant>,
    limit: Duration,
    hit: RefCell<Option<String>>,
    /// Blocks of the tables (file number, offset) that failed their checksum: the reader skips
    /// them without a word.
    bad_blocks: RefCell<HashSet<(PathBuf, usize)>>,
}

impl Limit {
    fn check(&self) -> Result<(), String> {
        if let Some(m) = self.hit.borrow().as_ref() {
            return Err(m.clone());
        }
        let m = if let Err(e) = flown6_guard::check() {
            e.message().to_string()
        } else if self.until.is_none_or(|u| Instant::now() < u) {
            return Ok(());
        } else {
            format!(
                "Time limit of {} s exceeded (data probably damaged), aborted",
                self.limit.as_secs()
            )
        };
        *self.hit.borrow_mut() = Some(m.clone());
        Err(m)
    }

    fn status(&self) -> rusty_leveldb::Result<()> {
        self.check()
            .map_err(|m| rusty_leveldb::Status::new(rusty_leveldb::StatusCode::IOError, &m))
    }

    fn hit(&self) -> Option<String> {
        self.hit.borrow().clone()
    }
}

/// File accesses of the LevelDB reader with deadline ([`Limit`]), otherwise like
/// [`rusty_leveldb::PosixDiskEnv`].
struct LimitedEnv {
    inner: rusty_leveldb::PosixDiskEnv,
    limit: Rc<Limit>,
}

struct LimitedSeq {
    inner: Box<dyn std::io::Read>,
    limit: Rc<Limit>,
}

impl std::io::Read for LimitedSeq {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.limit
            .check()
            .map_err(|m| std::io::Error::new(std::io::ErrorKind::TimedOut, m))?;
        self.inner.read(buf)
    }
}

struct LimitedRandom {
    inner: Box<dyn rusty_leveldb::env::RandomAccess>,
    limit: Rc<Limit>,
    path: PathBuf,
    /// Reads so far: footer, index, list of further blocks, possibly the filter, then data.
    reads: Cell<usize>,
    /// The list names the Bloom filter, which the reader reads without its checksum.
    filter: Cell<bool>,
}

const FILTER: &[u8] = b"BuiltinBloomFilter2";

/// CRC-32C as LevelDB stores it (rotated and shifted).
fn masked_crc(parts: &[&[u8]]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0x82F6_3B78 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let c = !parts
        .iter()
        .flat_map(|p| p.iter())
        .fold(!0u32, |c, &b| TABLE[usize::from(c as u8 ^ b)] ^ (c >> 8));
    c.rotate_right(15).wrapping_add(0xA282_EAD8)
}

/// Offset of the first damaged entry of a write-ahead log (`*.log`): the reader stops there
/// and says nothing. An entry cut off by the end of the file is normal (last write before a
/// crash or the copy), as are zeros.
fn log_damage(data: &[u8]) -> Option<usize> {
    const BLOCK: usize = 32 << 10;
    for (n, block) in data.chunks(BLOCK).enumerate() {
        let mut p = 0;
        while let Some(h) = block.get(p..p + 7) {
            let len = usize::from(u16::from_le_bytes([h[4], h[5]]));
            if h.iter().all(|&b| b == 0) {
                return None;
            }
            let Some(body) = block.get(p + 7..p + 7 + len) else {
                return (block.len() == BLOCK).then_some(n * BLOCK + p);
            };
            if masked_crc(&[&h[6..7], body]) != u32::from_le_bytes([h[0], h[1], h[2], h[3]]) {
                return Some(n * BLOCK + p);
            }
            p += 7 + len;
        }
    }
    None
}

impl rusty_leveldb::env::RandomAccess for LimitedRandom {
    fn read_at(&self, off: usize, dst: &mut [u8]) -> rusty_leveldb::Result<usize> {
        self.limit.status()?;
        let n = self.inner.read_at(off, dst)?;
        let nth = self.reads.get();
        self.reads.set(nth + 1);
        if nth == 2 {
            self.filter
                .set(dst.windows(FILTER.len()).any(|w| w == FILTER));
        }
        if nth > 0
            && !(nth == 3 && self.filter.get())
            && let Some((block, crc)) = dst.split_last_chunk::<4>()
            && (n < dst.len() || masked_crc(&[block]) != u32::from_le_bytes(*crc))
        {
            self.limit
                .bad_blocks
                .borrow_mut()
                .insert((self.path.clone(), off));
        }
        Ok(n)
    }
}

impl rusty_leveldb::env::Env for LimitedEnv {
    fn open_sequential_file(&self, p: &Path) -> rusty_leveldb::Result<Box<dyn std::io::Read>> {
        self.limit.status()?;
        Ok(Box::new(LimitedSeq {
            inner: self.inner.open_sequential_file(p)?,
            limit: self.limit.clone(),
        }))
    }
    fn open_random_access_file(
        &self,
        p: &Path,
    ) -> rusty_leveldb::Result<Box<dyn rusty_leveldb::env::RandomAccess>> {
        self.limit.status()?;
        Ok(Box::new(LimitedRandom {
            inner: self.inner.open_random_access_file(p)?,
            limit: self.limit.clone(),
            path: p.to_path_buf(),
            reads: Cell::new(0),
            filter: Cell::new(false),
        }))
    }
    fn open_writable_file(&self, p: &Path) -> rusty_leveldb::Result<Box<dyn std::io::Write>> {
        self.limit.status()?;
        self.inner.open_writable_file(p)
    }
    fn open_appendable_file(&self, p: &Path) -> rusty_leveldb::Result<Box<dyn std::io::Write>> {
        self.limit.status()?;
        self.inner.open_appendable_file(p)
    }
    fn exists(&self, p: &Path) -> rusty_leveldb::Result<bool> {
        self.inner.exists(p)
    }
    fn children(&self, p: &Path) -> rusty_leveldb::Result<Vec<PathBuf>> {
        self.inner.children(p)
    }
    fn size_of(&self, p: &Path) -> rusty_leveldb::Result<usize> {
        self.inner.size_of(p)
    }
    fn delete(&self, p: &Path) -> rusty_leveldb::Result<()> {
        self.inner.delete(p)
    }
    fn mkdir(&self, p: &Path) -> rusty_leveldb::Result<()> {
        self.inner.mkdir(p)
    }
    fn rmdir(&self, p: &Path) -> rusty_leveldb::Result<()> {
        self.inner.rmdir(p)
    }
    fn rename(&self, a: &Path, b: &Path) -> rusty_leveldb::Result<()> {
        self.inner.rename(a, b)
    }
    fn lock(&self, p: &Path) -> rusty_leveldb::Result<rusty_leveldb::env::FileLock> {
        self.inner.lock(p)
    }
    fn unlock(&self, l: rusty_leveldb::env::FileLock) -> rusty_leveldb::Result<()> {
        self.inner.unlock(l)
    }
    fn new_logger(&self, p: &Path) -> rusty_leveldb::Result<rusty_leveldb::env::Logger> {
        self.inner.new_logger(p)
    }
    fn micros(&self) -> u64 {
        self.inner.micros()
    }
    fn sleep_for(&self, micros: u32) {
        self.inner.sleep_for(micros)
    }
}

/// A LevelDB copy, opened with a deadline (see [`Limit`]).
pub(crate) struct LimitedDb {
    db: rusty_leveldb::DB,
    limit: Rc<Limit>,
}

/// Iteration over a [`LimitedDb`].
pub(crate) struct LimitedIter {
    it: rusty_leveldb::DBIterator,
    limit: Rc<Limit>,
}

impl LimitedDb {
    /// Opens the copy in `dir` (`bytes`: size of the copied files) with the deadline from
    /// `FLOWN6_LEVELDB_SECONDS`/`FLOWN6_LEVELDB_SECONDS_PER_MIB`.
    pub(crate) fn open(dir: &Path, bytes: u64) -> Result<LimitedDb, String> {
        LimitedDb::open_for(
            dir,
            flown6_guard::reader_limit(
                flown6_guard::ENV_LEVELDB_TIME,
                flown6_guard::ENV_LEVELDB_PER_MIB,
                bytes,
            ),
        )
    }

    /// Like [`LimitedDb::open`], with a fixed deadline.
    pub(crate) fn open_for(dir: &Path, limit: Duration) -> Result<LimitedDb, String> {
        let limit = Rc::new(Limit {
            until: Instant::now().checked_add(limit),
            limit,
            hit: RefCell::new(None),
            bad_blocks: RefCell::default(),
        });
        limit.check()?;
        let env: Box<dyn rusty_leveldb::env::Env> = Box::new(LimitedEnv {
            inner: rusty_leveldb::PosixDiskEnv::new(),
            limit: limit.clone(),
        });
        let opts = rusty_leveldb::Options {
            create_if_missing: false,
            env: Rc::new(env),
            ..Default::default()
        };
        let db = match guard(|| rusty_leveldb::DB::open(dir, opts)) {
            Ok(Ok(db)) => db,
            Ok(Err(e)) => return Err(limit.hit().unwrap_or_else(|| e.to_string())),
            Err(e) => return Err(limit.hit().unwrap_or(e)),
        };
        Ok(LimitedDb { db, limit })
    }

    /// Damaged blocks met so far; their entries are missing.
    fn bad_blocks(&self) -> usize {
        self.limit.bad_blocks.borrow().len()
    }

    pub(crate) fn iter(&mut self) -> Result<LimitedIter, String> {
        self.limit.check()?;
        let limit = self.limit.clone();
        let it = match guard(|| self.db.new_iter()) {
            Ok(Ok(it)) => it,
            Ok(Err(e)) => return Err(limit.hit().unwrap_or_else(|| e.to_string())),
            Err(e) => return Err(limit.hit().unwrap_or(e)),
        };
        Ok(LimitedIter { it, limit })
    }
}

impl LimitedIter {
    /// Next entry. Deadline expired (even if the reader has silently stopped reading) or
    /// reader aborted: error.
    pub(crate) fn next_entry(&mut self) -> Result<Option<crate::inspect::KeyValue>, String> {
        use rusty_leveldb::LdbIterator;
        self.limit.check()?;
        let r = guard(|| self.it.next()).map_err(|e| self.limit.hit().unwrap_or(e))?;
        match self.limit.hit() {
            Some(m) => Err(m),
            None => Ok(r),
        }
    }
}

impl Extractor for LeveldbExtractor {
    fn rows(
        &self,
        _file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let dir = parent_dir(&ctx.entry.path);
        let tmp = tempfile::tempdir()?;
        // The copy counts against the run's temp budget ([`flown6_guard::temp`]).
        let lease = flown6_guard::temp::lease();
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut copied = 0usize;
        let mut bytes = 0u64;
        for e in super::entries_under(ctx.image, &prefix) {
            let Some(name) = e.path.strip_prefix(&prefix) else {
                continue;
            };
            // The name comes from the image: only LevelDB file names end up in the temp directory.
            if !is_leveldb_file(name) {
                continue;
            }
            let mut r = ctx.image.open(&e.path)?;
            let f = std::fs::File::create(tmp.path().join(name))?;
            bytes = bytes.saturating_add(lease.copy(&mut r, f)?);
            copied += 1;
        }
        if copied == 0 || !tmp.path().join("CURRENT").exists() {
            return Err(ExtractError::format(
                "leveldb",
                format!("not a LevelDB directory (CURRENT missing) in `{dir}`"),
            ));
        }
        for e in std::fs::read_dir(tmp.path())?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // Larger ones are not checked, only read by the reader.
            if name.ends_with(".log")
                && e.metadata().is_ok_and(|m| m.len() <= super::MAX_IN_MEMORY)
                && let Some(at) = log_damage(&std::fs::read(e.path())?)
            {
                ctx.report.borrow_mut().note(format!(
                    "LevelDB: {name} damaged from byte {at} on, entries written after that are missing"
                ));
            }
        }
        let lerr = |e: String| ExtractError::format("leveldb", e);
        let mut db = LimitedDb::open(tmp.path(), bytes).map_err(lerr)?;
        let mut it = db.iter().map_err(lerr)?;
        let kind = spec.value.as_deref().unwrap_or("blob");
        let key_prefix = spec.key_prefix.as_deref().map(str::as_bytes);
        let mut n = 0usize;
        while let Some((k, v)) = it.next_entry().map_err(lerr)? {
            if key_prefix.is_some_and(|p| !k.starts_with(p)) {
                continue;
            }
            let value = match kind {
                "string" => Value::Text(String::from_utf8_lossy(&v).into_owned()),
                "json" => match serde_json::from_slice::<serde_json::Value>(&v) {
                    Ok(j) => Value::from_json(&j),
                    Err(_) => Value::Text(String::from_utf8_lossy(&v).into_owned()),
                },
                _ => Value::Bytes(v),
            };
            let mut m = IndexMap::new();
            m.insert(
                "key".to_string(),
                Value::Text(String::from_utf8_lossy(&k).into_owned()),
            );
            m.insert("key_hex".to_string(), Value::Text(flown6_catalog::hex(&k)));
            m.insert("value".to_string(), value);
            emit(Row {
                source_ref: format!("key:{}", flown6_catalog::hex(&k)),
                node: Value::Map(m),
                key: None,
                index: Some(n),
            })?;
            n += 1;
        }
        if db.bad_blocks() > 0 {
            ctx.report.borrow_mut().note(format!(
                "LevelDB: {} damaged block(s) skipped, their entries are missing",
                db.bad_blocks()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Root and sub-directory listings match a linear filter; subtrees are skipped.
    #[test]
    fn files_in_dir_matches_linear_filter() {
        let mut paths = vec![
            "CURRENT",
            "000001.ldb",
            "a/CURRENT",
            "a/b/x",
            "a/b/y",
            "a/c",
            "a.txt",
            "b/z",
            "z",
            "a/b/c/d",
        ];
        paths.sort_unstable();
        let all: Vec<flown6_image::Entry> = paths
            .iter()
            .map(|p| flown6_image::Entry {
                path: (*p).to_string(),
                ..Default::default()
            })
            .collect();
        for dir in ["", "a", "a/b", "b", "nope"] {
            let got: Vec<&str> = files_in_dir(&all, dir)
                .iter()
                .map(|e| e.path.as_str())
                .collect();
            let want: Vec<&str> = all
                .iter()
                .filter(|e| parent_dir(&e.path) == dir)
                .map(|e| e.path.as_str())
                .collect();
            assert_eq!(got, want, "{dir:?}");
        }
    }

    #[test]
    fn only_leveldb_names_are_copied() {
        for ok in [
            "CURRENT",
            "LOG",
            "LOG.old",
            "MANIFEST-000001",
            "000003.log",
            "000005.ldb",
            "12.sst",
        ] {
            assert!(is_leveldb_file(ok), "{ok}");
        }
        for bad in [
            "LOCK",
            "..",
            ".",
            "",
            "../x",
            "a/b",
            "MANIFEST-",
            "x.log",
            ".log",
            "C:\\x",
            "000003.log.bak",
            "notes.txt",
        ] {
            assert!(!is_leveldb_file(bad), "{bad}");
        }
    }

    /// LevelDB with `n` entries, written to disk and compacted.
    fn sample_db(dir: &Path, n: u32) {
        let mut db = rusty_leveldb::DB::open(dir, rusty_leveldb::Options::default()).expect("db");
        for i in 0..n {
            db.put(format!("k{i:05}").as_bytes(), &[i as u8; 40])
                .expect("put");
        }
        db.flush().expect("flush");
        db.compact_range(b"k", b"l").expect("compact");
    }

    /// The deadline cuts off a reader that takes too long: when opening as well as in the middle of the
    /// iteration, with a compact message (kind `timeout` in the error log).
    #[test]
    fn deadline_cuts_off_reading() {
        let dir = tempfile::tempdir().expect("tmp");
        sample_db(dir.path(), 500);
        let Err(e) = LimitedDb::open_for(dir.path(), Duration::ZERO) else {
            panic!("must fail at the deadline");
        };
        assert!(e.contains("Time limit"), "{e}");
        assert_eq!(flown6_guard::problems::classify(&e), "timeout");

        let mut db = LimitedDb::open_for(dir.path(), Duration::from_millis(400)).expect("open");
        let mut it = db.iter().expect("iter");
        assert!(it.next_entry().expect("first").is_some());
        std::thread::sleep(Duration::from_millis(500));
        let e = it.next_entry().expect_err("deadline expired");
        assert!(e.contains("Time limit"), "{e}");
        // Stays aborted.
        assert!(it.next_entry().is_err());
        drop(it);
        drop(db);

        // With the default deadline everything is read.
        let mut db = LimitedDb::open(dir.path(), 0).expect("open");
        let mut it = db.iter().expect("iter");
        let mut n = 0;
        while it.next_entry().expect("readable").is_some() {
            n += 1;
        }
        assert_eq!(n, 500);
    }

    /// The reader skips a damaged block silently; it is counted. A sound database, with its
    /// filter block, counts none; neither does a torn end of the log.
    #[test]
    fn damaged_blocks_and_logs_are_noticed() {
        assert_eq!(masked_crc(&[b"1234", b"56789"]), {
            // CRC-32C check value.
            0xE306_9283u32.rotate_right(15).wrapping_add(0xA282_EAD8)
        });
        let read = |dir: &Path| {
            let mut db = LimitedDb::open(dir, 0).expect("open");
            let mut it = db.iter().expect("iter");
            let mut n = 0;
            while it.next_entry().expect("readable").is_some() {
                n += 1;
            }
            (n, db.bad_blocks())
        };
        let dir = tempfile::tempdir().expect("tmp");
        sample_db(dir.path(), 2000);
        assert_eq!(read(dir.path()), (2000, 0));
        let table = std::fs::read_dir(dir.path())
            .expect("dir")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "ldb"))
            .max_by_key(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
            .expect("table");
        let mut b = std::fs::read(&table).expect("read");
        b[20] ^= 0xFF;
        std::fs::write(&table, b).expect("write");
        let (n, bad) = read(dir.path());
        assert!(n < 2000);
        assert_eq!(bad, 1);

        let entry = |body: &[u8]| {
            let mut e = masked_crc(&[&[1], body]).to_le_bytes().to_vec();
            e.extend((body.len() as u16).to_le_bytes());
            e.push(1);
            e.extend(body);
            e
        };
        let mut log = entry(b"first entry");
        let second = log.len();
        log.extend(entry(b"second entry"));
        assert_eq!(log_damage(&log), None);
        assert_eq!(log_damage(&log[..log.len() - 3]), None);
        log.extend([0; 64]);
        assert_eq!(log_damage(&log), None);
        log[second + 9] ^= 1;
        assert_eq!(log_damage(&log), Some(second));
    }

    /// If the activity's budget (job in the runner) is exhausted, the reader aborts as well.
    #[test]
    fn activity_budget_stops_reader() {
        let dir = tempfile::tempdir().expect("tmp");
        sample_db(dir.path(), 50);
        let act = flown6_guard::enter(
            "test:leveldb-budget",
            flown6_guard::Budget {
                time: Duration::from_millis(1),
                memory: 0,
            },
        );
        std::thread::sleep(Duration::from_millis(700));
        let Err(e) = LimitedDb::open(dir.path(), 0) else {
            panic!("must fail at the budget");
        };
        assert!(e.contains("Time limit exceeded"), "{e}");
        drop(act);
    }

    /// Damaged LevelDB files (bit flips, truncated, zeroed): no panic to the outside,
    /// every variant ends quickly.
    #[test]
    fn corrupt_files_are_contained() {
        let src = tempfile::tempdir().expect("tmp");
        sample_db(src.path(), 300);
        let files: Vec<(String, Vec<u8>)> = std::fs::read_dir(src.path())
            .expect("dir")
            .flatten()
            .map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                (n, std::fs::read(e.path()).expect("read"))
            })
            .filter(|(n, _)| is_leveldb_file(n))
            .collect();
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let t = std::time::Instant::now();
        for (target, data) in files.iter().filter(|(n, _)| {
            n.ends_with(".ldb") || n.ends_with(".log") || n.starts_with("MANIFEST")
        }) {
            for m in crate::value::corrupt_variants(data, 40) {
                let dir = tempfile::tempdir().expect("tmp");
                for (n, d) in &files {
                    let body = if n == target { &m } else { d };
                    std::fs::write(dir.path().join(n), body).expect("write");
                }
                let Ok(mut db) = LimitedDb::open_for(dir.path(), Duration::from_secs(60)) else {
                    continue;
                };
                let Ok(mut it) = db.iter() else {
                    continue;
                };
                while let Ok(Some(_)) = it.next_entry() {}
            }
        }
        std::panic::set_hook(prev);
        assert!(t.elapsed() < std::time::Duration::from_secs(120));
    }
}
