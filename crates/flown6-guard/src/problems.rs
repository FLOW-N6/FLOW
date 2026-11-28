//! Compact error log of a run: `errors.jsonl`.
//!
//! One line per error, but errors of the same kind (same stage, kind and message apart from numbers
//! and paths) only up to [`EXAMPLES`] times individually; after that only counted. At the end one line
//! per group and a summary. This keeps the log small and readable even for a completely destroyed
//! storage medium with millions of errors.
//!
//! ```text
//! {"type":"problem","stage":"extract","kind":"timeout","path":"/x.db","source":"ios/…","message":"…"}
//! {"type":"group","stage":"extract","kind":"timeout","pattern":"…","count":1234,"logged":20}
//! {"type":"summary","total":1300,"groups":3,"byKind":{"timeout":1234,…}}
//! ```

use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

/// This many individual lines per group.
pub const EXAMPLES: usize = 20;
/// At most this many groups; further patterns count in one catch-all group per stage and kind.
pub const MAX_GROUPS: usize = 2000;
/// Pattern of the catch-all group.
pub const OVERFLOW_PATTERN: &str = "(further, dissimilar messages)";

/// One error.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Problem {
    /// `image` (opening, volumes, file systems), `extract` (artifacts), `media`, `carve`,
    /// `acquire` (Imager), `view` (opening in the viewer), `supervisor` (crash/restart).
    pub stage: String,
    /// `io`, `format`, `panic`, `timeout`, `memory`, `crash`, `conversion`, `warning`, `uncovered`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Description file or component.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub message: String,
}

impl Problem {
    pub fn new(stage: &str, kind: &str, message: impl Into<String>) -> Problem {
        Problem {
            stage: stage.into(),
            kind: kind.into(),
            path: None,
            source: None,
            message: message.into(),
        }
    }

    pub fn path(mut self, p: impl Into<String>) -> Problem {
        self.path = Some(p.into());
        self
    }

    pub fn source(mut self, s: impl Into<String>) -> Problem {
        self.source = Some(s.into());
        self
    }
}

/// Maps an error message to a kind (for messages that only exist as text).
/// Matches both the English messages and German ones from older runs.
pub fn classify(message: &str) -> &'static str {
    let m = message.to_lowercase();
    if m.contains("zeitbudget")
        || m.contains("timed out")
        || m.contains("zeitlimit")
        || m.contains("time limit")
    {
        "timeout"
    } else if m.contains("speicherbudget")
        || m.contains("memory limit")
        || m.contains("speicher als erlaubt")
        || m.contains("memory than allowed")
        || m.contains("out of memory")
    {
        "memory"
    } else if m.contains("absturz") || m.contains("übersprungen: brachte") || m.contains("crash") {
        "crash"
    } else if m.contains("interner fehler")
        || m.contains("internal error")
        || m.contains("panicked")
    {
        "panic"
    } else if m.contains("e/a")
        || m.contains("i/o")
        || m.contains("input/output")
        || m.contains("unexpected end")
        || m.contains("unerwartetes ende")
        || m.contains("nicht lesbar")
        || m.contains("not readable")
        || m.contains("failed to fill whole buffer")
        || m.contains("temp space")
    {
        "io"
    } else {
        "format"
    }
}

/// Does a token look like a file path? Absolute (`/x`, `\\x`, `C:\\x`), or with at least two
/// separators, or with one separator and a file extension (`sub/a.txt`).
fn is_path(t: &str) -> bool {
    let sep = |c: char| c == '/' || c == '\\';
    let b = t.as_bytes();
    if t.len() > 1 && t.starts_with(sep) {
        return true;
    }
    if b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(b[2] as char) {
        return true;
    }
    match t.matches(sep).count() {
        0 => false,
        1 => t
            .rsplit(sep)
            .next()
            .and_then(|last| last.find('.').map(|i| i > 0 && i + 1 < last.len()))
            .unwrap_or(false),
        _ => true,
    }
}

/// Pattern of a message: numbers, hex values and paths/quotes become placeholders.
pub fn pattern(message: &str) -> String {
    let mut out = String::with_capacity(message.len().min(200));
    let mut chars = message.chars().peekable();
    let mut quote: Option<char> = None;
    let mut token_start = true;
    while let Some(c) = chars.next() {
        if out.len() > 160 {
            out.push('…');
            break;
        }
        let starts = token_start;
        token_start = c.is_whitespace() || c == '(' || c == '[';
        if starts && quote.is_none() && c != '"' && c != '`' && c != '\'' {
            // The whole token decides whether it is a path (`/x/y.db`, `C:\a`, `sub/a.txt`),
            // so that words like `iTunes/Finder` or `text/plain` stay as they are.
            let rest: String = std::iter::once(c)
                .chain(
                    chars
                        .clone()
                        .take_while(|n| !n.is_whitespace() && *n != ',' && *n != ')'),
                )
                .collect();
            if is_path(&rest) {
                for _ in 1..rest.chars().count() {
                    chars.next();
                }
                out.push_str("<path>");
                continue;
            }
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
                out.push('…');
                out.push(c);
            }
            continue;
        }
        match c {
            '"' | '`' | '\'' | '«' | '„' | '“' => {
                quote = Some(match c {
                    '«' => '»',
                    '„' => '“',
                    '“' => '”',
                    other => other,
                });
                out.push(c);
            }
            d if d.is_ascii_digit() => {
                while chars
                    .peek()
                    .is_some_and(|n| n.is_ascii_hexdigit() || *n == 'x' || *n == '.' || *n == '_')
                {
                    chars.next();
                }
                out.push('#');
            }
            _ => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub stage: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub pattern: String,
    pub count: u64,
    pub logged: u64,
    /// First message in the original (for display).
    pub example: String,
}

/// Summary (also for `run.json` and the display).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub total: u64,
    pub groups: Vec<Group>,
    pub by_kind: BTreeMap<String, u64>,
    pub by_stage: BTreeMap<String, u64>,
}

impl Summary {
    /// At most `n` lines for console/log, largest groups first.
    pub fn lines(&self, n: usize) -> Vec<String> {
        let mut g: Vec<&Group> = self.groups.iter().collect();
        g.sort_by_key(|g| std::cmp::Reverse(g.count));
        let mut out: Vec<String> = g
            .iter()
            .take(n)
            .map(|g| {
                format!(
                    "{:>7} × {}/{}{}: {}",
                    g.count,
                    g.stage,
                    g.kind,
                    g.source
                        .as_deref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default(),
                    g.example
                )
            })
            .collect();
        if g.len() > n {
            out.push(format!("… {} more groups", g.len() - n));
        }
        out
    }
}

/// Collects errors and writes them compactly.
#[derive(Default)]
pub struct Collector {
    lines: Vec<Problem>,
    groups: BTreeMap<(String, String, Option<String>, String), Group>,
}

impl Collector {
    pub fn new() -> Collector {
        Collector::default()
    }

    pub fn add(&mut self, p: Problem) {
        let mut pat = pattern(&p.message);
        let mut key = (
            p.stage.clone(),
            p.kind.clone(),
            p.source.clone(),
            pat.clone(),
        );
        // Messages with free text (names without path, foreign texts) each produce their own
        // pattern: from `MAX_GROUPS` groups on, everything new falls into a catch-all group per stage
        // and kind, so that memory and log stay bounded even then.
        let overflow = self.groups.len() >= MAX_GROUPS && !self.groups.contains_key(&key);
        if overflow {
            pat = OVERFLOW_PATTERN.to_string();
            key = (p.stage.clone(), p.kind.clone(), None, pat.clone());
        }
        let g = self.groups.entry(key).or_insert_with(|| Group {
            stage: p.stage.clone(),
            kind: p.kind.clone(),
            source: if overflow { None } else { p.source.clone() },
            pattern: pat,
            count: 0,
            logged: 0,
            example: p.message.chars().take(300).collect(),
        });
        g.count += 1;
        if (g.logged as usize) < EXAMPLES {
            g.logged += 1;
            let mut p = p;
            if p.message.len() > 2000 {
                p.message = p.message.chars().take(2000).collect();
                p.message.push('…');
            }
            self.lines.push(p);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn summary(&self) -> Summary {
        let mut s = Summary::default();
        for g in self.groups.values() {
            s.total += g.count;
            *s.by_kind.entry(g.kind.clone()).or_default() += g.count;
            *s.by_stage.entry(g.stage.clone()).or_default() += g.count;
            s.groups.push(g.clone());
        }
        s
    }

    /// Writes `errors.jsonl` (also without errors: then only the summary, so it is visible
    /// that the run was checked). Atomic via a temp file.
    pub fn write(&self, path: &Path) -> std::io::Result<Summary> {
        let summary = self.summary();
        let tmp = path.with_extension("jsonl.tmp");
        {
            let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            for p in &self.lines {
                let mut v = serde_json::to_value(p).unwrap_or_default();
                v["type"] = "problem".into();
                writeln!(f, "{v}")?;
            }
            for g in &summary.groups {
                let mut v = serde_json::to_value(g).unwrap_or_default();
                v["type"] = "group".into();
                writeln!(f, "{v}")?;
            }
            let v = serde_json::json!({
                "type": "summary",
                "total": summary.total,
                "groups": summary.groups.len(),
                "byKind": summary.by_kind,
                "byStage": summary.by_stage,
            });
            writeln!(f, "{v}")?;
            f.flush()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(summary)
    }
}

/// Reads the summary of an `errors.jsonl` (for the viewer): groups and totals. Broken
/// lines are skipped.
pub fn read_summary(path: &Path) -> std::io::Result<Summary> {
    let text = std::fs::read_to_string(path)?;
    let mut s = Summary::default();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] == "group" {
            let g = Group {
                stage: v["stage"].as_str().unwrap_or("").into(),
                kind: v["kind"].as_str().unwrap_or("").into(),
                source: v["source"].as_str().map(Into::into),
                pattern: v["pattern"].as_str().unwrap_or("").into(),
                count: v["count"].as_u64().unwrap_or(0),
                logged: v["logged"].as_u64().unwrap_or(0),
                example: v["example"].as_str().unwrap_or("").into(),
            };
            s.total += g.count;
            *s.by_kind.entry(g.kind.clone()).or_default() += g.count;
            *s.by_stage.entry(g.stage.clone()).or_default() += g.count;
            s.groups.push(g);
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_caps() {
        let mut c = Collector::new();
        for i in 0..1000 {
            c.add(
                Problem::new(
                    "extract",
                    "io",
                    format!("Sector {i} not readable in /a/b{i}.db"),
                )
                .path(format!("/a/b{i}.db")),
            );
        }
        c.add(Problem::new(
            "image",
            "warning",
            "Partition 2: no file system",
        ));
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("errors.jsonl");
        let s = c.write(&p).expect("write");
        assert_eq!(s.total, 1001);
        assert_eq!(s.groups.len(), 2);
        let text = std::fs::read_to_string(&p).expect("read");
        assert_eq!(text.lines().count(), EXAMPLES + 1 + 2 + 1);
        let r = read_summary(&p).expect("summary");
        assert_eq!(r.total, 1001);
        assert_eq!(r.by_kind.get("io"), Some(&1000));
    }

    #[test]
    fn group_count_is_bounded() {
        let mut c = Collector::new();
        // Each message its own pattern (word without digits and path).
        let word = |mut i: usize| {
            let mut s = String::new();
            for _ in 0..4 {
                s.push((b'a' + (i % 26) as u8) as char);
                i /= 26;
            }
            s
        };
        for i in 0..(MAX_GROUPS + 500) {
            c.add(Problem::new(
                "extract",
                "format",
                format!("File {} broken", word(i)),
            ));
        }
        let s = c.summary();
        assert_eq!(s.total, (MAX_GROUPS + 500) as u64);
        assert_eq!(s.groups.len(), MAX_GROUPS + 1);
        let rest = s
            .groups
            .iter()
            .find(|g| g.pattern == OVERFLOW_PATTERN)
            .expect("catch-all group");
        assert_eq!(rest.count, 500);
        assert_eq!(rest.logged as usize, EXAMPLES);
    }

    #[test]
    fn pattern_strips_numbers_and_paths() {
        assert_eq!(
            pattern("Sector 1234 not readable in /x/y.db"),
            pattern("Sector 99 not readable in /z.db")
        );
        assert_eq!(pattern("Offset 0x1F00 \"abc\""), "Offset # \"…\"");
        assert_eq!(pattern("Node “abc” failed"), "Node “…” failed");
        // Words with a slash are not paths.
        assert_eq!(
            pattern("iTunes/Finder backup inside an archive"),
            "iTunes/Finder backup inside an archive"
        );
        assert_eq!(pattern("type text/plain"), "type text/plain");
        assert_eq!(pattern("in sub/a.txt, skipped"), "in <path>, skipped");
        assert_eq!(pattern("at C:\\Users\\x (read)"), "at <path> (read)");
        assert_eq!(pattern("file /a/b.db"), "file <path>");
        assert_eq!(pattern("a/b/c failed"), "<path> failed");
    }

    #[test]
    fn classify_english_messages() {
        assert_eq!(
            classify("Time limit exceeded (data probably damaged), aborted"),
            "timeout"
        );
        assert_eq!(classify("Query time limit exceeded"), "timeout");
        assert_eq!(classify("parser timed out"), "timeout");
        assert_eq!(
            classify("Memory limit exceeded (data probably damaged), aborted"),
            "memory"
        );
        assert_eq!(classify("needed more memory than allowed"), "memory");
        assert_eq!(classify("skipped: crashed the run twice"), "crash");
        assert_eq!(
            classify("internal error while processing the file a.db"),
            "panic"
        );
        assert_eq!(classify("thread 'x' panicked at src/a.rs"), "panic");
        assert_eq!(classify("Sector 12 not readable"), "io");
        assert_eq!(
            classify(
                &crate::temp::TempError::Budget {
                    used: 1,
                    needed: 2,
                    limit: 3
                }
                .to_string()
            ),
            "io"
        );
        assert_eq!(classify("I/O error: unexpected end of file"), "io");
        assert_eq!(classify("unknown magic 0x1234"), "format");
    }

    /// errors.jsonl of older runs carry German messages; they keep their kind.
    #[test]
    fn classify_german_messages_of_old_runs() {
        assert_eq!(
            classify("Zeitbudget überschritten (Daten vermutlich beschädigt), abgebrochen"),
            "timeout"
        );
        assert_eq!(classify("Zeitlimit der Abfrage überschritten"), "timeout");
        assert_eq!(
            classify("Speicherbudget überschritten (Daten vermutlich beschädigt), abgebrochen"),
            "memory"
        );
        assert_eq!(classify("brauchte mehr Speicher als erlaubt"), "memory");
        assert_eq!(classify("Absturz beim Lesen"), "crash");
        assert_eq!(
            classify("übersprungen: brachte den Lauf zweimal zum Absturz"),
            "crash"
        );
        assert_eq!(
            classify("Interner Fehler beim Verarbeiten der Datei a.db"),
            "panic"
        );
        assert_eq!(classify("Sektor 12 nicht lesbar"), "io");
        assert_eq!(classify("E/A-Fehler: unerwartetes Ende"), "io");
        assert_eq!(classify("unbekannte Signatur"), "format");
    }
}
