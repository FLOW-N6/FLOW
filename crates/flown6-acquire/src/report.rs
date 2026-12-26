//! Acquisition report: `<image>.acquire.json` (machine-readable) and `<image>.acquire.txt` (for
//! printing, like the logs of ewfacquire), next to the image.

use crate::hash::Digests;
use crate::rescue::Stats;
use crate::source::SourceInfo;
use crate::util::{BadRange, iso};
use crate::{Metadata, TOOL};
use flown6_image::crypt::kind_label;
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// At most this many unreadable ranges appear in the report (all are in the map or the image).
const MAX_RANGES: usize = 10_000;
/// At most this many ranges damaged in the source appear in the report (all are in the map).
const MAX_DAMAGED: usize = 1000;

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub format: String,
    pub files: Vec<String>,
    pub compression: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_size: Option<u64>,
    /// Space used by all files.
    pub stored_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    /// `null`: not verified.
    pub ok: Option<bool>,
    /// The verification was cancelled by the user (Ctrl+C, cancel button): the image is
    /// complete, but not verified. The report state stays `done`; the CLI ends with exit 5, the
    /// FLOW Acquire view shows "verification cancelled" instead of success.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<Digests>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Digests>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The image was read past the operating system's file cache (`true`), i.e. from the target
    /// disk; `false`: uncached reading was not possible and the cache may have served it (a note
    /// says why). `null`: not verified or not applicable (logical acquisition).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncached: Option<bool>,
    /// The source is an image (conversion) with hashes stored in it (E01/AFF4): `true` if the
    /// data read matches them, `false` if not (source image damaged or altered; the
    /// verification then fails). `null`: no stored hashes to compare.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_stored: Option<bool>,
}

/// An earlier run of the same acquisition (interrupted, then continued with `--resume`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PreviousRun {
    pub started: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub finished: String,
    /// State the earlier run's report had (`failed`, `cancelled`, or `running`/`verifying`
    /// if the process ended without finishing it).
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostInfo>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub examiner: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepairInfo {
    pub mode: String,
    /// Highest level reached (0 normal, 1 sector by sector, 2 rescue, 3 intensive).
    pub level: u8,
    #[serde(flatten)]
    pub stats: Stats,
    pub bad_sectors: u64,
    pub bad_bytes: u64,
    pub bad_ranges: Vec<BadRange>,
    #[serde(default)]
    pub bad_ranges_truncated: bool,
    /// Number of all unreadable ranges (`badRanges` lists at most 10 000).
    #[serde(default)]
    pub bad_range_count: u64,
    /// Ranges the source itself could only deliver as zeros (damaged or
    /// incomplete image as source): at most 1000, plus total count and bytes (ADR 0065).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damaged_ranges: Vec<BadRange>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub damaged_range_count: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub damaged_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_file: Option<String>,
    /// Resume state of an interrupted E01/AFF4 (`<name>.resume.json`, ADR 0065).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rescue_image: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub version: u32,
    pub tool: String,
    /// Build of the tool: git commit (`+dirty` for a modified tree) or `unknown`
    /// ([`crate::BUILD`]). Absent in reports written before 2026-11-27.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_build: Option<String>,
    /// `done`, `failed`, `cancelled`; while the acquisition runs `running`, then `verifying`
    /// (the report is written at the start and before the verification, so that a process that
    /// ends unexpectedly still leaves the metadata and the acquisition hashes behind).
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started: String,
    pub finished: String,
    pub duration_secs: f64,
    pub source: SourceInfo,
    pub target: Target,
    /// Size of the source in bytes.
    pub source_size: u64,
    /// Size of the image (E01: padded to whole sectors).
    pub media_size: u64,
    pub hashes: Option<Digests>,
    /// E01 padded to whole sectors: hashes over exactly the source bytes (without the zero
    /// padding), to compare with a hash of the source file computed elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hashes: Option<Digests>,
    pub verification: Verification,
    pub repair: RepairInfo,
    pub metadata: Metadata,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Pipeline steps (Processing, FLOW Identify), added by the calling layer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipeline: Vec<String>,
    /// Path of this report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_file: Option<String>,
    /// Compact error log (`<image>.errors.jsonl`): unreadable ranges, abort reason,
    /// damage of the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors_file: Option<String>,
    /// Encrypted volumes of the source (ADR 0023); never the key itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub encryption: Vec<flown6_image::crypt::EncryptedVolume>,
    /// This image is the decrypted view of the source.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decrypted: bool,
    /// Associated images of the same acquisition (encrypted ↔ decrypted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
    /// Software write block during the acquisition (ADR 0035); absent if not selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_block: Option<crate::writeblock::WriteBlockInfo>,
    /// Logical acquisition of selected files (ADR 0061); absent for disk images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical: Option<LogicalInfo>,
    /// Acquired from the running system (ADR 0061).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<crate::live::LiveInfo>,
    /// The computer that made the acquisition (host name, operating system and version, tool
    /// version) – for every source, also files and images. Absent only in reports written before
    /// 2026-11-26.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostInfo>,
    /// Earlier runs of this acquisition that `--resume` continued (oldest first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous_runs: Vec<PreviousRun>,
    /// Seal of this report (ADR 0091 phase 7): set by [`Report::save`], checked by
    /// [`check_seal`] (`flowN6 audit acquisition`). Absent in reports written before 2026-11-29.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<Seal>,
}

/// Seal of an acquisition report: SHA-256 over the report itself and over its error log, chained
/// over the saves of one acquisition (`running` → `verifying` → `done`). A later change of the
/// report, of the error log or of an earlier state no longer matches.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Seal {
    /// `sha256`.
    pub algorithm: String,
    /// `report` of the previous save of this report; empty for the first.
    pub previous: String,
    /// SHA-256 of the error log (`errors_file`) at the time of this save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors_file: Option<String>,
    /// Other files of the acquisition (hash lists of logical and live acquisitions).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SealedFile>,
    /// SHA-256 of this report as JSON without this field (compact, keys in written order).
    pub report: String,
}

/// A file next to the report covered by its seal.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SealedFile {
    /// File name (looked up next to the report).
    pub name: String,
    pub sha256: String,
}

/// Reports that carry a [`Seal`].
pub trait Sealable: Serialize {
    fn seal_slot(&mut self) -> &mut Option<Seal>;
}

/// Seals `report` (see [`Seal`]): chains to its previous seal, hashes the error log and the
/// companion files, then the report itself. On error the previous seal stays.
pub fn apply_seal<T: Sealable>(
    report: &mut T,
    errors_file: Option<&Path>,
    files: &[&Path],
) -> std::io::Result<()> {
    let previous = report
        .seal_slot()
        .as_ref()
        .map(|s| s.report.clone())
        .unwrap_or_default();
    let errors_file = errors_file
        .and_then(|p| std::fs::read(p).ok())
        .map(|b| sha256_hex(&b));
    let files = files
        .iter()
        .filter_map(|p| {
            Some(SealedFile {
                name: p.file_name()?.to_string_lossy().into_owned(),
                sha256: sha256_hex(&std::fs::read(p).ok()?),
            })
        })
        .collect();
    let old = report.seal_slot().replace(Seal {
        algorithm: "sha256".into(),
        previous,
        errors_file,
        files,
        report: String::new(),
    });
    match serde_json::to_value(&*report).map(|v| report_hash(&v)) {
        Ok(h) => {
            if let Some(s) = report.seal_slot().as_mut() {
                s.report = h;
            }
            Ok(())
        }
        Err(e) => {
            *report.seal_slot() = old;
            Err(std::io::Error::other(e))
        }
    }
}

impl Sealable for Report {
    fn seal_slot(&mut self) -> &mut Option<Seal> {
        &mut self.seal
    }
}

/// Result of [`check_seal`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct SealCheck {
    /// The report has a seal at all (reports before 2026-11-29 have none).
    pub sealed: bool,
    /// The report matches its seal.
    pub report_ok: bool,
    /// The error log matches the seal; `None` if the report names none or it is not found.
    pub errors_ok: Option<bool>,
    /// The sealed hash (the value to note down).
    pub seal: Option<String>,
    /// State of the report (`done`, `failed`, …).
    pub state: Option<String>,
    /// Sealed companion files (hash lists) that are missing or changed.
    pub files_changed: Vec<String>,
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Hash of a report as JSON value without `seal.report`.
fn report_hash(v: &serde_json::Value) -> String {
    let mut v = v.clone();
    if let Some(seal) = v.get_mut("seal").and_then(|s| s.as_object_mut()) {
        seal.remove("report");
    }
    sha256_hex(v.to_string().as_bytes())
}

/// Checks the seal of `<base>.acquire.json`: the report against `seal.report`, the error log
/// against `seal.errorsFile` (looked up where the report names it, else next to the report).
pub fn check_seal(report: &Path) -> std::io::Result<SealCheck> {
    let bytes = std::fs::read(report)?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
    let mut c = SealCheck {
        state: v["state"].as_str().map(str::to_string),
        ..SealCheck::default()
    };
    let Some(seal) = v.get("seal").filter(|s| s.is_object()) else {
        return Ok(c);
    };
    c.sealed = true;
    let stored = seal["report"].as_str().unwrap_or_default().to_string();
    c.report_ok = !stored.is_empty() && report_hash(&v) == stored;
    c.seal = Some(stored);
    if let Some(want) = seal["errorsFile"].as_str()
        && let Some(named) = v["errorsFile"].as_str()
    {
        let named = PathBuf::from(named);
        let beside = report
            .parent()
            .zip(named.file_name())
            .map(|(d, n)| d.join(n));
        let found = [Some(named), beside]
            .into_iter()
            .flatten()
            .find(|p| p.is_file());
        c.errors_ok = match found {
            Some(p) => Some(sha256_hex(&std::fs::read(p)?) == want),
            None => None,
        };
    }
    if let Some(files) = seal["files"].as_array() {
        for f in files {
            let (Some(name), Some(want)) = (f["name"].as_str(), f["sha256"].as_str()) else {
                continue;
            };
            let p = report.parent().map(|d| d.join(name));
            let ok = match p.filter(|p| p.is_file()) {
                Some(p) => sha256_hex(&std::fs::read(p)?) == want,
                None => false,
            };
            if !ok {
                c.files_changed.push(name.to_string());
            }
        }
    }
    Ok(c)
}

/// A report value as one printable line: control characters (a newline in a file name) are
/// shown escaped (`\n`, `\t`, `\u{1b}`) instead of breaking the layout of the text report.
pub fn printable(v: &str) -> std::borrow::Cow<'_, str> {
    if !v.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(v);
    }
    let mut out = String::with_capacity(v.len() + 8);
    for c in v.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// The computer that made the acquisition (see [`HostInfo::collect`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    /// Host name.
    pub name: String,
    /// `linux`, `windows`, `macos`.
    pub os: String,
    /// Operating system with version, e.g. `Debian GNU/Linux 13 (trixie), kernel 6.12.0`,
    /// `Windows 10 Pro 22H2 (Build 19045.5131)`, `macOS 15.1 (Build 24B83)`.
    pub os_version: String,
    /// `x86_64`, `aarch64`.
    pub arch: String,
    /// Tool and version (as `tool` of the report).
    pub tool: String,
}

/// Information about a logical acquisition (ADR 0061).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LogicalInfo {
    /// `raw` (file system read directly), `host` (via the operating system) or `mixed`.
    pub mode: String,
    /// Per source: path, read mode, file system.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// File system(s) of the source, e.g. `ntfs`.
    pub filesystem: String,
    /// Selected paths per source (`<source>: <path>`).
    pub selection: Vec<String>,
    pub files: u64,
    pub bytes: u64,
    /// Of the files: alternate data streams (NTFS), stored as `path:stream`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub streams: u64,
    /// Empty folders in the container (not counted in `files`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub empty_folders: u64,
    /// Files or folders not acquired, with reason (at most 10 000).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    #[serde(default)]
    pub skipped_total: u64,
    /// Files stored under an escaped name (backslash or invalid UTF-8 in the name), each with
    /// its original name marked (at most 10 000).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escaped: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub escaped_total: u64,
    /// Files whose content was read from damaged parts of the source image (zeros or data with
    /// a wrong checksum), with the ranges (at most 10 000).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damaged: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub damaged_total: u64,
    /// Hash list of all files (`<target>.files.csv`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_list: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Related {
    /// `encrypted` or `decrypted`.
    pub role: String,
    pub files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hashes: Option<Digests>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_file: Option<String>,
    pub state: String,
}

impl Related {
    pub fn of(role: &str, r: &Report) -> Related {
        Related {
            role: role.into(),
            files: r.target.files.clone(),
            hashes: r.hashes.clone(),
            report_file: r.report_file.clone(),
            state: r.state.clone(),
        }
    }
}

impl Report {
    pub fn set_bad(&mut self, bad: &[BadRange], sector: u32) {
        let ss = u64::from(sector.max(1));
        self.repair.bad_bytes = bad.iter().map(|r| r.1).sum();
        self.repair.bad_sectors = bad.iter().map(|r| r.1.div_ceil(ss)).sum();
        self.repair.bad_ranges_truncated = bad.len() > MAX_RANGES;
        self.repair.bad_ranges = bad.iter().take(MAX_RANGES).copied().collect();
        self.repair.bad_range_count = bad.len() as u64;
    }

    /// Ranges damaged in the source (ascending, merged).
    pub fn set_damaged(&mut self, damaged: &[BadRange]) {
        self.repair.damaged_bytes = damaged.iter().map(|r| r.1).sum();
        self.repair.damaged_range_count = damaged.len() as u64;
        self.repair.damaged_ranges = damaged.iter().take(MAX_DAMAGED).copied().collect();
    }

    /// First image (for further processing in Processing or FLOW Identify).
    pub fn image(&self) -> Option<PathBuf> {
        self.target.files.first().map(PathBuf::from)
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        let line = |s: &mut String, k: &str, v: &str| {
            let _ = writeln!(s, "{k:<28}{}", printable(v));
        };
        let _ = writeln!(s, "Acquisition log – {TOOL}");
        let _ = writeln!(s, "{}", "=".repeat(60));
        line(
            &mut s,
            "State:",
            match self.state.as_str() {
                "done" => "completed",
                "cancelled" => "cancelled",
                "running" => "running (if it stays so, the acquisition ended unexpectedly)",
                "verifying" => {
                    "acquired, verifying (if it stays so, the verification did not finish)"
                }
                _ => "failed",
            },
        );
        if let Some(e) = &self.error {
            line(&mut s, "Error:", e);
        }
        if let Some(h) = &self.host {
            line(&mut s, "Acquired on host:", &h.name);
            line(
                &mut s,
                "Operating system:",
                &format!("{} ({})", h.os_version, h.arch),
            );
            line(&mut s, "Tool:", &h.tool);
        }
        if let Some(b) = &self.engine_build {
            line(&mut s, "Build:", b);
        }
        line(&mut s, "Start (UTC):", &self.started);
        line(&mut s, "End (UTC):", &self.finished);
        line(&mut s, "Duration:", &format!("{:.0} s", self.duration_secs));
        let _ = writeln!(s, "\nCase data");
        line(&mut s, "  Case number:", &self.metadata.case_number);
        line(&mut s, "  Exhibit number:", &self.metadata.evidence_number);
        line(&mut s, "  Examiner:", &self.metadata.examiner);
        line(&mut s, "  Description:", &self.metadata.description);
        line(&mut s, "  Notes:", &self.metadata.notes);
        let src = &self.source;
        let _ = writeln!(s, "\nSource");
        line(&mut s, "  Path:", &src.path);
        line(&mut s, "  Kind:", &src.kind);
        if let Some(c) = &src.container {
            line(&mut s, "  Format:", c);
        }
        for (k, v) in [
            ("  Vendor:", &src.vendor),
            ("  Model:", &src.model),
            ("  Serial number:", &src.serial),
            ("  Bus:", &src.bus),
        ] {
            if let Some(v) = v {
                line(&mut s, k, v);
            }
        }
        line(&mut s, "  Size:", &format!("{} bytes", self.source_size));
        line(
            &mut s,
            "  Sector size:",
            &format!("{} bytes", src.sector_size),
        );
        if let Some(ro) = src.read_only {
            line(
                &mut s,
                "  Write protection (OS):",
                if ro { "yes" } else { "no" },
            );
        }
        match &self.write_block {
            Some(w) => line(&mut s, "  Software write block:", &w.summary()),
            None => line(&mut s, "  Software write block:", "not selected"),
        }
        let _ = writeln!(s, "\nTarget");
        line(&mut s, "  Format:", &self.target.format.to_uppercase());
        line(&mut s, "  Compression:", &self.target.compression);
        if let Some(seg) = self.target.segment_size {
            line(&mut s, "  Segment size:", &format!("{seg} bytes"));
        }
        for f in &self.target.files {
            line(&mut s, "  File:", f);
        }
        line(
            &mut s,
            "  Stored:",
            &format!("{} bytes", self.target.stored_bytes),
        );
        if self.media_size != self.source_size {
            line(
                &mut s,
                "  Padded:",
                &format!(
                    "{} bytes (to whole sectors)",
                    self.media_size - self.source_size
                ),
            );
        }
        let _ = writeln!(s, "\nHashes (acquisition)");
        if let Some(h) = &self.hashes {
            if let Some(m) = &h.md5 {
                line(&mut s, "  MD5:", m);
            }
            if let Some(m) = &h.sha1 {
                line(&mut s, "  SHA-1:", m);
            }
            line(&mut s, "  SHA-256:", &h.sha256);
        }
        if let Some(h) = &self.source_hashes {
            let _ = writeln!(s, "\nHashes of the source without padding");
            if let Some(m) = &h.md5 {
                line(&mut s, "  MD5:", m);
            }
            if let Some(m) = &h.sha1 {
                line(&mut s, "  SHA-1:", m);
            }
            line(&mut s, "  SHA-256:", &h.sha256);
        }
        let _ = writeln!(s, "\nVerification");
        line(
            &mut s,
            "  Result:",
            match self.verification.ok {
                Some(true) => "Hashes match",
                Some(false) => "MISMATCH",
                None if self.verification.cancelled => "cancelled (image not verified)",
                None => "not performed",
            },
        );
        if let Some(h) = &self.verification.image {
            line(&mut s, "  Image SHA-256:", &h.sha256);
        }
        if let Some(u) = self.verification.uncached {
            line(
                &mut s,
                "  Read:",
                if u {
                    "from the target, past the operating system's file cache"
                } else {
                    "with normal reads (file cache possible)"
                },
            );
        }
        if let Some(h) = &self.verification.source {
            line(&mut s, "  Source SHA-256:", &h.sha256);
        }
        match self.verification.source_stored {
            Some(true) => line(&mut s, "  Source image:", "matches the hashes stored in it"),
            Some(false) => line(
                &mut s,
                "  Source image:",
                "DOES NOT match the hashes stored in it (damaged or altered)",
            ),
            None => {}
        }
        for n in &self.verification.notes {
            line(&mut s, "  Note:", n);
        }
        let r = &self.repair;
        let _ = writeln!(s, "\nRead errors and repair");
        line(&mut s, "  Mode:", &r.mode);
        line(
            &mut s,
            "  Highest level:",
            &format!("{} ({})", r.level, crate::rescue::level_name(r.level)),
        );
        line(&mut s, "  Read errors:", &r.stats.read_errors.to_string());
        line(
            &mut s,
            "  Read on retry:",
            &format!("{} sectors", r.stats.recovered_sectors),
        );
        line(
            &mut s,
            "  Unreadable:",
            &format!(
                "{} sectors ({} bytes, filled with zeros)",
                r.bad_sectors, r.bad_bytes
            ),
        );
        for l in &r.stats.levels {
            line(
                &mut s,
                "  Level change:",
                &format!("{} ({}) – {}", l.level, l.name, l.reason),
            );
        }
        if let Some(m) = &r.map_file {
            line(&mut s, "  Map file:", m);
        }
        if let Some(m) = &r.resume_file {
            line(&mut s, "  Resume state:", m);
        }
        if !r.bad_ranges.is_empty() {
            let _ = writeln!(s, "  Unreadable ranges (byte offset, length):");
            for (o, l) in r.bad_ranges.iter().take(200) {
                let _ = writeln!(s, "    {o:>16}  {l}");
            }
            if r.bad_ranges.len() > 200 || r.bad_ranges_truncated {
                let _ = writeln!(s, "    … complete list in the JSON file or map");
            }
        }
        if !r.damaged_ranges.is_empty() {
            let _ = writeln!(
                s,
                "  Damaged in the source ({} ranges, {} bytes, zeros in the image; byte offset, length):",
                r.damaged_range_count, r.damaged_bytes
            );
            for (o, l) in r.damaged_ranges.iter().take(200) {
                let _ = writeln!(s, "    {o:>16}  {l}");
            }
            if r.damaged_range_count > 200 {
                let _ = writeln!(s, "    … more in the JSON file or map");
            }
        }
        if !self.encryption.is_empty() {
            let _ = writeln!(s, "\nEncryption");
            for v in &self.encryption {
                line(
                    &mut s,
                    &format!("  {}:", v.label),
                    &format!(
                        "{}{}{}",
                        v.name,
                        v.cipher
                            .as_deref()
                            .map(|c| format!(", {c}"))
                            .unwrap_or_default(),
                        if v.unlocked {
                            format!(
                                ", unlocked with {}",
                                kind_label(v.unlocked_with.as_deref().unwrap_or("?"))
                            )
                        } else {
                            ", not unlocked".into()
                        }
                    ),
                );
                if let Some(w) = &v.warning {
                    line(&mut s, "    Warning:", w);
                }
                if let Some(id) = &v.id {
                    line(&mut s, "    ID:", id);
                }
                if !v.protectors.is_empty() {
                    let p: Vec<String> = v.protectors.iter().map(|p| kind_label(p)).collect();
                    line(&mut s, "    Protectors:", &p.join(", "));
                }
            }
            line(
                &mut s,
                "  This image:",
                if self.decrypted {
                    "decrypted"
                } else {
                    "as on the disk (encrypted)"
                },
            );
        }
        for r in &self.related {
            let _ = writeln!(
                s,
                "\n{}",
                if r.role == "decrypted" {
                    "Associated decrypted image"
                } else {
                    "Associated encrypted image"
                }
            );
            for f in &r.files {
                line(&mut s, "  File:", f);
            }
            if let Some(h) = &r.hashes {
                line(&mut s, "  SHA-256:", &h.sha256);
            }
            line(&mut s, "  State:", &r.state);
        }
        if let Some(l) = &self.logical {
            let _ = writeln!(s, "\nLogical acquisition");
            line(
                &mut s,
                "  Read:",
                match l.mode.as_str() {
                    "raw" => "file system directly from the disk",
                    "host" => "via the operating system (mounted)",
                    _ => "depending on the source (see below)",
                },
            );
            line(&mut s, "  File system:", &l.filesystem);
            for q in &l.sources {
                line(&mut s, "  Source:", q);
            }
            for sel in &l.selection {
                line(&mut s, "  Selection:", sel);
            }
            line(&mut s, "  Files:", &l.files.to_string());
            line(&mut s, "  Bytes:", &l.bytes.to_string());
            if l.streams > 0 {
                line(&mut s, "  Alternate data streams:", &l.streams.to_string());
            }
            if l.empty_folders > 0 {
                line(&mut s, "  Empty folders:", &l.empty_folders.to_string());
            }
            if let Some(f) = &l.file_list {
                line(&mut s, "  Hash list:", f);
            }
            if l.escaped_total > 0 {
                line(&mut s, "  Escaped names:", &l.escaped_total.to_string());
                for x in l.escaped.iter().take(200) {
                    let _ = writeln!(s, "    {}", printable(x));
                }
            }
            if l.damaged_total > 0 {
                line(&mut s, "  Damaged files:", &l.damaged_total.to_string());
                for x in l.damaged.iter().take(200) {
                    let _ = writeln!(s, "    {}", printable(x));
                }
            }
            if l.skipped_total > 0 {
                line(&mut s, "  Not acquired:", &l.skipped_total.to_string());
                for x in l.skipped.iter().take(200) {
                    let _ = writeln!(s, "    {}", printable(x));
                }
            }
        }
        if let Some(l) = &self.live {
            let _ = writeln!(s, "\nRunning system");
            line(&mut s, "  Host:", &l.host);
            line(&mut s, "  User:", &l.user);
            line(
                &mut s,
                "  Privileges:",
                if l.elevated {
                    "Administrator/root"
                } else {
                    "restricted"
                },
            );
            line(&mut s, "  System:", &l.os);
            line(
                &mut s,
                "  System disk:",
                if l.system { "yes" } else { "no" },
            );
            for m in &l.mounted {
                line(&mut s, "  Mounted:", m);
            }
            if let Some(sn) = &l.snapshot {
                line(&mut s, "  Shadow copy:", sn);
            }
            line(&mut s, "  Program:", &l.program);
            // Only a source this system had in use (system disk, mounted, read from a
            // shadow copy) may have changed; an attached, unmounted disk was not in use.
            if l.system || !l.mounted.is_empty() || l.snapshot.is_some() {
                let _ = writeln!(
                    s,
                    "  The source was in use during the acquisition; its content may have changed meanwhile."
                );
            } else if l.mounted_unknown {
                let _ = writeln!(
                    s,
                    "  Unknown whether the source was mounted on this computer during the acquisition (not determinable)."
                );
            } else {
                let _ = writeln!(
                    s,
                    "  The source was not mounted on this computer during the acquisition."
                );
            }
        }
        if !self.warnings.is_empty() {
            let _ = writeln!(s, "\nNotes");
            for w in &self.warnings {
                let _ = writeln!(s, "  - {}", printable(w));
            }
        }
        if !self.previous_runs.is_empty() {
            let _ = writeln!(s, "\nEarlier runs (continued with resume)");
            for r in &self.previous_runs {
                line(
                    &mut s,
                    "  Run:",
                    &format!(
                        "started {}{}, state {}{}",
                        r.started,
                        if r.finished.is_empty() {
                            String::new()
                        } else {
                            format!(", ended {}", r.finished)
                        },
                        r.state,
                        r.host
                            .as_ref()
                            .map(|h| format!(", host {}", h.name))
                            .unwrap_or_default()
                    ),
                );
                if let Some(e) = &r.error {
                    line(&mut s, "    Error:", e);
                }
            }
        }
        if !self.pipeline.is_empty() {
            let _ = writeln!(s, "\nPipeline");
            for p in &self.pipeline {
                let _ = writeln!(s, "  - {}", printable(p));
            }
        }
        if let Some(seal) = &self.seal {
            let _ = writeln!(s, "\nSeal");
            line(&mut s, "  SHA-256 of the report", &seal.report);
            if let Some(e) = &seal.errors_file {
                line(&mut s, "  SHA-256 of the error log", e);
            }
            if !seal.previous.is_empty() {
                line(&mut s, "  Previous state", &seal.previous);
            }
            let _ = writeln!(
                s,
                "  Check with: flowN6 audit acquisition --report <this report's .acquire.json>"
            );
        }
        s
    }

    /// Writes JSON and text next to `base` (`base.acquire.json`, `base.acquire.txt`).
    pub fn save(&mut self, base: &Path) -> std::io::Result<PathBuf> {
        let mut json = base.as_os_str().to_os_string();
        json.push(".acquire.json");
        let json = PathBuf::from(json);
        let mut txt = base.as_os_str().to_os_string();
        txt.push(".acquire.txt");
        let prev = self.report_file.replace(json.display().to_string());
        let prev_seal = self.seal.clone();
        let errors = self.errors_file.as_ref().map(PathBuf::from);
        let list = self
            .logical
            .as_ref()
            .and_then(|l| l.file_list.as_ref())
            .map(PathBuf::from);
        apply_seal(self, errors.as_deref(), list.as_deref().as_slice())?;
        let res = serde_json::to_vec_pretty(self)
            .map_err(std::io::Error::other)
            .and_then(|body| write_atomic(&json, &body))
            .and_then(|()| write_atomic(&PathBuf::from(txt), self.text().as_bytes()));
        match res {
            Ok(()) => Ok(json),
            Err(e) => {
                self.report_file = prev;
                self.seal = prev_seal;
                Err(e)
            }
        }
    }

    /// The report written at the start or before the verification ([`Report::save`]); an
    /// error is returned, the caller decides whether it stops the acquisition.
    pub fn save_interim(&mut self, base: &Path, state: &str) -> std::io::Result<PathBuf> {
        self.state = state.into();
        self.save(base)
    }

    pub fn started_at(&mut self, secs: i64) {
        self.started = iso(secs);
    }
}

/// Writes `path` via a temporary file next to it and a rename, so that a report is never left
/// half-written (an interrupted rewrite keeps the previous version).
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saved report checks; a changed value or a changed error log does not; the seal chains
    /// over the saves of one acquisition.
    #[test]
    fn seal_detects_changes() {
        let d = tempfile::tempdir().expect("tmp");
        let base = d.path().join("img");
        let errors = d.path().join("img.errors.jsonl");
        std::fs::write(&errors, "{\"range\":[0,512]}\n").expect("errors");
        let mut r = Report {
            version: 1,
            tool: "t".into(),
            state: "running".into(),
            errors_file: Some(errors.display().to_string()),
            ..Report::default()
        };
        let json = r.save(&base).expect("save");
        let first = r.seal.clone().expect("seal").report;
        r.state = "done".into();
        r.save(&base).expect("save");
        assert_eq!(r.seal.as_ref().expect("seal").previous, first);
        let c = check_seal(&json).expect("check");
        assert!(
            c.sealed && c.report_ok && c.errors_ok == Some(true),
            "{c:?}"
        );
        let text = std::fs::read_to_string(d.path().join("img.acquire.txt")).expect("txt");
        assert!(text.contains(&r.seal.as_ref().expect("seal").report));

        let changed = std::fs::read_to_string(&json)
            .expect("read")
            .replace("\"done\"", "\"failed\"");
        std::fs::write(&json, changed).expect("write");
        assert!(!check_seal(&json).expect("check").report_ok);

        r.save(&base).expect("save");
        std::fs::write(&errors, "{}\n").expect("errors");
        assert_eq!(check_seal(&json).expect("check").errors_ok, Some(false));
    }

    /// Control characters in values (a file name with a newline) do not break the lines of the
    /// text report.
    #[test]
    fn printable_values() {
        assert_eq!(printable("plain.txt"), "plain.txt");
        assert_eq!(printable("nl\nx\t\u{1b}.txt"), "nl\\nx\\t\\u{1b}.txt");
        let mut r = Report {
            state: "verifying".into(),
            ..Report::default()
        };
        r.warnings.push("a\nb".into());
        let t = r.text();
        assert!(t.contains("  - a\\nb\n"), "{t}");
        assert!(t.contains("verifying"), "{t}");
    }
}
