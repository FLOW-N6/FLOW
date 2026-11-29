//! The diagnostic report (ADR 0090 §7, ADR 0091 phase 8).
//!
//! Built from the ring buffer of this process and the diagnostic logs of every FLOW program in
//! the log folder (so a crash of another process or an earlier session is in it too). Every line
//! passes a PII gate before it is shown; a line that looks like a name, an address or a path is
//! withheld and only counted. The report is shown in full; FLOW sends nothing. The user copies
//! it, saves it, or opens a prefilled GitHub issue in the browser and submits it there.

use std::path::Path;

/// Where issues are created.
pub const ISSUE_BASE: &str = "https://github.com/FLOW-N6/FLOW/issues/new?template=bug_report.yml";
/// Longest issue address; longer reports are cut (the full one is offered as a file).
pub const MAX_URL: usize = 7_000;
/// Events of earlier sessions older than this are not read.
const MAX_AGE_SECS: u64 = 7 * 86_400;
/// At most this many events in the report (newest kept).
const MAX_EVENTS: usize = 300;

/// A finished report.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagReport {
    /// The report as shown and as attached.
    pub text: String,
    /// Prefilled issue (fields `program`, `version`, `os`, `logs`); the report may be cut.
    pub issue_url: String,
    /// Events in the report.
    pub events: usize,
    /// Lines withheld by the PII gate.
    pub withheld: usize,
    /// The report in the issue address is shortened; attach the full text.
    pub truncated: bool,
}

/// Builds the report. `program_label` is the option of the issue template's `program` field
/// (`FLOW Explore`, `Command line (flowN6)`, …).
pub fn build(log_dir: Option<&Path>, program_label: &str) -> DiagReport {
    let mut events: Vec<serde_json::Value> = Vec::new();
    if let Some(dir) = log_dir {
        events.extend(read_dir_events(dir));
    }
    // This process: the ring buffer has what the file may not have yet (or no file at all).
    let session = crate::session().to_string();
    events.retain(|e| e["session"].as_str() != Some(session.as_str()));
    events.extend(crate::ring_snapshot());
    events.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    let keep = events.len().saturating_sub(MAX_EVENTS);
    let events: Vec<_> = events.into_iter().skip(keep).collect();

    let mut withheld = 0;
    let mut lines = Vec::new();
    for e in &events {
        if suspect_event(e) {
            withheld += 1;
        } else {
            lines.push(render(e));
        }
    }
    let os = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    let mut text = String::new();
    text.push_str("FLOW diagnostic report\n");
    text.push_str(&format!(
        "program: {} ({program_label})\n",
        crate::program()
    ));
    text.push_str(&format!("version: {}\n", crate::version()));
    text.push_str(&format!("os: {os}\n"));
    text.push_str(&format!("events: {}", lines.len()));
    if withheld > 0 {
        text.push_str(&format!(" ({withheld} withheld by the PII check)"));
    }
    text.push_str("\n\n");
    for l in &lines {
        text.push_str(l);
        text.push('\n');
    }

    let base = format!(
        "{ISSUE_BASE}&program={}&version={}&os={}&logs=",
        enc(program_label),
        enc(crate::version()),
        enc(&os)
    );
    let mut logs = text.clone();
    let mut truncated = false;
    while base.len() + enc(&logs).len() > MAX_URL && !logs.is_empty() {
        // Keep the header and the newest events: drop the oldest event line.
        truncated = true;
        let header_end = logs.find("\n\n").map_or(0, |i| i + 2);
        match logs[header_end..].find('\n') {
            Some(n) => logs.replace_range(header_end..header_end + n + 1, ""),
            None => logs.truncate(header_end),
        }
    }
    if truncated {
        logs.push_str("(shortened; the full report is attached as a file)\n");
    }
    DiagReport {
        issue_url: format!("{base}{}", enc(&logs)),
        events: lines.len(),
        withheld,
        truncated,
        text,
    }
}

fn read_dir_events(dir: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    let now = std::time::SystemTime::now();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let fresh = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|d| d.as_secs() <= MAX_AGE_SECS);
        if !fresh {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        out.extend(
            text.lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()),
        );
    }
    out
}

/// One event as one line: time, level, program, code, fields, spans.
fn render(e: &serde_json::Value) -> String {
    let mut s = format!(
        "{} {:<5} {} {}",
        e["ts"].as_str().unwrap_or("?"),
        e["level"].as_str().unwrap_or("?"),
        e["program"].as_str().unwrap_or("?"),
        e["code"].as_str().unwrap_or("?"),
    );
    if let Some(f) = e.get("fields").filter(|f| f.is_object()) {
        s.push(' ');
        s.push_str(&f.to_string());
    }
    if let Some(sp) = e.get("spans").and_then(|v| v.as_array()) {
        let names: Vec<&str> = sp.iter().filter_map(|x| x["name"].as_str()).collect();
        if !names.is_empty() {
            s.push_str(&format!(" in {}", names.join(">")));
        }
    }
    s
}

/// Whether any text value of the event's fields or spans looks like case data ([`pii_suspect`]).
/// Numbers are technical by type; ids and hashes in hex are skipped.
fn suspect_event(e: &serde_json::Value) -> bool {
    fn walk(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::String(s) => {
                let hex = s.len() >= 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
                !hex && pii_suspect(s)
            }
            serde_json::Value::Array(a) => a.iter().any(walk),
            serde_json::Value::Object(m) => m.values().any(walk),
            _ => false,
        }
    }
    ["fields", "spans"]
        .iter()
        .any(|k| e.get(*k).is_some_and(walk))
}

/// Second net (ADR 0090 §6.5): the log holds technical values only, so a text that looks like an
/// e-mail address, a path of a user or a drive, an IP address or a long number is a bug
/// somewhere; its event is withheld rather than shown.
pub fn pii_suspect(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("canary") {
        return true;
    }
    // E-mail address.
    if let Some(at) = line.find('@') {
        let before = line[..at].chars().last().is_some_and(char::is_alphanumeric);
        let after = line[at + 1..].contains('.');
        if before && after {
            return true;
        }
    }
    // Paths of users and drives.
    for p in [
        "/home/",
        "/users/",
        "\\users\\",
        "/private/var/",
        "/mnt/",
        "/media/",
        "/volumes/",
    ] {
        if lower.contains(p) {
            return true;
        }
    }
    let b = line.as_bytes();
    for i in 0..b.len().saturating_sub(2) {
        // `C:\` or `C:/` after a non-letter.
        if b[i].is_ascii_alphabetic()
            && b[i + 1] == b':'
            && (b[i + 2] == b'\\' || b[i + 2] == b'/')
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    // IPv4 address and long digit runs (phone numbers, IMEIs, account numbers). Timestamps and
    // ids of the log are excluded by their shape (dashes, colons, hex mixed with letters).
    let mut run = 0;
    let mut dots = 0;
    let mut groups = 0;
    for &c in b {
        if c.is_ascii_digit() {
            run += 1;
            if run >= 9 {
                return true;
            }
        } else {
            if run > 0 {
                groups += 1;
            }
            if c == b'.' && run > 0 && run <= 3 {
                dots += 1;
                if dots == 3 && groups >= 3 {
                    return true;
                }
            } else {
                dots = 0;
                groups = 0;
            }
            run = 0;
        }
    }
    false
}

/// Percent-encoding for a URL query value.
fn enc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pii_gate() {
        for bad in [
            "x anna.muster@example.org",
            r"x C:\Users\Anna\case.db",
            "x /home/anna/x",
            "x 192.168.1.20",
            "x +41791234567",
            "x CANARY-7f3a",
        ] {
            assert!(pii_suspect(bad), "{bad}");
        }
        for good in [
            "crates/flown6-engine/src/runner.rs:1708",
            "android/com.example.chat/messages",
            "rusqlite-0.43.0/src/row.rs:12",
            "NotFound",
        ] {
            assert!(!pii_suspect(good), "{good}");
        }
        let ok = serde_json::json!({"fields": {"run": "3d0419559b77467123456789abcdef12", "size": 123456789012u64}});
        assert!(!suspect_event(&ok));
        let bad = serde_json::json!({"fields": {"file": "C:/Users/Anna/x.db"}});
        assert!(suspect_event(&bad));
    }

    #[test]
    fn issue_url_fits() {
        let r = build(None, "Command line (flowN6)");
        assert!(r.issue_url.starts_with(ISSUE_BASE));
        assert!(r.issue_url.len() <= MAX_URL + 200);
        assert!(r.text.starts_with("FLOW diagnostic report"));
    }
}
