//! Volatile data of the running system (ADR 0063): processes, network connections, sessions,
//! interfaces, ARP, routes and system information, in order of their volatility and before
//! a disk acquisition. Plus the memory ([`acquire_memory`]).
//!
//! The result is a new folder with one JSON file per area (with the UTC time of
//! collection), the unmodified output of the called tools under `raw/`, a
//! hash list `volatile.files.csv` (SHA-256 per file) and the report `volatile.acquire.json`/
//! `.txt`.
//!
//! Linux reads `/proc` directly (no external programs). Windows and macOS call built-in
//! tools; their raw output is kept. The parsers here are platform-independent and
//! are tested under Linux.

use crate::live::LiveInfo;
use crate::util::{now_ms, utc};
use crate::{AcquireError, Event, Result, TOOL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "volatile_memory.rs"]
pub mod memory;
pub use memory::{MemFormat, MemoryRange, MemoryReport, acquire_memory};

#[cfg(target_os = "linux")]
#[path = "volatile_linux.rs"]
mod platform;

#[cfg(windows)]
#[path = "volatile_windows.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "volatile_macos.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;
    pub const STEPS: u64 = 0;
    pub fn run(_ctx: &mut Ctx) -> Result<()> {
        Err(AcquireError::Io(io::Error::new(
            io::ErrorKind::Unsupported,
            "Volatile data cannot be collected on this operating system",
        )))
    }
}

/// File name of the hash list in the result folder.
pub const FILES_CSV: &str = "volatile.files.csv";
/// Base of the report (`volatile.acquire.json`, `volatile.acquire.txt`).
pub const REPORT_BASE: &str = "volatile";

// ------------------------------------------------------------------ Records

/// A process.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Process {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ppid: Option<u32>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmdline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    /// Start time in UTC (`2026-11-14T08:00:01.250Z`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// Session (Windows: session name, Linux/macOS: empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Linux: state from `/proc/<pid>/stat` (R, S, Z …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// A network connection or an open socket.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    /// `tcp`, `tcp6`, `udp`, `udp6`.
    pub proto: String,
    /// `127.0.0.1:631`, `[::1]:631`.
    pub local: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// `LISTEN`, `ESTABLISHED`, … (Windows: as `netstat` prints it in the system language).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inode: Option<u64>,
}

/// An open port on which a service listens (derived from the connections).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Listening {
    pub proto: String,
    pub address: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
}

/// A logged-on session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub user: String,
    /// Terminal or session name (`tty1`, `console`, `rdp-tcp#0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Logon time: UTC (Linux) or as printed by the tool (local time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// This session runs FLOW (Windows `query user`: `>`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub current: bool,
}

/// An address of an interface.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IfAddr {
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netmask: Option<String>,
}

/// A network interface.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Interface {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<IfAddr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gateways: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dns: Vec<String>,
}

/// An entry in the ARP or neighbour cache.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArpEntry {
    pub ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// `dynamic`/`static` (Windows, in the system language), flags (Linux), `permanent` (macOS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// A route.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    /// Destination with prefix length (`0.0.0.0/0`, `fe80::/64`) or as printed (macOS `default`).
    pub destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<String>,
}

/// System information and clock at the time of collection.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub os: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// Boot time of the system in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<f64>,
    /// Time zone (`Europe/Zurich`, `W. Europe Standard Time`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Abbreviation of the current zone (`CET`, `CEST`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone_abbr: Option<String>,
    /// Offset of local time from UTC in seconds (CET: 3600).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_offset_secs: Option<i64>,
    /// System clock in UTC when read (compare against a reference clock and note in the log).
    pub clock_utc: String,
    /// The same time as the system's local time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_local: Option<String>,
}

// ------------------------------------------------------------------ Report

/// A written file with hash.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileHash {
    /// Path relative to the result folder (`/` as separator).
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub written: String,
}

/// An area of the collection.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SectionInfo {
    pub name: String,
    pub label: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub records: usize,
    pub collected: String,
    pub duration_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A called tool (Windows, macOS).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolRun {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Report of the volatile data collection.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VolatileReport {
    pub version: u32,
    pub tool: String,
    /// `done`, `failed`, `cancelled`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started: String,
    pub finished: String,
    pub duration_secs: f64,
    pub dir: String,
    pub live: LiveInfo,
    pub sections: Vec<SectionInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolRun>,
    pub files: Vec<FileHash>,
    /// Hash list and its SHA-256 (covers all files except the report).
    pub files_list: String,
    pub files_list_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_file: Option<String>,
    /// Seal of this report (ADR 0091 phase 7); covers the hash list as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<crate::report::Seal>,
}

impl crate::report::Sealable for VolatileReport {
    fn seal_slot(&mut self) -> &mut Option<crate::report::Seal> {
        &mut self.seal
    }
}

impl VolatileReport {
    pub fn text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "FLOW – Volatile data of the running system");
        let _ = writeln!(s, "==========================================\n");
        let _ = writeln!(s, "Tool:          {}", self.tool);
        let _ = writeln!(
            s,
            "State:         {}",
            match self.state.as_str() {
                "done" => "completed",
                "cancelled" => "cancelled",
                _ => "failed",
            }
        );
        if let Some(e) = &self.error {
            let _ = writeln!(s, "Error:         {e}");
        }
        let _ = writeln!(s, "Start (UTC):   {}", self.started);
        let _ = writeln!(s, "End (UTC):     {}", self.finished);
        let _ = writeln!(s, "Duration:      {:.1} s", self.duration_secs);
        let _ = writeln!(s, "Folder:        {}", self.dir);
        let _ = writeln!(s, "\nRunning system");
        let _ = writeln!(s, "  Host:        {}", self.live.host);
        let _ = writeln!(s, "  User:        {}", self.live.user);
        let _ = writeln!(
            s,
            "  Privileges:  {}",
            if self.live.elevated {
                "Administrator/root"
            } else {
                "restricted (not all processes and connections visible)"
            }
        );
        let _ = writeln!(s, "  System:      {}", self.live.os);
        let _ = writeln!(s, "  Program:     {}", self.live.program);
        let _ = writeln!(
            s,
            "  Collecting changes the system itself (own process, started tools, written files)."
        );
        let _ = writeln!(s, "\nAreas (in order of collection)");
        for sec in &self.sections {
            let _ = writeln!(
                s,
                "  {:<34} {:>6} entries  {}  {}{}",
                sec.label,
                sec.records,
                sec.collected,
                sec.file.as_deref().unwrap_or("-"),
                sec.error
                    .as_deref()
                    .map(|e| format!("  ERROR: {e}"))
                    .unwrap_or_default()
            );
        }
        if !self.tools.is_empty() {
            let _ = writeln!(s, "\nCalled tools");
            for t in &self.tools {
                let _ = writeln!(
                    s,
                    "  {}  {}  → {}{}",
                    t.started,
                    t.command,
                    t.file.as_deref().unwrap_or("-"),
                    match (&t.error, t.exit_code) {
                        (Some(e), _) => format!("  ERROR: {e}"),
                        (None, Some(c)) if c != 0 => format!("  (exit code {c})"),
                        _ => String::new(),
                    }
                );
            }
        }
        let _ = writeln!(s, "\nFiles (SHA-256)");
        for f in &self.files {
            let _ = writeln!(s, "  {}  {:>10}  {}", f.sha256, f.bytes, f.path);
        }
        let _ = writeln!(
            s,
            "\nHash list:     {}\nSHA-256:       {}",
            self.files_list, self.files_list_sha256
        );
        if !self.warnings.is_empty() {
            let _ = writeln!(s, "\nNotes");
            for w in &self.warnings {
                let _ = writeln!(s, "  - {w}");
            }
        }
        s
    }

    /// Writes `volatile.acquire.json` and `.txt` into the result folder.
    pub fn save(&mut self, dir: &Path) -> io::Result<PathBuf> {
        let json = dir.join(format!("{REPORT_BASE}.acquire.json"));
        self.report_file = Some(json.display().to_string());
        let list = dir.join(&self.files_list);
        let list = list.is_file().then_some(list);
        crate::report::apply_seal(self, None, list.as_deref().as_slice())?;
        let body = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        std::fs::write(&json, body)?;
        let mut text = self.text();
        if let Some(seal) = &self.seal {
            text.push_str(&format!(
                "\nSeal (SHA-256 of the report): {}\n",
                seal.report
            ));
        }
        std::fs::write(dir.join(format!("{REPORT_BASE}.acquire.txt")), text)?;
        Ok(json)
    }
}

// ------------------------------------------------------------------ Flow

/// State of a running collection; the platform parts write through it.
pub struct Ctx<'a> {
    dir: PathBuf,
    host: String,
    files: Vec<FileHash>,
    sections: Vec<SectionInfo>,
    tools: Vec<ToolRun>,
    warnings: Vec<String>,
    on: &'a mut dyn FnMut(Event),
    cancel: &'a AtomicBool,
    done: u64,
    total: u64,
    /// File of the current area (for [`SectionInfo::file`]).
    current_file: Option<String>,
    current_records: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a, T> {
    section: &'a str,
    /// Time of collection (UTC, milliseconds).
    collected: String,
    collected_unix_ms: i64,
    host: &'a str,
    /// Where the data comes from (`/proc/net/tcp`, `netstat -ano`, …).
    source: &'a str,
    count: usize,
    records: &'a [T],
}

impl Ctx<'_> {
    fn write_file(&mut self, rel: &str, data: &[u8]) -> io::Result<()> {
        let path = rel
            .split('/')
            .fold(self.dir.clone(), |p, part| p.join(part));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        f.write_all(data)?;
        f.sync_all()?;
        self.files.push(FileHash {
            path: rel.to_string(),
            bytes: data.len() as u64,
            sha256: crate::hash::hex(&Sha256::digest(data)),
            written: iso_ms(now_ms()),
        });
        Ok(())
    }

    /// Unmodified output of a tool or copy of a system file under `raw/`.
    pub fn raw(&mut self, name: &str, data: &[u8]) -> Option<String> {
        let rel = format!("raw/{name}");
        match self.write_file(&rel, data) {
            Ok(()) => Some(rel),
            Err(e) => {
                self.warn(format!("{rel} not written: {e}"));
                None
            }
        }
    }

    /// A tool was called (log in the report).
    pub fn tool(&mut self, run: ToolRun) {
        self.tools.push(run);
    }

    /// Records of an area as `<name>.json`, with the time of collection.
    pub fn records<T: Serialize>(
        &mut self,
        name: &str,
        source: &str,
        collected_ms: i64,
        records: &[T],
    ) -> io::Result<usize> {
        let env = Envelope {
            section: name,
            collected: iso_ms(collected_ms),
            collected_unix_ms: collected_ms,
            host: &self.host,
            source,
            count: records.len(),
            records,
        };
        let body = serde_json::to_vec_pretty(&env).map_err(io::Error::other)?;
        let rel = format!("{name}.json");
        self.write_file(&rel, &body)?;
        self.current_file = Some(rel);
        self.current_records = records.len();
        Ok(records.len())
    }

    pub fn log(&mut self, message: String) {
        (self.on)(Event::Log { message });
    }

    pub fn warn(&mut self, message: String) {
        self.log(format!("Note: {message}"));
        self.warnings.push(message);
    }

    /// An area: check for cancellation, report, run. An error is recorded, the collection
    /// goes on (the other areas are still valuable).
    pub fn step(
        &mut self,
        name: &str,
        label: &str,
        f: impl FnOnce(&mut Ctx) -> io::Result<()>,
    ) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(AcquireError::Cancelled);
        }
        (self.on)(Event::Phase {
            phase: "volatile".into(),
            label: label.to_string(),
        });
        let t = now_ms();
        self.current_file = None;
        self.current_records = 0;
        let r = f(self);
        let mut sec = SectionInfo {
            name: name.to_string(),
            label: label.to_string(),
            ok: r.is_ok(),
            file: self.current_file.take(),
            records: self.current_records,
            collected: iso_ms(t),
            duration_ms: now_ms() - t,
            error: None,
        };
        if let Err(e) = r {
            self.warn(format!("{label}: {e}"));
            sec.error = Some(e.to_string());
        }
        self.sections.push(sec);
        self.done += 1;
        (self.on)(Event::Progress {
            phase: "volatile".into(),
            done: self.done,
            total: self.total,
            bad_bytes: 0,
            level: 0,
            rate: 0.0,
        });
        Ok(())
    }
}

/// Collects the volatile data of this computer into the new folder `out_dir` (must not
/// exist). Areas that fail appear with their error in the report; cancelling via `cancel`
/// returns a report with state `cancelled`.
pub fn collect_volatile(
    out_dir: &Path,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<VolatileReport> {
    if out_dir.as_os_str().is_empty() {
        return Err(AcquireError::Input("Destination folder missing".into()));
    }
    if out_dir.exists() {
        return Err(AcquireError::Input(format!(
            "The destination folder {} already exists. Volatile data always goes into a new folder.",
            out_dir.display()
        )));
    }
    if let Some(parent) = out_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| AcquireError::Write {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    std::fs::create_dir(out_dir)
        .and_then(|()| std::fs::create_dir(out_dir.join("raw")))
        .map_err(|e| AcquireError::Write {
            path: out_dir.to_path_buf(),
            source: e,
        })?;
    let started = now_ms();
    let live = LiveInfo::collect(false, Vec::new(), None);
    let mut warnings = Vec::new();
    if !live.elevated {
        warnings.push(
            "Without administrator or root privileges: processes and connections of other users are partly missing (paths, command lines, associated processes)."
                .to_string(),
        );
    }
    let sys_root = PathBuf::from(if cfg!(windows) {
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
    } else {
        "/".into()
    });
    let target_disks = crate::live::backing_disks(out_dir);
    if !target_disks.is_empty()
        && crate::live::backing_disks(&sys_root)
            .iter()
            .any(|d| target_disks.contains(d))
    {
        warnings.push(
            "The destination folder is on the system disk: writing can overwrite free space containing deleted data. Better choose an external target."
                .to_string(),
        );
    }
    for w in &warnings {
        on(Event::Log {
            message: format!("Note: {w}"),
        });
    }
    let mut ctx = Ctx {
        dir: out_dir.to_path_buf(),
        host: live.host.clone(),
        files: Vec::new(),
        sections: Vec::new(),
        tools: Vec::new(),
        warnings,
        on,
        cancel,
        done: 0,
        total: platform::STEPS,
        current_file: None,
        current_records: 0,
    };
    let result = platform::run(&mut ctx);
    let (state, error) = match result {
        Ok(()) => ("done", None),
        Err(AcquireError::Cancelled) => ("cancelled", Some("Cancelled".to_string())),
        Err(e) => ("failed", Some(e.to_string())),
    };
    // Hash list over all written files.
    let mut csv = String::from("path,bytes,sha256,written\n");
    for f in &ctx.files {
        let _ = writeln!(
            csv,
            "{},{},{},{}",
            csv_field(&f.path),
            f.bytes,
            f.sha256,
            f.written
        );
    }
    let csv_path = out_dir.join(FILES_CSV);
    std::fs::write(&csv_path, csv.as_bytes()).map_err(|e| AcquireError::Write {
        path: csv_path.clone(),
        source: e,
    })?;
    let finished = now_ms();
    let mut report = VolatileReport {
        version: 1,
        tool: TOOL.to_string(),
        state: state.to_string(),
        error,
        started: iso_ms(started),
        finished: iso_ms(finished),
        duration_secs: (finished - started) as f64 / 1000.0,
        dir: out_dir.display().to_string(),
        live,
        sections: ctx.sections,
        tools: ctx.tools,
        files: ctx.files,
        files_list: FILES_CSV.to_string(),
        files_list_sha256: crate::hash::hex(&Sha256::digest(csv.as_bytes())),
        warnings: ctx.warnings,
        report_file: None,
        seal: None,
    };
    report.save(out_dir).map_err(|e| AcquireError::Write {
        path: out_dir.to_path_buf(),
        source: e,
    })?;
    on(Event::Phase {
        phase: "done".into(),
        label: "Volatile data collected".into(),
    });
    Ok(report)
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

// ------------------------------------------------------------------ Time

/// `2026-11-14T08:00:01.250Z`
pub fn iso_ms(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = utc(ms.div_euclid(1000));
    format!(
        "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:03}Z",
        ms.rem_euclid(1000)
    )
}

/// Local time with offset from UTC: `2026-11-14T09:00:01.250+01:00`.
pub fn iso_local(ms: i64, offset_secs: i64) -> String {
    let local = ms + offset_secs * 1000;
    let (y, mo, d, h, mi, s) = utc(local.div_euclid(1000));
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let o = offset_secs.abs();
    format!(
        "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:03}{sign}{:02}:{:02}",
        local.rem_euclid(1000),
        o / 3600,
        (o % 3600) / 60
    )
}

/// Unix seconds from a calendar date (UTC).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ------------------------------------------------------------------ Helpers (Unix)

/// Offset of local time from UTC and abbreviation of the zone at time `secs`.
#[cfg(unix)]
pub(crate) fn local_offset(secs: i64) -> Option<(i64, String)> {
    let t = secs as libc::time_t;
    // SAFETY: `tm` is plain data; localtime_r fills it completely.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers point to valid, local memory.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }
    let zone = if tm.tm_zone.is_null() {
        String::new()
    } else {
        // SAFETY: tm_zone points to a NUL-terminated, static string of the libc.
        unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }
            .to_string_lossy()
            .into_owned()
    };
    Some((tm.tm_gmtoff as i64, zone))
}

/// Name of the time zone: `TZ`, `/etc/timezone` or the target of `/etc/localtime`.
#[cfg(unix)]
pub(crate) fn timezone_name() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ")
        && !tz.trim().is_empty()
    {
        return Some(tz.trim().trim_start_matches(':').to_string());
    }
    if let Ok(s) = std::fs::read_to_string("/etc/timezone")
        && !s.trim().is_empty()
    {
        return Some(s.trim().to_string());
    }
    let link = std::fs::read_link("/etc/localtime").ok()?;
    let s = link.to_string_lossy();
    s.split_once("zoneinfo/").map(|(_, z)| z.to_string())
}

/// Clock and time zone (Unix) into a [`SystemInfo`].
#[cfg(unix)]
pub(crate) fn fill_clock(si: &mut SystemInfo, now: i64) {
    si.clock_utc = iso_ms(now);
    if let Some((off, abbr)) = local_offset(now.div_euclid(1000)) {
        si.utc_offset_secs = Some(off);
        si.clock_local = Some(iso_local(now, off));
        si.timezone_abbr = (!abbr.is_empty()).then_some(abbr);
    }
    si.timezone = timezone_name();
}

/// Interfaces and addresses via `getifaddrs` (Linux, macOS).
#[cfg(unix)]
pub(crate) fn ifaddrs() -> io::Result<Vec<Interface>> {
    use std::ffi::CStr;
    use std::net::IpAddr;
    /// # Safety
    /// `sa` is null or points to a valid `sockaddr` matching its family.
    unsafe fn ip(sa: *const libc::sockaddr) -> Option<IpAddr> {
        if sa.is_null() {
            return None;
        }
        // SAFETY: valid per precondition; the family determines the type.
        unsafe {
            match (*sa).sa_family as i32 {
                libc::AF_INET => {
                    let s = &*(sa.cast::<libc::sockaddr_in>());
                    Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(s.sin_addr.s_addr))))
                }
                libc::AF_INET6 => {
                    let s = &*(sa.cast::<libc::sockaddr_in6>());
                    Some(IpAddr::V6(Ipv6Addr::from(s.sin6_addr.s6_addr)))
                }
                _ => None,
            }
        }
    }
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid output pointer.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut map: BTreeMap<String, Interface> = BTreeMap::new();
    let mut p = head;
    while !p.is_null() {
        // SAFETY: elements of the list returned by getifaddrs, valid until freeifaddrs.
        let ifa = unsafe { &*p };
        let name = if ifa.ifa_name.is_null() {
            String::new()
        } else {
            // SAFETY: NUL-terminated name from getifaddrs.
            unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned()
        };
        let e = map.entry(name.clone()).or_insert_with(|| Interface {
            name,
            up: Some(ifa.ifa_flags & (libc::IFF_UP as libc::c_uint) != 0),
            ..Default::default()
        });
        // SAFETY: addresses from getifaddrs match their family or are null.
        if let Some(a) = unsafe { ip(ifa.ifa_addr) } {
            e.addresses.push(IfAddr {
                address: a.to_string(),
                // SAFETY: as above.
                netmask: unsafe { ip(ifa.ifa_netmask) }.map(|m| m.to_string()),
            });
        }
        p = ifa.ifa_next;
    }
    // SAFETY: `head` comes from getifaddrs and is freed exactly once.
    unsafe { libc::freeifaddrs(head) };
    Ok(map.into_values().collect())
}

/// Runs a tool without a window, with a time limit; returns exit code, stdout and stderr.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn capture(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> io::Result<(Option<i32>, Vec<u8>, Vec<u8>)> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Keep the output bounded (a runaway tool must not fill the memory),
    // but keep draining the rest so that the tool does not hang on a full pipe.
    const MAX_OUTPUT: u64 = 256 << 20;
    fn drain(r: Option<impl Read>) -> Vec<u8> {
        let mut b = Vec::new();
        if let Some(mut r) = r {
            let _ = (&mut r).take(MAX_OUTPUT).read_to_end(&mut b);
            let _ = io::copy(&mut r, &mut io::sink());
        }
        b
    }
    let out = child.stdout.take();
    let err = child.stderr.take();
    let t_out = std::thread::spawn(move || drain(out));
    let t_err = std::thread::spawn(move || drain(err));
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    };
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    match status {
        Some(s) => Ok((s.code(), stdout, stderr)),
        None => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("cancelled after {} s", timeout.as_secs()),
        )),
    }
}

/// Runs a tool, stores its output under `raw/<raw_name>` and logs the
/// call. Returns the output as text (`decode`).
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn run_tool(
    ctx: &mut Ctx,
    mut cmd: std::process::Command,
    shown: &str,
    raw_name: &str,
    decode: fn(&[u8]) -> String,
) -> io::Result<String> {
    let started = iso_ms(now_ms());
    match capture(&mut cmd, std::time::Duration::from_secs(120)) {
        Ok((code, stdout, stderr)) => {
            let file = ctx.raw(raw_name, &stdout);
            if !stderr.is_empty() {
                ctx.raw(&format!("{raw_name}.stderr"), &stderr);
            }
            ctx.tool(ToolRun {
                command: shown.to_string(),
                file,
                exit_code: code,
                started,
                error: None,
            });
            if stdout.is_empty() && code != Some(0) {
                let msg = decode(&stderr);
                return Err(io::Error::other(format!(
                    "{shown}: exit code {}{}",
                    code.map_or("-".to_string(), |c| c.to_string()),
                    if msg.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", msg.trim())
                    }
                )));
            }
            Ok(decode(&stdout))
        }
        Err(e) => {
            ctx.tool(ToolRun {
                command: shown.to_string(),
                file: None,
                exit_code: None,
                started,
                error: Some(e.to_string()),
            });
            Err(io::Error::new(e.kind(), format!("{shown}: {e}")))
        }
    }
}

// ------------------------------------------------------------------ Parsers: general

/// Open ports from the connections: TCP in state `LISTEN` (Windows also in the system language:
/// remote `0.0.0.0:0`/`[::]:0`), UDP without remote. Process names from `procs`.
pub fn listening(conns: &[Connection], procs: &[Process]) -> Vec<Listening> {
    let names: BTreeMap<u32, &str> = procs.iter().map(|p| (p.pid, p.name.as_str())).collect();
    let mut out: Vec<Listening> = conns
        .iter()
        .filter(|c| {
            let st = c.state.as_deref().unwrap_or("");
            let unbound_remote = c
                .remote
                .as_deref()
                .is_none_or(|r| matches!(r, "0.0.0.0:0" | "[::]:0" | "*:*" | "*.*" | "*:0" | ""));
            if c.proto.starts_with("tcp") {
                st.eq_ignore_ascii_case("LISTEN")
                    || st.eq_ignore_ascii_case("LISTENING")
                    || (unbound_remote
                        && !st.is_empty()
                        && c.remote.is_some()
                        && is_windows_listen(st))
            } else {
                unbound_remote
            }
        })
        .filter_map(|c| {
            let (addr, port) = split_host_port(&c.local)?;
            Some(Listening {
                proto: c.proto.clone(),
                address: addr,
                port,
                pid: c.pid,
                process: c
                    .process
                    .clone()
                    .or_else(|| c.pid.and_then(|p| names.get(&p).map(|s| s.to_string()))),
            })
        })
        .collect();
    out.sort_by(|a, b| (a.port, &a.proto, &a.address).cmp(&(b.port, &b.proto, &b.address)));
    out.dedup();
    out
}

/// `netstat` under Windows translates `LISTENING` (de: `ABHÖREN`, fr: `ÉCOUTE`).
fn is_windows_listen(st: &str) -> bool {
    let s = st.to_lowercase();
    [
        "abhören",
        "abh",
        "écoute",
        "ecoute",
        "in ascolto",
        "escuchando",
    ]
    .iter()
    .any(|x| s.starts_with(x))
}

/// `127.0.0.1:80` → (`127.0.0.1`, 80); `[::1]:80`; `*:80`; BSD `127.0.0.1.80`, `*.80`.
pub fn split_host_port(s: &str) -> Option<(String, u16)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (h, p) = rest.split_once("]:")?;
        return Some((h.to_string(), p.parse().ok()?));
    }
    let (h, p) = s.rsplit_once(':').or_else(|| s.rsplit_once('.'))?;
    Some((h.to_string(), p.parse().ok()?))
}

/// Formats the remote as `ip:port`, IPv6 in brackets.
fn host_port(ip: &str, port: &str) -> String {
    if ip.contains(':') {
        format!("[{ip}]:{port}")
    } else {
        format!("{ip}:{port}")
    }
}

// ------------------------------------------------------------------ Parsers: Linux /proc

/// Address from `/proc/net/tcp*`: `0100007F:0277` → `127.0.0.1:631`. The kernel prints the
/// address as 32-bit words in machine order (here: little-endian, x86/ARM).
pub fn proc_net_addr(s: &str) -> Option<String> {
    let (a, p) = s.split_once(':')?;
    let port = u16::from_str_radix(p, 16).ok()?;
    match a.len() {
        8 => {
            let w = u32::from_str_radix(a, 16).ok()?;
            Some(format!("{}:{port}", Ipv4Addr::from(w.to_le_bytes())))
        }
        32 => {
            let mut b = [0u8; 16];
            for i in 0..4 {
                let w = u32::from_str_radix(a.get(i * 8..i * 8 + 8)?, 16).ok()?;
                b[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            Some(format!("[{}]:{port}", Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

fn tcp_state(n: u8, udp: bool) -> String {
    if udp {
        return match n {
            1 => "ESTABLISHED",
            7 => "UNCONN",
            _ => "UNKNOWN",
        }
        .to_string();
    }
    match n {
        1 => "ESTABLISHED",
        2 => "SYN_SENT",
        3 => "SYN_RECV",
        4 => "FIN_WAIT1",
        5 => "FIN_WAIT2",
        6 => "TIME_WAIT",
        7 => "CLOSE",
        8 => "CLOSE_WAIT",
        9 => "LAST_ACK",
        10 => "LISTEN",
        11 => "CLOSING",
        12 => "NEW_SYN_RECV",
        _ => "UNKNOWN",
    }
    .to_string()
}

/// `/proc/net/tcp`, `tcp6`, `udp`, `udp6` (`proto` = file name).
pub fn parse_proc_net(text: &str, proto: &str) -> Vec<Connection> {
    let udp = proto.starts_with("udp");
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 10 {
                return None;
            }
            let st = u8::from_str_radix(f[3], 16).ok()?;
            Some(Connection {
                proto: proto.to_string(),
                local: proc_net_addr(f[1])?,
                remote: Some(proc_net_addr(f[2])?),
                state: Some(tcp_state(st, udp)),
                uid: f[7].parse().ok(),
                inode: f[9].parse().ok(),
                ..Default::default()
            })
        })
        .collect()
}

/// `/proc/<pid>/stat`: (pid, comm, state, ppid, start time in ticks since boot).
pub fn parse_proc_stat(text: &str) -> Option<(u32, String, String, u32, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let pid = text.get(..open)?.trim().parse().ok()?;
    let comm = text.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    // rest[0] = state (field 3), rest[1] = ppid (4), rest[19] = starttime (22).
    Some((
        pid,
        comm,
        rest.first()?.to_string(),
        rest.get(1)?.parse().ok()?,
        rest.get(19)?.parse().ok()?,
    ))
}

/// Real UID from `/proc/<pid>/status`.
pub fn parse_status_uid(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// `/etc/passwd`: UID → name.
pub fn parse_passwd(text: &str) -> BTreeMap<u32, String> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            Some((f.get(2)?.parse().ok()?, f.first()?.to_string()))
        })
        .collect()
}

/// `/proc/<pid>/cmdline` (NUL-separated) as one line; arguments with whitespace in `"…"`.
pub fn join_cmdline(raw: &[u8]) -> String {
    raw.split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| {
            let s = String::from_utf8_lossy(a);
            if s.contains([' ', '\t']) {
                format!("\"{s}\"")
            } else {
                s.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `btime` (boot, Unix seconds) from `/proc/stat`.
pub fn parse_btime(text: &str) -> Option<i64> {
    text.lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

/// `PRETTY_NAME` from `/etc/os-release`.
pub fn parse_os_release(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim().trim_matches('"').to_string())
}

/// `/proc/net/arp`.
pub fn parse_proc_arp(text: &str) -> Vec<ArpEntry> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 6 {
                return None;
            }
            Some(ArpEntry {
                ip: f[0].to_string(),
                mac: (f[3] != "00:00:00:00:00:00").then(|| f[3].to_string()),
                interface: Some(f[5].to_string()),
                kind: Some(
                    match f[2] {
                        "0x2" => "complete",
                        "0x6" => "permanent",
                        "0x0" => "incomplete",
                        x => x,
                    }
                    .to_string(),
                ),
            })
        })
        .collect()
}

/// `/proc/net/route` (IPv4; addresses hexadecimal in machine order).
pub fn parse_proc_route(text: &str) -> Vec<Route> {
    let ip = |s: &str| {
        u32::from_str_radix(s, 16)
            .ok()
            .map(|w| Ipv4Addr::from(w.to_le_bytes()))
    };
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 8 {
                return None;
            }
            let dest = ip(f[1])?;
            let gw = ip(f[2])?;
            let mask = ip(f[7])?;
            Some(Route {
                destination: format!("{dest}/{}", u32::from(mask).count_ones()),
                gateway: (!gw.is_unspecified()).then(|| gw.to_string()),
                interface: Some(f[0].to_string()),
                metric: f[6].parse().ok(),
                flags: Some(f[3].to_string()),
            })
        })
        .collect()
}

/// `/proc/net/ipv6_route` (addresses as 32 hex characters in network order).
pub fn parse_proc_ipv6_route(text: &str) -> Vec<Route> {
    fn ip(s: &str) -> Option<Ipv6Addr> {
        let mut b = [0u8; 16];
        for (i, x) in b.iter_mut().enumerate() {
            *x = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Ipv6Addr::from(b))
    }
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 10 {
                return None;
            }
            let dest = ip(f[0])?;
            let plen = u8::from_str_radix(f[1], 16).ok()?;
            let gw = ip(f[4])?;
            Some(Route {
                destination: format!("{dest}/{plen}"),
                gateway: (!gw.is_unspecified()).then(|| gw.to_string()),
                interface: Some(f[9].to_string()),
                metric: u32::from_str_radix(f[5], 16).ok(),
                flags: Some(f[8].to_string()),
            })
        })
        .collect()
}

/// `utmp` (glibc, 384 bytes per entry, x86_64/aarch64): logged-in users
/// (`USER_PROCESS`).
pub fn parse_utmp(data: &[u8]) -> Vec<Session> {
    const SIZE: usize = 384;
    const USER_PROCESS: i16 = 7;
    let cstr = |b: &[u8]| {
        let end = b.iter().position(|x| *x == 0).unwrap_or(b.len());
        String::from_utf8_lossy(&b[..end]).into_owned()
    };
    data.as_chunks::<SIZE>()
        .0
        .iter()
        .filter_map(|r| {
            let ty = i16::from_le_bytes([r[0], r[1]]);
            if ty != USER_PROCESS {
                return None;
            }
            let pid = i32::from_le_bytes(r[4..8].try_into().ok()?);
            let line = cstr(&r[8..40]);
            let user = cstr(&r[44..76]);
            let host = cstr(&r[76..332]);
            let sec = i32::from_le_bytes(r[340..344].try_into().ok()?);
            let usec = i32::from_le_bytes(r[344..348].try_into().ok()?);
            Some(Session {
                user,
                line: (!line.is_empty()).then_some(line),
                host: (!host.is_empty()).then_some(host),
                login: (sec > 0).then(|| iso_ms(sec as i64 * 1000 + usec as i64 / 1000)),
                pid: u32::try_from(pid).ok(),
                ..Default::default()
            })
        })
        .collect()
}

// ------------------------------------------------------------------ Parsers: Windows

/// Output of Windows tools: UTF-8, otherwise OEM code page 850 (Western Europe).
pub fn decode_oem(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.to_string();
    }
    const CP850: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀Ó\u{DF}ÔÒõÕµþÞÚÛÙýÝ¯´\u{AD}±‗¾¶§÷¸°¨·¹³²■\u{A0}";
    let high: Vec<char> = CP850.chars().collect();
    b.iter()
        .map(|&x| {
            if x < 0x80 {
                x as char
            } else {
                high.get(x as usize - 0x80).copied().unwrap_or('\u{FFFD}')
            }
        })
        .collect()
}

/// A CSV line with `"…"` fields (`tasklist /fo csv`).
pub fn csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// `tasklist /v /fo csv`: (PID, name, session name, user). Columns by position, because the
/// headings are translated: image name, PID, session name, session#, memory, status,
/// user name, CPU time, window title.
pub fn parse_tasklist_csv(text: &str) -> Vec<(u32, String, String, String)> {
    text.lines()
        .map(csv_line)
        .filter_map(|f| {
            let pid = f.get(1)?.trim().parse().ok()?;
            Some((
                pid,
                f.first().cloned().unwrap_or_default(),
                f.get(2).cloned().unwrap_or_default(),
                f.get(6).cloned().unwrap_or_default(),
            ))
        })
        .collect()
}

fn json_str(v: &serde_json::Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(|x| x.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

fn json_u32(v: &serde_json::Value, k: &str) -> Option<u32> {
    v.get(k)
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
}

/// `ConvertTo-Json` returns an object (one element) or an array.
fn json_items(text: &str) -> io::Result<Vec<serde_json::Value>> {
    let t = text.trim().trim_start_matches('\u{FEFF}');
    if t.is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<serde_json::Value>(t).map_err(io::Error::other)? {
        serde_json::Value::Array(a) => Ok(a),
        v => Ok(vec![v]),
    }
}

/// Processes from `Get-CimInstance Win32_Process | Select … | ConvertTo-Json` (CreationDate already
/// as ISO text in UTC).
pub fn parse_cim_processes(text: &str) -> io::Result<Vec<Process>> {
    Ok(json_items(text)?
        .iter()
        .filter_map(|v| {
            Some(Process {
                pid: json_u32(v, "ProcessId")?,
                ppid: json_u32(v, "ParentProcessId"),
                name: json_str(v, "Name").unwrap_or_default(),
                exe: json_str(v, "ExecutablePath"),
                cmdline: json_str(v, "CommandLine"),
                start_time: json_str(v, "CreationDate"),
                ..Default::default()
            })
        })
        .collect())
}

/// Network adapters from `Win32_NetworkAdapterConfiguration | ConvertTo-Json`.
pub fn parse_cim_adapters(text: &str) -> io::Result<Vec<Interface>> {
    let list = |v: &serde_json::Value, k: &str| -> Vec<String> {
        match v.get(k) {
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            Some(serde_json::Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        }
    };
    Ok(json_items(text)?
        .iter()
        .map(|v| {
            let ips = list(v, "IPAddress");
            let masks = list(v, "IPSubnet");
            Interface {
                name: json_u32(v, "InterfaceIndex")
                    .map(|i| format!("#{i}"))
                    .unwrap_or_default(),
                description: json_str(v, "Description"),
                mac: json_str(v, "MACAddress"),
                up: Some(true),
                mtu: json_u32(v, "MTU"),
                addresses: ips
                    .iter()
                    .enumerate()
                    .map(|(i, a)| IfAddr {
                        address: a.clone(),
                        netmask: masks.get(i).cloned(),
                    })
                    .collect(),
                gateways: list(v, "DefaultIPGateway"),
                dns: list(v, "DNSServerSearchOrder"),
            }
        })
        .collect())
}

/// `netstat -ano`: `TCP  0.0.0.0:135  0.0.0.0:0  LISTENING  1234`, UDP without state.
pub fn parse_netstat_ano(text: &str) -> Vec<Connection> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let proto = f.first()?.to_ascii_lowercase();
            let (tcp, n) = match proto.as_str() {
                "tcp" => (true, 5),
                "udp" => (false, 4),
                _ => return None,
            };
            if f.len() < n {
                return None;
            }
            let v6 = f[1].starts_with('[');
            Some(Connection {
                proto: format!("{proto}{}", if v6 { "6" } else { "" }),
                local: f[1].to_string(),
                remote: Some(f[2].to_string()),
                state: tcp.then(|| f[3].to_string()),
                pid: f[n - 1].parse().ok(),
                ..Default::default()
            })
        })
        .collect()
}

/// `arp -a`: blocks per interface (`Interface: 192.168.1.5 --- 0xb`, translated), below them
/// `ip  mac  type`.
pub fn parse_arp_windows(text: &str) -> Vec<ArpEntry> {
    let mut iface: Option<String> = None;
    let mut out = Vec::new();
    for l in text.lines() {
        if l.contains(" --- ") {
            iface = l
                .split_once(':')
                .and_then(|(_, r)| r.split_whitespace().next())
                .map(str::to_string);
            continue;
        }
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 2
            && f[0].parse::<std::net::IpAddr>().is_ok()
            && f[1].len() == 17
            && f[1].chars().filter(|c| *c == '-').count() == 5
        {
            out.push(ArpEntry {
                ip: f[0].to_string(),
                mac: Some(f[1].replace('-', ":")),
                interface: iface.clone(),
                kind: f.get(2).map(|s| s.to_string()),
            });
        }
    }
    out
}

/// `route print`: IPv4 table (`destination  mask  gateway  interface  metric`).
pub fn parse_route_print(text: &str) -> Vec<Route> {
    text.lines()
        .filter_map(|l| {
            // The gateway may consist of several translated words ("Auf Verbindung" = on-link).
            let f: Vec<&str> = l.split_whitespace().collect();
            let n = f.len();
            if n < 5 {
                return None;
            }
            let dest: Ipv4Addr = f[0].parse().ok()?;
            let mask: Ipv4Addr = f[1].parse().ok()?;
            let iface: Ipv4Addr = f[n - 2].parse().ok()?;
            Some(Route {
                destination: format!("{dest}/{}", u32::from(mask).count_ones()),
                gateway: Some(f[2..n - 2].join(" ")),
                interface: Some(iface.to_string()),
                metric: Some(f[n - 1].parse().ok()?),
                flags: None,
            })
        })
        .collect()
}

/// `query user`: `>user  console  1  Active  none  14.11.2026 08:00` (heading translated;
/// session name missing for disconnected sessions).
pub fn parse_query_user(text: &str) -> Vec<Session> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let current = l.starts_with('>');
            let f: Vec<&str> = l.trim_start_matches('>').split_whitespace().collect();
            let user = f.first()?.to_string();
            let id_at = f
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, x)| x.chars().all(|c| c.is_ascii_digit()))
                .map(|(i, _)| i)?;
            let line = (id_at > 1).then(|| f[1..id_at].join(" "));
            Some(Session {
                user,
                line,
                id: Some(f[id_at].to_string()),
                state: f.get(id_at + 1).map(|s| s.to_string()),
                login: (f.len() > id_at + 3).then(|| f[id_at + 3..].join(" ")),
                current,
                ..Default::default()
            })
        })
        .collect()
}

// ------------------------------------------------------------------ Parsers: macOS

/// `ps -axww -o pid=,ppid=,user=,lstart=,comm=`: (pid, ppid, user, local start time
/// `(Y, M, D, h, m, s)`, program). `lstart` has five fields (`Sat Nov 14 10:00:00 2026`).
pub type PsRow = (
    u32,
    u32,
    String,
    Option<(i64, u32, u32, u32, u32, u32)>,
    String,
);

pub fn parse_ps(text: &str) -> Vec<PsRow> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 9 {
                return None;
            }
            let pid = f[0].parse().ok()?;
            let ppid = f[1].parse().ok()?;
            let start = parse_lstart(&f[3..8]);
            // Program name: rest of the line from the 9th field (may contain spaces).
            let comm = nth_field_rest(l, 8)?;
            Some((pid, ppid, f[2].to_string(), start, comm))
        })
        .collect()
}

/// `ps -axww -o pid=,args=`: pid → command line.
pub fn parse_ps_args(text: &str) -> BTreeMap<u32, String> {
    text.lines()
        .filter_map(|l| {
            let pid = l.split_whitespace().next()?.parse().ok()?;
            Some((pid, nth_field_rest(l, 1).unwrap_or_default()))
        })
        .collect()
}

/// Rest of the line from field `n` (0-based, whitespace-separated), unchanged.
fn nth_field_rest(l: &str, n: usize) -> Option<String> {
    let mut rest = l.trim_start();
    for _ in 0..n {
        let i = rest.find(char::is_whitespace)?;
        rest = rest[i..].trim_start();
    }
    (!rest.is_empty()).then(|| rest.trim_end().to_string())
}

fn month(s: &str) -> Option<u32> {
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    M.iter()
        .position(|m| m.eq_ignore_ascii_case(s))
        .map(|i| i as u32 + 1)
}

/// `Sat Nov 14 10:00:00 2026` (five fields) → (Y, M, D, h, m, s).
pub fn parse_lstart(f: &[&str]) -> Option<(i64, u32, u32, u32, u32, u32)> {
    let m = month(f.get(1)?)?;
    let d = f.get(2)?.parse().ok()?;
    let t: Vec<u32> = f
        .get(3)?
        .split(':')
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    let y = f.get(4)?.parse().ok()?;
    Some((y, m, d, *t.first()?, *t.get(1)?, *t.get(2)?))
}

/// `lsof -nP -i`: `COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME`; NAME e.g.
/// `10.0.0.2:52345->17.1.1.1:443 (ESTABLISHED)` or `*:22 (LISTEN)`.
pub fn parse_lsof(text: &str) -> Vec<Connection> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 9 {
                return None;
            }
            let ty = f[4];
            let node = f[7].to_ascii_lowercase();
            if node != "tcp" && node != "udp" {
                return None;
            }
            let name = f[8];
            let (local, remote) = match name.split_once("->") {
                Some((a, b)) => (a.to_string(), Some(b.to_string())),
                None => (name.to_string(), None),
            };
            let state = f
                .get(9)
                .map(|s| s.trim_matches(|c| c == '(' || c == ')').to_string());
            Some(Connection {
                proto: format!("{node}{}", if ty == "IPv6" { "6" } else { "" }),
                local,
                remote,
                state,
                pid: f[1].parse().ok(),
                process: Some(f[0].replace("\\x20", " ")),
                ..Default::default()
            })
        })
        .collect()
}

/// `netstat -an(v)` (BSD): `tcp4 0 0 127.0.0.1.631 *.* LISTEN`; port after the last dot.
pub fn parse_netstat_bsd(text: &str) -> Vec<Connection> {
    let conv = |s: &str| match s.rsplit_once('.') {
        Some((h, p)) => host_port(h, p),
        None => s.to_string(),
    };
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let p = f.first()?;
            if !(p.starts_with("tcp") || p.starts_with("udp")) || f.len() < 5 {
                return None;
            }
            let base = if p.starts_with("tcp") { "tcp" } else { "udp" };
            let proto = if p.ends_with('6') {
                format!("{base}6")
            } else {
                base.to_string()
            };
            let state = f
                .get(5)
                .filter(|s| s.chars().all(|c| c.is_ascii_alphabetic() || c == '_'))
                .map(|s| s.to_string());
            Some(Connection {
                proto,
                local: conv(f[3]),
                remote: Some(conv(f[4])),
                state,
                ..Default::default()
            })
        })
        .collect()
}

/// `arp -an` (BSD): `? (192.168.1.1) at aa:bb:cc:dd:ee:ff on en0 ifscope [ethernet]`.
pub fn parse_arp_bsd(text: &str) -> Vec<ArpEntry> {
    text.lines()
        .filter_map(|l| {
            let ip = l.split_once('(')?.1.split_once(')')?.0.to_string();
            let f: Vec<&str> = l.split_whitespace().collect();
            let at = f.iter().position(|x| *x == "at")?;
            let mac = f
                .get(at + 1)
                .filter(|m| m.contains(':'))
                .map(|m| m.to_string());
            let iface = f
                .iter()
                .position(|x| *x == "on")
                .and_then(|i| f.get(i + 1))
                .map(|s| s.to_string());
            Some(ArpEntry {
                ip,
                mac,
                interface: iface,
                kind: l.contains("permanent").then(|| "permanent".to_string()),
            })
        })
        .collect()
}

/// `netstat -rn` (BSD): `Destination Gateway Flags Netif Expire`.
pub fn parse_netstat_rn(text: &str) -> Vec<Route> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 4 || f[0] == "Destination" || f[0].ends_with(':') || f[0] == "Routing" {
                return None;
            }
            Some(Route {
                destination: f[0].to_string(),
                gateway: Some(f[1].to_string()),
                interface: Some(f[3].to_string()),
                metric: None,
                flags: Some(f[2].to_string()),
            })
        })
        .collect()
}

/// `who`: `user  ttys000  Nov 14 09:05  (192.168.1.3)`.
pub fn parse_who(text: &str) -> Vec<Session> {
    text.lines()
        .filter_map(|l| {
            let (main, host) = match l.split_once('(') {
                Some((a, b)) => (a, Some(b.trim_end().trim_end_matches(')').to_string())),
                None => (l, None),
            };
            let f: Vec<&str> = main.split_whitespace().collect();
            if f.len() < 2 {
                return None;
            }
            Some(Session {
                user: f[0].to_string(),
                line: Some(f[1].to_string()),
                host,
                login: (f.len() > 2).then(|| f[2..].join(" ")),
                ..Default::default()
            })
        })
        .collect()
}

/// `sysctl -n kern.boottime`: `{ sec = 1731571200, usec = 123 } Sat Nov 14 …` → Unix seconds.
pub fn parse_kern_boottime(text: &str) -> Option<i64> {
    text.split_once("sec =")?
        .1
        .split([',', '}'])
        .next()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_net_addresses() {
        assert_eq!(
            proc_net_addr("0100007F:0277").as_deref(),
            Some("127.0.0.1:631")
        );
        assert_eq!(
            proc_net_addr("00000000:0016").as_deref(),
            Some("0.0.0.0:22")
        );
        assert_eq!(
            proc_net_addr("00000000000000000000000001000000:0277").as_deref(),
            Some("[::1]:631")
        );
        assert_eq!(
            proc_net_addr("0000000000000000FFFF00000100007F:0050").as_deref(),
            Some("[::ffff:127.0.0.1]:80")
        );
        assert!(proc_net_addr("XYZ:1").is_none());
    }

    #[test]
    fn proc_net_table() {
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:0277 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 23456 1 0000000000000000 100 0 0 10 0\n   1: 0F02000A:C350 2201A8C0:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 34567 1\n";
        let c = parse_proc_net(t, "tcp");
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].state.as_deref(), Some("LISTEN"));
        assert_eq!(c[0].inode, Some(23456));
        assert_eq!(c[1].local, "10.0.2.15:50000");
        assert_eq!(c[1].remote.as_deref(), Some("192.168.1.34:443"));
        assert_eq!(c[1].uid, Some(1000));
        let u = parse_proc_net(
            "h\n 0: 00000000:0044 00000000:0000 07 00000000:00000000 00:00000000 00000000 0 0 999 2\n",
            "udp",
        );
        assert_eq!(u[0].state.as_deref(), Some("UNCONN"));
        let l = listening(&[c, u].concat(), &[]);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].port, l[0].proto.as_str()), (68, "udp"));
        assert_eq!(l[1].port, 631);
    }

    #[test]
    fn proc_stat_with_parentheses() {
        let s = "1234 (my (odd) prog) S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10";
        let (pid, comm, st, ppid, start) = parse_proc_stat(s).expect("stat");
        assert_eq!(
            (pid, comm.as_str(), st.as_str(), ppid, start),
            (1234, "my (odd) prog", "S", 1, 98765)
        );
        assert_eq!(
            parse_status_uid("Name:\tx\nUid:\t1000\t1000\t1000\t1000\n"),
            Some(1000)
        );
        let pw = parse_passwd(
            "root:x:0:0:root:/root:/bin/bash\n# x\nalice:x:1000:1000::/home/alice:/bin/sh\n",
        );
        assert_eq!(pw.get(&1000).map(String::as_str), Some("alice"));
        assert_eq!(
            join_cmdline(b"/bin/sh\0-c\0echo a b\0"),
            "/bin/sh -c \"echo a b\""
        );
        assert_eq!(
            parse_btime("cpu 1 2\nbtime 1731571200\n"),
            Some(1_731_571_200)
        );
        assert_eq!(
            parse_os_release("NAME=x\nPRETTY_NAME=\"Debian GNU/Linux 13\"\n").as_deref(),
            Some("Debian GNU/Linux 13")
        );
    }

    #[test]
    fn proc_arp_and_routes() {
        let arp = "IP address       HW type     Flags       HW address            Mask     Device\n192.168.1.1      0x1         0x2         aa:bb:cc:dd:ee:ff     *        eth0\n";
        let a = parse_proc_arp(arp);
        assert_eq!(a[0].mac.as_deref(), Some("aa:bb:cc:dd:ee:ff"));
        assert_eq!(a[0].kind.as_deref(), Some("complete"));
        let r = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\neth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\neth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        let r = parse_proc_route(r);
        assert_eq!(r[0].destination, "0.0.0.0/0");
        assert_eq!(r[0].gateway.as_deref(), Some("192.168.1.1"));
        assert_eq!(r[1].destination, "192.168.1.0/24");
        assert_eq!(r[1].gateway, None);
        let r6 = parse_proc_ipv6_route(
            "fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001     eth0\n",
        );
        assert_eq!(r6[0].destination, "fe80::/64");
        assert_eq!(r6[0].metric, Some(256));
    }

    #[test]
    fn utmp_records() {
        let mut rec = vec![0u8; 384];
        rec[0] = 7;
        rec[4..8].copy_from_slice(&4321i32.to_le_bytes());
        rec[8..12].copy_from_slice(b"pts0");
        rec[44..51].copy_from_slice(b"quorvin");
        rec[76..85].copy_from_slice(b"10.0.0.99");
        rec[340..344].copy_from_slice(&1_731_571_200i32.to_le_bytes());
        let mut boot = vec![0u8; 384];
        boot[0] = 2;
        let s = parse_utmp(&[boot, rec].concat());
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].user, "quorvin");
        assert_eq!(s[0].line.as_deref(), Some("pts0"));
        assert_eq!(s[0].host.as_deref(), Some("10.0.0.99"));
        assert_eq!(s[0].pid, Some(4321));
        assert_eq!(s[0].login.as_deref(), Some("2024-11-14T08:00:00.000Z"));
    }

    #[test]
    fn times() {
        assert_eq!(iso_ms(1_731_571_200_250), "2024-11-14T08:00:00.250Z");
        assert_eq!(
            iso_local(1_731_571_200_250, 3600),
            "2024-11-14T09:00:00.250+01:00"
        );
        assert_eq!(
            iso_local(0, -5 * 3600 - 1800),
            "1969-12-31T18:30:00.000-05:30"
        );
        assert_eq!(days_from_civil(2024, 11, 14) * 86_400, 1_731_542_400);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn windows_tools() {
        assert_eq!(decode_oem(&[0x4d, 0x81, 0x6c]), "Mül");
        assert_eq!(decode_oem("schon UTF-8 ü".as_bytes()), "schon UTF-8 ü");
        assert_eq!(decode_oem(&[0xe1]), "\u{DF}");
        assert_eq!(decode_oem(&[0xff, 0x9c]), "\u{A0}£");
        let ns = "\r\nAktive Verbindungen\r\n\r\n  Proto  Lokale Adresse         Remoteadresse          Status           PID\r\n  TCP    0.0.0.0:135            0.0.0.0:0              ABHÖREN          1012\r\n  TCP    10.0.0.5:50123         140.82.112.4:443       HERGESTELLT      8124\r\n  TCP    [::]:445               [::]:0                 ABHÖREN          4\r\n  UDP    0.0.0.0:5353           *:*                                     2200\r\n";
        let c = parse_netstat_ano(ns);
        assert_eq!(c.len(), 4);
        assert_eq!(c[1].pid, Some(8124));
        assert_eq!(c[2].proto, "tcp6");
        assert_eq!(c[3].state, None);
        assert_eq!(c[3].pid, Some(2200));
        let procs = vec![Process {
            pid: 1012,
            name: "svchost.exe".into(),
            ..Default::default()
        }];
        let l = listening(&c, &procs);
        assert_eq!(l.len(), 3);
        assert!(
            l.iter()
                .any(|x| x.port == 135 && x.process.as_deref() == Some("svchost.exe"))
        );
        assert!(l.iter().any(|x| x.port == 445 && x.address == "::"));

        let tl = "\"Abbildname\",\"PID\",\"Sitzungsname\",\"Sitz.-Nr.\",\"Speichernutzung\",\"Status\",\"Benutzername\",\"CPU-Zeit\",\"Fenstertitel\"\r\n\"explorer.exe\",\"4242\",\"Console\",\"1\",\"120.000 K\",\"Wird ausgeführt\",\"PC\\anna\",\"0:01:02\",\"Start\"\r\n";
        let t = parse_tasklist_csv(tl);
        assert_eq!(
            t,
            vec![(
                4242,
                "explorer.exe".into(),
                "Console".into(),
                "PC\\anna".into()
            )]
        );
        assert_eq!(csv_line(r#""a ""b""",c"#), vec!["a \"b\"", "c"]);

        let cim = r#"[{"ProcessId":4,"ParentProcessId":0,"Name":"System","ExecutablePath":null,"CommandLine":null,"CreationDate":"2026-11-14T07:00:00.0000000Z"},{"ProcessId":4242,"ParentProcessId":4000,"Name":"explorer.exe","ExecutablePath":"C:\\Windows\\explorer.exe","CommandLine":"C:\\Windows\\Explorer.EXE","CreationDate":null}]"#;
        let p = parse_cim_processes(cim).expect("cim");
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].exe, None);
        assert_eq!(p[1].exe.as_deref(), Some("C:\\Windows\\explorer.exe"));
        assert_eq!(p[1].ppid, Some(4000));
        let one = parse_cim_processes(r#"{"ProcessId":1,"Name":"x"}"#).expect("cim");
        assert_eq!(one.len(), 1);

        let ad = r#"{"Description":"Intel(R) Ethernet","MACAddress":"AA:BB:CC:DD:EE:FF","IPAddress":["10.0.0.5","fe80::1"],"IPSubnet":["255.255.255.0","64"],"DefaultIPGateway":["10.0.0.1"],"DNSServerSearchOrder":null,"InterfaceIndex":12}"#;
        let a = parse_cim_adapters(ad).expect("adapter");
        assert_eq!(a[0].name, "#12");
        assert_eq!(a[0].addresses[1].netmask.as_deref(), Some("64"));
        assert_eq!(a[0].gateways, vec!["10.0.0.1"]);

        let arp = "\r\nSchnittstelle: 10.0.0.5 --- 0xc\r\n  Internetadresse       Physische Adresse     Typ\r\n  10.0.0.1              aa-bb-cc-dd-ee-ff     dynamisch\r\n  224.0.0.22            01-00-5e-00-00-16     statisch\r\n";
        let a = parse_arp_windows(arp);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].interface.as_deref(), Some("10.0.0.5"));
        assert_eq!(a[0].mac.as_deref(), Some("aa:bb:cc:dd:ee:ff"));

        let rp = "IPv4-Routentabelle\r\n===\r\nAktive Routen:\r\n     Netzwerkziel    Netzwerkmaske          Gateway    Schnittstelle Metrik\r\n          0.0.0.0          0.0.0.0         10.0.0.1         10.0.0.5     25\r\n        127.0.0.0        255.0.0.0   Auf Verbindung         127.0.0.1    331\r\n";
        let r = parse_route_print(rp);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].destination, "0.0.0.0/0");
        assert_eq!(r[0].metric, Some(25));
        assert_eq!(r[1].gateway.as_deref(), Some("Auf Verbindung"));
        assert_eq!(r[1].destination, "127.0.0.0/8");

        let qu = " BENUTZERNAME          SITZUNGSNAME       ID  STATUS  LEERLAUF   ANMELDEZEIT\r\n>anna                  console             1  Aktiv      Kein   14.11.2026 08:00\r\n bob                                       2  Getr.         5   14.11.2026 07:10\r\n";
        let s = parse_query_user(qu);
        assert_eq!(s.len(), 2);
        assert!(s[0].current);
        assert_eq!(s[0].line.as_deref(), Some("console"));
        assert_eq!(s[0].login.as_deref(), Some("14.11.2026 08:00"));
        assert_eq!(s[1].line, None);
        assert_eq!(s[1].id.as_deref(), Some("2"));
    }

    #[test]
    fn macos_tools() {
        let ps = "    1     0 root     Sat Nov 14 08:00:00 2026     /sbin/launchd\n  501     1 quorvin      Sat Nov 14 09:12:03 2026     /Applications/My App.app/Contents/MacOS/My App\n";
        let p = parse_ps(ps);
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].0, 501);
        assert_eq!(p[1].3, Some((2026, 11, 14, 9, 12, 3)));
        assert_eq!(p[1].4, "/Applications/My App.app/Contents/MacOS/My App");
        let a = parse_ps_args("  501 /Applications/My App.app/Contents/MacOS/My App -psn_0\n");
        assert_eq!(
            a.get(&501).map(String::as_str),
            Some("/Applications/My App.app/Contents/MacOS/My App -psn_0")
        );

        let lsof = "COMMAND     PID USER   FD   TYPE             DEVICE SIZE/OFF NODE NAME\nrapportd    412  quorvin    4u  IPv4 0x1234567890abcdef      0t0  TCP *:49152 (LISTEN)\nSafari     900  quorvin   20u  IPv6 0xabcdef      0t0  TCP [fe80::1]:50000->[2a00::1]:443 (ESTABLISHED)\nmDNSRespo  200  quorvin   10u  IPv4 0x1      0t0  UDP *:5353\n";
        let c = parse_lsof(lsof);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].state.as_deref(), Some("LISTEN"));
        assert_eq!(c[1].proto, "tcp6");
        assert_eq!(c[1].remote.as_deref(), Some("[2a00::1]:443"));
        let l = listening(&c, &[]);
        assert_eq!(l.len(), 2);

        let ns = "Active Internet connections (including servers)\nProto Recv-Q Send-Q  Local Address          Foreign Address        (state)\ntcp4       0      0  127.0.0.1.631          *.*                    LISTEN      131072 131072   412      0\nudp4       0      0  *.5353                 *.*                                786896   9216    200      0\n";
        let n = parse_netstat_bsd(ns);
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].local, "127.0.0.1:631");
        assert_eq!(n[0].state.as_deref(), Some("LISTEN"));
        assert_eq!(n[1].local, "*:5353");
        assert_eq!(n[1].state, None);

        let arp = "? (192.168.1.1) at aa:bb:cc:dd:ee:ff on en0 ifscope [ethernet]\n? (192.168.1.9) at (incomplete) on en0 ifscope [ethernet]\n";
        let a = parse_arp_bsd(arp);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].interface.as_deref(), Some("en0"));
        assert_eq!(a[1].mac, None);

        let rn = "Routing tables\n\nInternet:\nDestination        Gateway            Flags               Netif Expire\ndefault            192.168.1.1        UGScg                 en0       \n127                127.0.0.1          UCS                   lo0       \n";
        let r = parse_netstat_rn(rn);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].destination, "default");
        assert_eq!(r[0].interface.as_deref(), Some("en0"));

        let w = parse_who(
            "quorvin      console  Nov 14 09:00 \nquorvin      ttys000  Nov 14 09:05 (192.168.1.3)\n",
        );
        assert_eq!(w.len(), 2);
        assert_eq!(w[1].host.as_deref(), Some("192.168.1.3"));
        assert_eq!(w[0].login.as_deref(), Some("Nov 14 09:00"));
        assert_eq!(
            parse_kern_boottime("{ sec = 1731571200, usec = 5 } Thu Nov 14 08:00:00 2024"),
            Some(1_731_571_200)
        );
    }

    #[test]
    fn host_ports() {
        assert_eq!(split_host_port("[::1]:80"), Some(("::1".into(), 80)));
        assert_eq!(split_host_port("*:22"), Some(("*".into(), 22)));
        assert_eq!(
            split_host_port("0.0.0.0:135"),
            Some(("0.0.0.0".into(), 135))
        );
    }
}
