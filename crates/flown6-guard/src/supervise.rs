//! Supervision with restart: the run is a child process; if it dies, the journal tells which
//! activities were running, and the next attempt avoids them.
//!
//! Journal (written by the child, one line per event):
//! `S <id> <key>` start, `E <id>` end, `P <id>` paused, `R <id>` resumed after a pause,
//! `T <key>` hangs (hard time limit), `M <key>` memory (hard limit), `X` regular end.
//!
//! List for the next attempt (written by the supervisor):
//! `skip <reason> <key>` skip, `suspect <key>` run alone.

use crate::{ENV_JOURNAL, ENV_SKIP};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// Why an activity is skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CrashKind {
    /// Process crashed (stack overflow, access violation, abort).
    Crash,
    /// Hard time limit.
    Hung,
    /// Hard memory limit.
    Memory,
}

impl CrashKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CrashKind::Crash => "crash",
            CrashKind::Hung => "hung",
            CrashKind::Memory => "memory",
        }
    }

    fn parse(s: &str) -> Option<CrashKind> {
        Some(match s {
            "crash" => CrashKind::Crash,
            "hung" => CrashKind::Hung,
            "memory" => CrashKind::Memory,
            _ => return None,
        })
    }

    /// Text for log and report.
    pub fn message(self) -> &'static str {
        match self {
            CrashKind::Crash => "skipped: crashed the processing (data probably damaged)",
            CrashKind::Hung => {
                "skipped: processing hung beyond the time limit (data probably damaged)"
            }
            CrashKind::Memory => {
                "skipped: needed far more memory than allowed (data probably damaged)"
            }
        }
    }
}

pub(crate) fn parse_skip(s: &str) -> (HashMap<String, CrashKind>, HashSet<String>) {
    let mut skip = HashMap::new();
    let mut suspects = HashSet::new();
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("skip ") {
            if let Some((kind, key)) = rest.split_once(' ')
                && let Some(k) = CrashKind::parse(kind)
            {
                skip.insert(key.to_string(), k);
            }
        } else if let Some(key) = line.strip_prefix("suspect ") {
            suspects.insert(key.to_string());
        }
    }
    for k in skip.keys() {
        suspects.remove(k);
    }
    (skip, suspects)
}

/// Files of a supervised run.
#[derive(Debug, Clone)]
pub struct Supervised {
    pub journal: PathBuf,
    pub skip: PathBuf,
}

impl Supervised {
    /// Journal and list in `dir` (e.g. next to the case file); existing ones are emptied.
    pub fn in_dir(dir: &Path, stem: &str) -> std::io::Result<Supervised> {
        std::fs::create_dir_all(dir)?;
        let s = Supervised {
            journal: dir.join(format!("{stem}.guard-journal")),
            skip: dir.join(format!("{stem}.guard-skip")),
        };
        std::fs::write(&s.journal, b"")?;
        std::fs::write(&s.skip, b"")?;
        Ok(s)
    }

    /// Environment for the child process.
    pub fn apply(&self, cmd: &mut std::process::Command) {
        cmd.env(ENV_JOURNAL, &self.journal)
            .env(ENV_SKIP, &self.skip);
    }

    /// Journal and list in the local temp folder: the journal gets two lines per job, and
    /// on a network or removable drive (case folder) every write call would be expensive.
    pub fn temp(label: &str) -> std::io::Result<Supervised> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let safe: String = label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(40)
            .collect();
        // The temp folder is shared with other local users: the names are predictable (pid,
        // counter), so the files are created exclusively (`create_new`, never through a planted
        // file or symlink) and only readable by the owner. Otherwise another user could plant
        // the skip list and make the run leave out artifacts, or redirect the write.
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let mut last = None;
        for attempt in 0..16u32 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let stem = format!("flown6-{pid}-{n}-{attempt}{nanos:08x}-{safe}");
            let s = Supervised {
                journal: dir.join(format!("{stem}.guard-journal")),
                skip: dir.join(format!("{stem}.guard-skip")),
            };
            match create_private(&s.journal).and_then(|()| {
                create_private(&s.skip).inspect_err(|_| {
                    let _ = std::fs::remove_file(&s.journal);
                })
            }) {
                Ok(()) => return Ok(s),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("no free temp name")))
    }

    /// Removes journal and list.
    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.journal);
        let _ = std::fs::remove_file(&self.skip);
    }
}

/// Creates an empty file that must not exist yet (no planted file, no symlink followed), on Unix
/// readable only by the owner.
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path).map(drop)
}

/// A crash and what follows from it.
#[derive(Debug, Clone)]
pub struct Crash {
    /// Attempt (1 = first run).
    pub attempt: u32,
    /// Exit code or signal as text.
    pub status: String,
    /// Unambiguously guilty activities (are skipped).
    pub skipped: Vec<(String, CrashKind)>,
    /// Concurrently running activities (run alone on the next attempt).
    pub suspects: Vec<String>,
}

impl Crash {
    /// Records the crash in the diagnostic log (ADR 0090): attempt, how the child ended and, per
    /// guilty activity, its kind, the description id and why. Never the file of the activity.
    pub fn record(&self) {
        flown6_log::error!(
            codes::CRASH,
            attempt = flown6_log::tech(self.attempt),
            suspects = flown6_log::tech(self.suspects.len())
        );
        for (key, kind) in &self.skipped {
            let (activity, description) = key_parts(key);
            match description {
                Some(d) => flown6_log::error!(
                    codes::SKIPPED,
                    activity = flown6_log::tech(activity),
                    artifact = flown6_log::tech(d),
                    why = flown6_log::tech(kind.as_str())
                ),
                None => flown6_log::error!(
                    codes::SKIPPED,
                    activity = flown6_log::tech(activity),
                    why = flown6_log::tech(kind.as_str())
                ),
            }
        }
    }

    /// One line for the log.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Processing crashed ({}) in attempt {}",
            self.status, self.attempt
        );
        if !self.skipped.is_empty() {
            let list: Vec<String> = self
                .skipped
                .iter()
                .map(|(k, c)| format!("{k} [{}]", c.as_str()))
                .collect();
            s.push_str(&format!("; will be skipped: {}", list.join(", ")));
        }
        if !self.suspects.is_empty() {
            s.push_str(&format!(
                "; {} concurrently running parts are retried one at a time",
                self.suspects.len()
            ));
        }
        s.push_str("; run restarts.");
        s
    }
}

/// Guilty and concurrently running activities.
type Verdict = (Vec<(String, CrashKind)>, Vec<String>);

/// Reads the journal after an exit. `None`: regular end (`X`).
fn analyse(journal: &str) -> Option<Verdict> {
    let mut open: BTreeMap<u64, String> = BTreeMap::new();
    let mut paused: HashSet<u64> = HashSet::new();
    let mut hard: Vec<(String, CrashKind)> = Vec::new();
    // Activities that hit their memory limit, with their number if it is known.
    let mut memory: Vec<(Option<u64>, String)> = Vec::new();
    let mut clean = false;
    for line in journal.lines() {
        let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
        match tag {
            "S" => {
                if let Some((id, key)) = rest.split_once(' ')
                    && let Ok(id) = id.parse()
                {
                    open.insert(id, key.to_string());
                }
            }
            "E" => {
                if let Ok(id) = rest.trim().parse::<u64>() {
                    open.remove(&id);
                    paused.remove(&id);
                    // It got over the refused allocation and ended by itself: whatever ended the
                    // process later was something else.
                    memory.retain(|(m, _)| *m != Some(id));
                }
            }
            // Paused activities only wait and cannot cause a crash.
            "P" => {
                if let Ok(id) = rest.trim().parse::<u64>() {
                    paused.insert(id);
                }
            }
            "R" => {
                if let Ok(id) = rest.trim().parse::<u64>() {
                    paused.remove(&id);
                }
            }
            "T" => hard.push((rest.to_string(), CrashKind::Hung)),
            // The `M` line is produced without allocation and truncates long keys (long paths): with
            // the truncated key the next attempt would not find the activity and would run
            // into the same limit again. So take the full key of the open activity.
            "M" => {
                let whose = open.iter().rev().find(|(_, k)| *k == rest).or_else(|| {
                    open.iter().rev().find(|(_, k)| {
                        rest.len() + 4 > crate::alloc::KEY_MAX && k.starts_with(rest)
                    })
                });
                memory.push(match whose {
                    Some((id, key)) => (Some(*id), key.clone()),
                    None => (None, rest.to_string()),
                });
            }
            "X" => clean = true,
            _ => {}
        }
    }
    if clean {
        return None;
    }
    hard.extend(memory.into_iter().map(|(_, k)| (k, CrashKind::Memory)));
    if !hard.is_empty() {
        return Some((hard, Vec::new()));
    }
    let running: Vec<String> = open
        .into_iter()
        .filter(|(id, _)| !paused.contains(id))
        .map(|(_, k)| k)
        .collect();
    // Which thread had which activity is not in the journal: only a single open
    // activity is unambiguous, otherwise all become suspects (and then run alone).
    if running.len() == 1 {
        return Some((vec![(running[0].clone(), CrashKind::Crash)], Vec::new()));
    }
    Some((Vec::new(), running))
}

fn status_text(s: &ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            let name = match sig {
                6 => "SIGABRT (abort, e.g. memory)",
                9 => "SIGKILL (killed by the system, e.g. out of memory)",
                11 => "SIGSEGV (access violation/stack overflow)",
                7 => "SIGBUS",
                4 => "SIGILL",
                _ => "Signal",
            };
            return format!("{name} {sig}");
        }
    }
    match s.code() {
        Some(c) if c == crate::EXIT_HUNG => "hanging processing terminated".into(),
        #[cfg(windows)]
        Some(c) => {
            let u = c as u32;
            match u {
                0xC00000FD => "stack overflow (0xC00000FD)".into(),
                0xC0000005 => "access violation (0xC0000005)".into(),
                0xC0000409 => "abort (0xC0000409)".into(),
                0xC0000017 => "out of memory (0xC0000017)".into(),
                _ => format!("exit code {c} (0x{u:08X})"),
            }
        }
        #[cfg(not(windows))]
        Some(c) => format!("exit code {c}"),
        None => "unknown".into(),
    }
}

/// Result of a supervision.
#[derive(Debug)]
pub struct Outcome {
    /// Status of the last child process.
    pub status: ExitStatus,
    /// Did the last child end regularly (otherwise: given up)?
    pub clean: bool,
    /// The child was terminated from outside (Ctrl+C, SIGTERM); there was no restart.
    pub aborted: bool,
    pub crashes: Vec<Crash>,
}

/// Was the process terminated from outside instead of crashing? Unix: SIGINT, SIGTERM, SIGHUP, SIGQUIT
/// (not SIGKILL: the kernel also kills that way when out of memory). Windows: Ctrl+C/Ctrl+Break
/// (`STATUS_CONTROL_C_EXIT`).
fn user_terminated(s: &ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        matches!(s.signal(), Some(1 | 2 | 3 | 15))
    }
    #[cfg(windows)]
    {
        s.code().is_some_and(|c| c as u32 == 0xC000_013A)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = s;
        false
    }
}

/// Runs `spawn` until the child process ends regularly (journal ends with `X`) or `max`
/// restarts are reached. `spawn` starts the child with [`Supervised::apply`] and waits for it.
/// After every crash `on_crash` receives the analysis. Result: status of the last child and
/// all crashes ([`Outcome`]).
pub fn supervise(
    files: &Supervised,
    max_restarts: u32,
    spawn: &mut dyn FnMut(u32) -> std::io::Result<ExitStatus>,
    on_crash: &mut dyn FnMut(&Crash),
) -> std::io::Result<Outcome> {
    let mut crashes = Vec::new();
    let mut skip: Vec<(String, CrashKind)> = Vec::new();
    let mut suspects: Vec<String> = Vec::new();
    let mut attempt = 1u32;
    loop {
        std::fs::write(&files.journal, b"")?;
        let mut list = String::new();
        for (k, c) in &skip {
            list.push_str(&format!("skip {} {k}\n", c.as_str()));
        }
        for k in &suspects {
            list.push_str(&format!("suspect {k}\n"));
        }
        std::fs::write(&files.skip, list)?;
        let status = spawn(attempt)?;
        // Read lossily: a single invalid byte (torn line) must not discard the whole
        // journal, otherwise every insight about the crash would be lost.
        let journal = std::fs::read(&files.journal)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let Some((mut guilty, running)) = analyse(&journal) else {
            return Ok(Outcome {
                status,
                clean: true,
                aborted: false,
                crashes,
            });
        };
        // Terminated from outside (Ctrl+C, SIGTERM, ending the task): no crash on broken data,
        // so no restart – otherwise an aborted run would start again by itself.
        if user_terminated(&status) {
            return Ok(Outcome {
                status,
                clean: false,
                aborted: true,
                crashes,
            });
        }
        // If a suspect running alone was active at the crash, it is guilty (the others
        // were waiting for it). Open inner activities belong to it; the outermost one counts.
        if guilty.is_empty()
            && let Some(first) = running.iter().find(|k| suspects.contains(k))
        {
            guilty.push((first.clone(), CrashKind::Crash));
        }
        let new_suspects: Vec<String> = running
            .iter()
            .filter(|k| !suspects.contains(k) && !guilty.iter().any(|(g, _)| g == *k))
            .cloned()
            .collect();
        let progress = !guilty.is_empty() || !new_suspects.is_empty();
        let crash = Crash {
            attempt,
            status: status_text(&status),
            skipped: guilty.clone(),
            suspects: new_suspects.clone(),
        };
        crash.record();
        on_crash(&crash);
        crashes.push(crash);
        for g in guilty {
            suspects.retain(|s| *s != g.0);
            if !skip.iter().any(|(k, _)| *k == g.0) {
                skip.push(g);
            }
        }
        suspects.extend(new_suspects);
        // Without new insight (crash outside any activity) at most one more
        // attempt – it could have been a transient error.
        let stalled = !progress
            && crashes.len() >= 2
            && crashes[crashes.len() - 2].skipped.is_empty()
            && crashes[crashes.len() - 2].suspects.is_empty();
        if attempt > max_restarts || stalled {
            return Ok(Outcome {
                status,
                clean: false,
                aborted: false,
                crashes,
            });
        }
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_files_are_new_and_private() {
        let a = Supervised::temp("x/../y").expect("a");
        let b = Supervised::temp("x/../y").expect("b");
        assert_ne!(a.journal, b.journal);
        for p in [&a.journal, &a.skip] {
            assert_eq!(p.parent(), Some(std::env::temp_dir().as_path()));
            let m = std::fs::symlink_metadata(p).expect("meta");
            assert!(m.is_file() && m.len() == 0);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(m.permissions().mode() & 0o077, 0, "{}", p.display());
            }
        }
        // A file planted under the name is never reused.
        assert_eq!(
            create_private(&a.skip).expect_err("exists").kind(),
            std::io::ErrorKind::AlreadyExists
        );
        a.remove();
        b.remove();
        assert!(!a.journal.exists() && !a.skip.exists());
    }

    #[test]
    fn journal_analysis() {
        assert!(analyse("S 1 a\nE 1\nX\n").is_none());
        let (g, s) = analyse("S 1 a\nS 2 b\nE 1\n").expect("crash");
        assert_eq!(g, vec![("b".to_string(), CrashKind::Crash)]);
        assert!(s.is_empty());
        let (g, s) = analyse("S 1 a\nS 2 b\n").expect("crash");
        assert!(g.is_empty());
        assert_eq!(s, vec!["a".to_string(), "b".to_string()]);
        let (g, s) = analyse("S 1 a\nS 2 b\nP 1\n").expect("crash");
        assert_eq!(
            g,
            vec![("b".to_string(), CrashKind::Crash)],
            "paused does not count"
        );
        assert!(s.is_empty());
        let (g, _) = analyse("S 1 job:x y\nT job:x y\n").expect("hangs");
        assert_eq!(g, vec![("job:x y".to_string(), CrashKind::Hung)]);
    }

    #[test]
    fn truncated_memory_key_resolves_to_open_activity() {
        // Long key with umlauts: the `M` line carries only the first ≤ 200 bytes.
        let long = format!("job:x:{}", "ä/".repeat(150));
        let mut n = crate::alloc::KEY_MAX;
        while !long.is_char_boundary(n) {
            n -= 1;
        }
        let j = format!("S 1 aussen\nS 2 {long}\nM {}\n", &long[..n]);
        let (g, _) = analyse(&j).expect("memory");
        assert_eq!(g, vec![(long, CrashKind::Memory)]);
        // Short keys stay as they are.
        let (g, _) = analyse("S 1 job:a\nM job:a\n").expect("memory");
        assert_eq!(g, vec![("job:a".to_string(), CrashKind::Memory)]);
    }

    /// An activity that hit its memory limit but ended by itself did not cause a later crash of
    /// another one.
    #[test]
    fn survived_memory_limit_is_not_blamed() {
        let (g, s) = analyse("S 1 job:a\nM job:a\nE 1\nS 2 job:b\n").expect("crash");
        assert_eq!(g, vec![("job:b".to_string(), CrashKind::Crash)]);
        assert!(s.is_empty());
        // Still open when the process ended: it stays guilty, also next to a survivor.
        let (g, _) = analyse("S 1 job:a\nS 2 job:b\nM job:a\nM job:b\nE 1\n").expect("memory");
        assert_eq!(g, vec![("job:b".to_string(), CrashKind::Memory)]);
        // The same work started again later is another activity.
        let (g, _) = analyse("S 1 job:a\nM job:a\nE 1\nS 2 job:a\nM job:a\n").expect("memory");
        assert_eq!(g, vec![("job:a".to_string(), CrashKind::Memory)]);
    }

    #[cfg(unix)]
    #[test]
    fn terminated_child_is_not_restarted() {
        let d = tempfile::tempdir().expect("tmp");
        let files = Supervised::in_dir(d.path(), "t").expect("files");
        let mut runs = 0;
        let o = supervise(
            &files,
            5,
            &mut |_| {
                runs += 1;
                // A child that sends itself SIGTERM (like `kill <pid>` from outside).
                std::process::Command::new("sh")
                    .args(["-c", "kill -TERM $$"])
                    .status()
            },
            &mut |_| {},
        )
        .expect("supervision");
        assert_eq!(runs, 1, "no restart after SIGTERM");
        assert!(o.aborted && !o.clean && o.crashes.is_empty());
    }

    #[test]
    fn skip_list_roundtrip() {
        let (skip, sus) = parse_skip("skip memory job:a b\nsuspect job:c\nsuspect job:a b\n");
        assert_eq!(skip.get("job:a b"), Some(&CrashKind::Memory));
        assert!(sus.contains("job:c"));
        assert!(!sus.contains("job:a b"));
    }
}

pub mod codes {
    flown6_log::codes! {
        /// A supervised child process crashed, hung or ran out of memory; fields: attempt,
        /// number of suspects.
        CRASH = "guard.crash", "processing crashed, restarting";
        /// An activity is skipped on the next attempt; fields: activity kind, description id, why.
        SKIPPED = "guard.skipped", "activity skipped after a crash";
    }
}

/// Kind of an activity key (`job:<description>:<file>`, …) and, for jobs, the description id.
/// The file part is never returned.
fn key_parts(key: &str) -> (&'static str, Option<flown6_log::CatalogId>) {
    let mut it = key.splitn(3, ':');
    let kind = match it.next().unwrap_or("") {
        "job" => "job",
        "volume" => "volume",
        "preview" => "preview",
        "carve" => "carve",
        "image" => "image",
        "index" => "index",
        _ => "other",
    };
    let desc = (kind == "job")
        .then(|| it.next())
        .flatten()
        .filter(|d| {
            d.chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
        })
        .map(|d| flown6_log::CatalogId(d.to_string()));
    (kind, desc)
}

#[cfg(test)]
mod key_tests {
    use super::key_parts;

    #[test]
    fn file_part_never_leaves() {
        let (k, d) = key_parts("job:android/com.example.chat/messages:/x/CANARY-7f3a/msgstore.db");
        assert_eq!(k, "job");
        assert_eq!(
            d.map(|d| d.0).as_deref(),
            Some("android/com.example.chat/messages")
        );
        let (k, d) = key_parts("preview:/x/CANARY-7f3a.jpg");
        assert_eq!((k, d), ("preview", None));
    }
}
