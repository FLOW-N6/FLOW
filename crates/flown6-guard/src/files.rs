//! Small settings files: atomic private writes and strict loading.
//!
//! Configuration files (keys index, AI settings, network configuration, local catalog list,
//! reviewer key) share two rules:
//!
//! - **Writing** ([`write_private`]) goes through a unique temporary file next to the target
//!   that is synced and then renamed over it; on Unix the file is readable by the owner only.
//!   A crash never leaves a half-written file behind.
//! - **Loading** ([`load_strict`]) never lets the next save destroy something it could not
//!   read: a missing file is "nothing saved yet", a damaged one is renamed to
//!   `<name>.damaged-<timestamp>` (kept for inspection) and reported as a warning, and a file
//!   that cannot be read at all (permissions, I/O) is an error – the caller must then not save.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Writes `bytes` to `path` atomically (unique temporary file, sync, rename); on Unix the file
/// is readable only by the owner (it may hold a key). Creates the parent folder.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir)?;
    // Unique per call: two threads (or processes) saving at the same time must not share and
    // interleave one temporary file.
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(
        ".{name}.{}-{seq}-{nanos:08x}.tmp",
        std::process::id()
    ));
    let written = (|| {
        let mut o = std::fs::OpenOptions::new();
        // `create_new`: never write through something that is already there under this name,
        // and the mode below applies only on creation.
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // On Windows a reader (virus scanner, indexer) may hold the target open for a moment.
    let mut last = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last.unwrap_or_else(|| io::Error::other("renaming failed")))
}

/// Result of [`load_strict`].
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded<T> {
    /// The parsed content; `None` if the file was missing or damaged (use the defaults).
    pub value: Option<T>,
    /// Set if the file was damaged: what happened and where the damaged copy was kept.
    pub warning: Option<String>,
}

impl<T> Loaded<T> {
    /// The value, or `default()` if there was none.
    pub fn or_else(self, default: impl FnOnce() -> T) -> (T, Option<String>) {
        (self.value.unwrap_or_else(default), self.warning)
    }
}

/// Loads a settings file strictly.
///
/// - missing: `value: None`, no warning;
/// - parsed by `parse`: `value: Some(..)`;
/// - `parse` fails: the file is renamed to `<name>.damaged-<UTC timestamp>` and kept,
///   `value: None` and a warning naming the kept copy;
/// - not readable (permissions, I/O) or the damaged file cannot be renamed: error. The caller
///   must not save over it then.
pub fn load_strict<T>(
    path: &Path,
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> io::Result<Loaded<T>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Loaded {
                value: None,
                warning: None,
            });
        }
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("{} is not readable: {e}", path.display()),
            ));
        }
    };
    let reason = match parse(&bytes) {
        Ok(v) => {
            return Ok(Loaded {
                value: Some(v),
                warning: None,
            });
        }
        Err(r) => r,
    };
    match quarantine(path) {
        Ok(kept) => Ok(Loaded {
            value: None,
            warning: Some(format!(
                "{} was damaged ({reason}); it was kept as {} and the defaults are used",
                path.display(),
                kept.display()
            )),
        }),
        // Someone else moved it away in the meantime (two readers at once): nothing left to keep.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Loaded {
            value: None,
            warning: None,
        }),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!(
                "{} is damaged ({reason}) and could not be set aside: {e}",
                path.display()
            ),
        )),
    }
}

/// Renames `path` to `<name>.damaged-<UTC timestamp>` (with a counter if that exists) and
/// returns the new path.
pub fn quarantine(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let stamp = utc_stamp(SystemTime::now());
    for n in 0..1000u32 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let target = path.with_file_name(format!("{name}.damaged-{stamp}{suffix}"));
        if target.symlink_metadata().is_ok() {
            continue;
        }
        std::fs::rename(path, &target)?;
        return Ok(target);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many damaged copies",
    ))
}

/// `YYYYMMDDTHHMMSSZ` (UTC).
fn utc_stamp(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Days since 1970-01-01 to the civil date (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_num(b: &[u8]) -> Result<u32, String> {
        std::str::from_utf8(b)
            .map_err(|e| e.to_string())?
            .trim()
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())
    }

    #[test]
    fn stamp_is_civil_utc() {
        let t = UNIX_EPOCH + Duration::from_secs(1_795_000_000);
        assert_eq!(utc_stamp(t), "20261118T110640Z");
        assert_eq!(utc_stamp(UNIX_EPOCH), "19700101T000000Z");
        // Leap day.
        let t = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(utc_stamp(t), "20000229T000000Z");
    }

    #[test]
    fn write_private_replaces_atomically() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("sub").join("a.json");
        write_private(&p, b"1").expect("write");
        write_private(&p, b"22").expect("write");
        assert_eq!(std::fs::read(&p).expect("read"), b"22");
        let left: Vec<_> = std::fs::read_dir(p.parent().expect("parent"))
            .expect("dir")
            .collect();
        assert_eq!(left.len(), 1, "no temporary file stays behind");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn missing_is_none_without_warning() {
        let dir = tempfile::tempdir().expect("tmp");
        let l = load_strict(&dir.path().join("x"), parse_num).expect("load");
        assert_eq!(l.value, None);
        assert_eq!(l.warning, None);
    }

    #[test]
    fn valid_file_is_parsed() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("x");
        std::fs::write(&p, "42").expect("write");
        let l = load_strict(&p, parse_num).expect("load");
        assert_eq!(l.value, Some(42));
        assert!(p.exists());
    }

    #[test]
    fn damaged_file_is_kept_and_reported() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("x.json");
        std::fs::write(&p, "not a number").expect("write");
        let l = load_strict(&p, parse_num).expect("load");
        assert_eq!(l.value, None);
        let w = l.warning.expect("warning");
        assert!(w.contains("damaged"), "{w}");
        assert!(!p.exists(), "the damaged file is moved away");
        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .expect("dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].starts_with("x.json.damaged-"), "{kept:?}");
        assert_eq!(
            std::fs::read(dir.path().join(&kept[0])).expect("read"),
            b"not a number"
        );
        // A second damaged file in the same second gets a counter instead of replacing it.
        std::fs::write(&p, "again").expect("write");
        let l = load_strict(&p, parse_num).expect("load");
        assert!(l.warning.is_some());
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_file_is_an_error_and_stays() {
        let dir = tempfile::tempdir().expect("tmp");
        // A folder in place of the file cannot be read as a file (works as root too).
        let p = dir.path().join("x");
        std::fs::create_dir(&p).expect("dir");
        assert!(load_strict(&p, parse_num).is_err());
        assert!(p.is_dir());
    }
}
