//! The diagnostic log on disk (ADR 0090 §3): `<config>/logs/<program>.jsonl`, JSON lines,
//! technical class at most, rotating, size-capped, entries expire.

use crate::{Class, Event, Sink, to_json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// File that switches `debug` on until the time stamp (Unix seconds) it contains.
pub const DEBUG_UNTIL: &str = "debug-until";

#[derive(Debug, Clone)]
pub struct FileOptions {
    /// Size at which the current file is rotated.
    pub max_file_bytes: u64,
    /// Total size of all log files of the folder; the oldest go first.
    pub max_total_bytes: u64,
    /// Files older than this are deleted.
    pub retention: Duration,
}

impl Default for FileOptions {
    fn default() -> Self {
        FileOptions {
            max_file_bytes: 4 << 20,
            max_total_bytes: 64 << 20,
            retention: Duration::from_secs(30 * 86_400),
        }
    }
}

struct Current {
    file: File,
    bytes: u64,
}

/// Sink writing the diagnostic log of one program.
pub struct DiagFile {
    dir: PathBuf,
    program: &'static str,
    opts: FileOptions,
    cur: Mutex<Current>,
    debug: bool,
}

impl DiagFile {
    /// Opens (creates) the log of `program` in `dir`, after removing expired and excess files.
    pub fn open(dir: &Path, program: &'static str, opts: FileOptions) -> io::Result<DiagFile> {
        fs::create_dir_all(dir)?;
        cleanup(dir, &opts);
        let path = current_path(dir, program);
        if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) >= opts.max_file_bytes {
            rotate(dir, program)?;
        }
        let file = open_append(&path)?;
        let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(DiagFile {
            dir: dir.to_path_buf(),
            program,
            debug: debug_until(dir).is_some_and(|t| t > SystemTime::now()),
            opts,
            cur: Mutex::new(Current { file, bytes }),
        })
    }

    /// Whether `debug-until` lies in the future.
    pub fn debug_active(&self) -> bool {
        self.debug
    }

    pub fn path(&self) -> PathBuf {
        current_path(&self.dir, self.program)
    }
}

impl Sink for DiagFile {
    fn max_class(&self) -> Class {
        Class::Technical
    }

    fn write(&self, ev: &Event<'_>) {
        let mut line = to_json(ev).to_string();
        line.push('\n');
        let Ok(mut cur) = self.cur.lock() else {
            return;
        };
        // A failed write never stops the program (ADR 0090 §3: diagnostic log does not block).
        if cur.file.write_all(line.as_bytes()).is_err() {
            return;
        }
        cur.bytes += line.len() as u64;
        if cur.bytes >= self.opts.max_file_bytes
            && rotate(&self.dir, self.program).is_ok()
            && let Ok(f) = open_append(&current_path(&self.dir, self.program))
        {
            *cur = Current { file: f, bytes: 0 };
            cleanup(&self.dir, &self.opts);
        }
    }
}

fn current_path(dir: &Path, program: &str) -> PathBuf {
    dir.join(format!("{program}.jsonl"))
}

fn open_append(p: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
}

fn rotate(dir: &Path, program: &str) -> io::Result<()> {
    let to = dir.join(format!("{program}.{}.jsonl", crate::now_ms()));
    fs::rename(current_path(dir, program), to)
}

/// Removes log files past their retention, then the oldest until the total fits. The current file
/// of any program (`<program>.jsonl`, no time stamp in the name) is never removed: with equal
/// modification times the order alone would not protect it.
fn cleanup(dir: &Path, opts: &FileOptions) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let current = p
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| !s.contains('.'));
        if current {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        let t = m.modified().unwrap_or(now);
        if now.duration_since(t).unwrap_or_default() > opts.retention {
            let _ = fs::remove_file(&p);
            continue;
        }
        files.push((t, m.len(), p));
    }
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, len, p) in &files {
        if total <= opts.max_total_bytes {
            break;
        }
        if fs::remove_file(p).is_ok() {
            total = total.saturating_sub(*len);
        }
    }
}

fn debug_until(dir: &Path) -> Option<SystemTime> {
    let s = fs::read_to_string(dir.join(DEBUG_UNTIL)).ok()?;
    let secs: u64 = s.trim().parse().ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

/// Switches `debug` on for `hours` (capped at 24) from the next program start on; returns the end.
pub fn enable_debug(log_dir: &Path, hours: u64) -> io::Result<SystemTime> {
    fs::create_dir_all(log_dir)?;
    let until = SystemTime::now() + Duration::from_secs(hours.min(24) * 3600);
    let secs = until
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    fs::write(log_dir.join(DEBUG_UNTIL), secs.to_string())?;
    crate::info!(crate::codes::DEBUG_ON, hours = crate::tech(hours.min(24)));
    Ok(until)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Field, Level, codes, tech};

    #[test]
    fn rotates_and_caps() {
        let d = tempfile::tempdir().expect("tmp");
        let opts = FileOptions {
            max_file_bytes: 300,
            max_total_bytes: 1000,
            retention: Duration::from_secs(3600),
        };
        let f = DiagFile::open(d.path(), "t", opts).expect("open");
        let fields = [Field::new("n", tech(1u8))];
        for _ in 0..50 {
            f.write(&Event {
                ts_ms: 0,
                level: Level::Info,
                code: codes::PROGRAM_START,
                fields: &fields,
                spans: &[],
            });
        }
        let total: u64 = fs::read_dir(d.path())
            .expect("dir")
            .flatten()
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum();
        assert!(total <= 1000 + 300, "{total}");
        assert!(f.path().is_file());
    }
}
