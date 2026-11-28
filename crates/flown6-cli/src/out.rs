//! Output and error classes according to the CLI contract.

use serde::Serialize;

pub const EXIT_INPUT: i32 = 1;
pub const EXIT_VALIDATION: i32 = 2;
pub const EXIT_ABORT: i32 = 3;
pub const EXIT_INTERNAL: i32 = 4;
/// `image create`: the image is complete, but its verification was cancelled (not verified).
pub const EXIT_UNVERIFIED: i32 = 5;

/// Version of the JSON output format (documented in docs/cli.md).
pub const JSON_VERSION: u32 = 1;

#[derive(Debug)]
pub struct CliError {
    pub code: i32,
    pub error: anyhow::Error,
}

pub type CliResult = Result<(), CliError>;

pub fn input(e: impl Into<anyhow::Error>) -> CliError {
    CliError {
        code: EXIT_INPUT,
        error: e.into(),
    }
}

pub fn validation(e: impl Into<anyhow::Error>) -> CliError {
    CliError {
        code: EXIT_VALIDATION,
        error: e.into(),
    }
}

pub fn abort(e: impl Into<anyhow::Error>) -> CliError {
    CliError {
        code: EXIT_ABORT,
        error: e.into(),
    }
}

/// Image complete, verification cancelled by the user ([`EXIT_UNVERIFIED`]).
pub fn unverified(e: impl Into<anyhow::Error>) -> CliError {
    CliError {
        code: EXIT_UNVERIFIED,
        error: e.into(),
    }
}

pub fn internal(e: impl Into<anyhow::Error>) -> CliError {
    CliError {
        code: EXIT_INTERNAL,
        error: e.into(),
    }
}

/// A JSON object on stdout, with the `flown6_json` version field.
pub fn json<T: Serialize>(kind: &str, value: &T) -> CliResult {
    let mut v = serde_json::to_value(value).map_err(internal)?;
    if let serde_json::Value::Object(m) = &mut v {
        m.insert(
            "flown6_json".into(),
            serde_json::json!({ "version": JSON_VERSION, "kind": kind }),
        );
    }
    line(&serde_json::to_string(&v).map_err(internal)?)
}

/// A JSONL line on stdout.
pub fn jsonl<T: Serialize>(value: &T) -> CliResult {
    line(&serde_json::to_string(value).map_err(internal)?)
}

/// Lines collected by [`capture`] instead of being written to stdout.
static CAPTURED: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// A line on stdout, without panicking on a closed pipe.
fn line(s: &str) -> CliResult {
    if let Ok(mut c) = CAPTURED.lock()
        && let Some(lines) = c.as_mut()
    {
        lines.push(s.to_string());
        return Ok(());
    }
    use std::io::Write;
    writeln!(std::io::stdout().lock(), "{s}").map_err(stdout_error)
}

/// Runs `f` with the JSON output of [`json`] and [`jsonl`] collected instead of written to stdout
/// (a command run in-process as a pipeline step, whose object is nested into the caller's).
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    if let Ok(mut c) = CAPTURED.lock() {
        *c = Some(Vec::new());
    }
    let r = f();
    let lines = CAPTURED
        .lock()
        .ok()
        .and_then(|mut c| c.take())
        .unwrap_or_default();
    (r, lines)
}

/// The last line of `text` that is a JSON object, without its `flown6_json` field (the output of
/// a pipeline step, nested into the caller's object).
pub fn last_json_object(text: &str) -> Option<serde_json::Value> {
    text.lines().rev().find_map(|l| {
        let mut v: serde_json::Value = serde_json::from_str(l.trim()).ok()?;
        let m = v.as_object_mut()?;
        m.remove("flown6_json");
        Some(v)
    })
}

/// Has the reader closed the pipe (`flowN6 list … | head`)? Unix `EPIPE`, Windows
/// `ERROR_BROKEN_PIPE` (109) and `ERROR_NO_DATA` (232).
pub fn is_closed_pipe(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::BrokenPipe
        || (cfg!(windows) && matches!(e.raw_os_error(), Some(109 | 232)))
}

/// The reader of stdout is gone: end quietly and regularly (no "internal error", exit 0 as after
/// complete output – the receiver got what it wanted).
pub fn closed_pipe_exit() -> ! {
    flown6_guard::clean_exit();
    std::process::exit(0)
}

/// Write error on stdout: a closed pipe ends the program quietly, everything else
/// (e.g. disk full when redirecting into a file) is an error.
pub fn stdout_error(e: std::io::Error) -> CliError {
    if is_closed_pipe(&e) {
        closed_pipe_exit();
    }
    input(anyhow::anyhow!("output to stdout failed: {e}"))
}

/// Progress and warnings always go to stderr.
pub fn progress(msg: &str) {
    eprintln!("{msg}");
}

/// Progress of an acquisition (`image create`, `image verify`, `live …`) on stderr: in a terminal
/// one line that overwrites itself, otherwise one line every 10 s; with `--json` every event as a
/// JSON line.
pub struct Progress {
    pub tty: bool,
    json: bool,
    last: std::time::Instant,
}

impl Progress {
    pub fn new(json: bool) -> Progress {
        use std::io::IsTerminal;
        Progress {
            tty: std::io::stderr().is_terminal(),
            json,
            last: std::time::Instant::now(),
        }
    }

    pub fn event(&mut self, e: &flown6_acquire::Event) {
        use flown6_acquire::Event;
        if self.json {
            if let Ok(s) = serde_json::to_string(e) {
                eprintln!("{s}");
            }
            return;
        }
        let clear = if self.tty { "\r\x1b[2K" } else { "" };
        match e {
            Event::Phase { label, .. } => eprintln!("{clear}== {label}"),
            Event::Log { message } => eprintln!("{clear}{message}"),
            Event::Progress {
                phase,
                done,
                total,
                bad_bytes,
                level,
                rate,
            } => {
                let line = progress_line(phase, *done, *total, *bad_bytes, *level, *rate);
                // Volatile data counts a few sections: every one is worth a line.
                if self.tty {
                    eprint!("{clear}{line}");
                } else if phase == "volatile"
                    || self.last.elapsed() > std::time::Duration::from_secs(10)
                    || done == total
                {
                    eprintln!("{line}");
                    self.last = std::time::Instant::now();
                }
            }
        }
    }

    /// Ends the self-overwriting line in a terminal.
    pub fn finish(&self) {
        if self.tty && !self.json {
            eprintln!();
        }
    }
}

/// One progress line: sections for volatile data, otherwise bytes, rate, time left, unreadable
/// bytes and repair level.
fn progress_line(phase: &str, done: u64, total: u64, bad: u64, level: u8, rate: f64) -> String {
    if phase == "volatile" {
        return format!("{done} of {total} sections");
    }
    let pct = if total > 0 {
        done as f64 * 100.0 / total as f64
    } else {
        0.0
    };
    let mut line = format!(
        "{phase}: {pct:5.1} %  {} of {}  {}/s",
        human(done),
        human(total),
        human(rate as u64)
    );
    if rate > 0.0 && total > done {
        let s = ((total - done) as f64 / rate) as u64;
        line.push_str(&format!(
            ", {}:{:02}:{:02} left",
            s / 3600,
            (s / 60) % 60,
            s % 60
        ));
    }
    if bad > 0 {
        line.push_str(&format!(", unreadable {}", human(bad)));
    }
    if level > 0 {
        line.push_str(&format!(", level {level}"));
    }
    line
}

/// Byte count for people: `512 B`, `1.5 MiB`, `2.0 TiB`.
pub fn human(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines() {
        assert_eq!(
            progress_line("volatile", 3, 9, 0, 0, 0.0),
            "3 of 9 sections"
        );
        let l = progress_line("read", 512, 2048, 512, 2, 512.0);
        assert!(
            l.starts_with("read:  25.0 %  512 B of 2.0 KiB  512 B/s"),
            "{l}"
        );
        assert!(
            l.contains("0:00:03 left") && l.contains("unreadable 512 B"),
            "{l}"
        );
        assert!(l.ends_with(", level 2"), "{l}");
    }

    #[test]
    fn last_json_object_strips_the_marker() {
        let text = "noise\n{\"a\":1,\"flown6_json\":{\"version\":1,\"kind\":\"run\"}}\n";
        assert_eq!(last_json_object(text), Some(serde_json::json!({"a": 1})));
        assert_eq!(last_json_object("no json here"), None);
        assert_eq!(last_json_object("[1,2]"), None);
    }

    #[test]
    fn capture_collects_instead_of_printing() {
        let (r, lines) = capture(|| json("run", &serde_json::json!({"x": 2})));
        assert!(r.is_ok());
        assert_eq!(lines.len(), 1);
        assert_eq!(
            last_json_object(&lines[0]),
            Some(serde_json::json!({"x": 2}))
        );
    }
}
