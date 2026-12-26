//! Acquire the memory of the running system (ADR 0063).
//!
//! - **Linux:** `/proc/kcore` (ELF core) restricted to the "System RAM" ranges from `/proc/iomem`;
//!   the physical address of every `PT_LOAD` segment is in `p_paddr` (method
//!   as in AVML). Fallback `/dev/crash`, then `/dev/mem`. Needs root.
//! - **Windows:** no own kernel driver; if WinPmem is next to FLOW, it writes a raw image,
//!   FLOW hashes it and writes the report.
//! - **macOS:** not possible (SIP, Apple Silicon).
//!
//! Formats: LiME (per range a 32-byte header, then the data; read by Volatility 3) or raw
//! (gaps between the ranges filled with zeros, offset = physical address).

use crate::hash::{Digests, MultiHasher};
use crate::live::LiveInfo;
use crate::{AcquireError, Event, Result};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// LiME header: magic `EMiL` (0x4C694D45), version 1.
pub const LIME_MAGIC: u32 = 0x4C69_4D45;
pub const LIME_VERSION: u32 = 1;

/// Target format for the memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemFormat {
    Lime,
    Raw,
}

impl MemFormat {
    pub fn parse(s: &str) -> Option<MemFormat> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lime" => Some(MemFormat::Lime),
            "raw" | "dd" | "mem" => Some(MemFormat::Raw),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MemFormat::Lime => "lime",
            MemFormat::Raw => "raw",
        }
    }

    /// Default of this platform: LiME under Linux, raw under Windows (WinPmem).
    pub fn platform_default() -> MemFormat {
        if cfg!(windows) {
            MemFormat::Raw
        } else {
            MemFormat::Lime
        }
    }
}

/// Target with extension (`.lime`, `.raw`) if none is given.
pub fn memory_target(target: &Path, format: MemFormat) -> PathBuf {
    if target.extension().is_some() {
        target.to_path_buf()
    } else {
        target.with_extension(format.as_str())
    }
}

/// An acquired range of physical memory (end inclusive, as in `/proc/iomem`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRange {
    pub start: u64,
    pub end: u64,
    pub bytes: u64,
}

/// Report of a RAM acquisition: `<target without extension>.acquire.json` and `.txt`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReport {
    pub version: u32,
    pub tool: String,
    /// Build of the tool (git commit, `+dirty`, or `unknown`; [`crate::BUILD`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_build: Option<String>,
    /// `done`.
    pub state: String,
    pub started: String,
    pub finished: String,
    pub duration_secs: f64,
    /// `/proc/kcore`, `/dev/crash`, `/dev/mem`, `winpmem`.
    pub method: String,
    pub format: String,
    pub target: String,
    /// Memory according to the system (sum of the ranges or physical memory).
    pub ram_bytes: u64,
    /// Size of the image file.
    pub image_bytes: u64,
    /// Unreadable pages (filled with zeros).
    pub unreadable_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<MemoryRange>,
    pub hashes: Digests,
    pub live: LiveInfo,
    /// External tool (WinPmem) with path and SHA-256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_file: Option<String>,
    /// Seal of this report (ADR 0091 phase 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<crate::report::Seal>,
}

impl crate::report::Sealable for MemoryReport {
    fn seal_slot(&mut self) -> &mut Option<crate::report::Seal> {
        &mut self.seal
    }
}

impl MemoryReport {
    pub fn text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "FLOW – Memory acquisition");
        let _ = writeln!(s, "=========================\n");
        let _ = writeln!(s, "Tool:          {}", self.tool);
        if let Some(b) = &self.engine_build {
            let _ = writeln!(s, "Build:         {b}");
        }
        let _ = writeln!(s, "Start (UTC):   {}", self.started);
        let _ = writeln!(s, "End (UTC):     {}", self.finished);
        let _ = writeln!(s, "Duration:      {:.1} s", self.duration_secs);
        let _ = writeln!(s, "Source:        {}", self.method);
        if let Some(h) = &self.helper {
            let _ = writeln!(s, "Helper:        {h}");
        }
        let _ = writeln!(s, "Format:        {}", self.format);
        let _ = writeln!(s, "Target:        {}", self.target);
        let _ = writeln!(s, "RAM:           {} bytes", self.ram_bytes);
        let _ = writeln!(s, "Image:         {} bytes", self.image_bytes);
        if self.unreadable_bytes > 0 {
            let _ = writeln!(
                s,
                "Unreadable:    {} bytes (filled with zeros)",
                self.unreadable_bytes
            );
        }
        if let Some(m) = &self.hashes.md5 {
            let _ = writeln!(s, "MD5:           {m}");
        }
        if let Some(m) = &self.hashes.sha1 {
            let _ = writeln!(s, "SHA-1:         {m}");
        }
        let _ = writeln!(s, "SHA-256:       {}", self.hashes.sha256);
        let _ = writeln!(s, "\nRunning system");
        let _ = writeln!(s, "  Host:        {}", self.live.host);
        let _ = writeln!(s, "  User:        {}", self.live.user);
        let _ = writeln!(s, "  System:      {}", self.live.os);
        let _ = writeln!(s, "  Program:     {}", self.live.program);
        let _ = writeln!(
            s,
            "  The memory changed while being read; the image is not a point-in-time snapshot. The hashes apply to the file, not to the memory."
        );
        if !self.ranges.is_empty() {
            let _ = writeln!(s, "\nRanges (physical addresses)");
            for r in &self.ranges {
                let _ = writeln!(
                    s,
                    "  {:#014x}-{:#014x}  {:>14} bytes",
                    r.start, r.end, r.bytes
                );
            }
        }
        if !self.warnings.is_empty() {
            let _ = writeln!(s, "\nNotes");
            for w in &self.warnings {
                let _ = writeln!(s, "  - {w}");
            }
        }
        s
    }

    pub fn save(&mut self, target: &Path) -> io::Result<PathBuf> {
        let base = target.with_extension("");
        let mut json = base.as_os_str().to_os_string();
        json.push(".acquire.json");
        let json = PathBuf::from(json);
        let mut txt = base.as_os_str().to_os_string();
        txt.push(".acquire.txt");
        // Never over the report of another acquisition with the same base name.
        let write_new = |p: &Path, b: &[u8]| -> io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(p)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))?;
            f.write_all(b)?;
            f.sync_all()
        };
        self.report_file = Some(json.display().to_string());
        crate::report::apply_seal(self, None, &[])?;
        let body = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        write_new(&json, &body)?;
        let mut text = self.text();
        if let Some(seal) = &self.seal {
            text.push_str(&format!(
                "\nSeal (SHA-256 of the report): {}\n",
                seal.report
            ));
        }
        write_new(Path::new(&txt), text.as_bytes())?;
        Ok(json)
    }
}

/// Acquires the memory to `target` (must not exist; without extension `.lime`
/// or `.raw` is appended). On error or cancellation the incomplete file is removed.
pub fn acquire_memory(
    target: &Path,
    format: MemFormat,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<MemoryReport> {
    #[cfg(target_os = "linux")]
    {
        linux::acquire(target, format, on, cancel)
    }
    #[cfg(windows)]
    {
        windows::acquire(target, format, on, cancel)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (target, format, on, cancel);
        Err(AcquireError::Io(io::Error::new(
            io::ErrorKind::Unsupported,
            if cfg!(target_os = "macos") {
                "Memory cannot be acquired under macOS: System Integrity Protection and Apple Silicon prevent any access to physical memory (no /dev/mem, no kernel extensions without disabling SIP). Volatile data (flowN6 live volatile) can still be collected."
            } else {
                "Memory cannot be acquired on this operating system"
            },
        )))
    }
}

/// Files next to the image that a memory acquisition writes; an existing one belongs to
/// another acquisition (`ram.raw` next to `ram.lime` or `ram.E01`).
#[cfg(any(target_os = "linux", windows, test))]
fn refuse_side_files(target: &Path) -> Result<()> {
    let base = target.with_extension("");
    let found: Vec<String> = [".acquire.json", ".acquire.txt", ".winpmem.log"]
        .iter()
        .map(|s| {
            let mut p = base.as_os_str().to_os_string();
            p.push(s);
            PathBuf::from(p)
        })
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .collect();
    if found.is_empty() {
        return Ok(());
    }
    Err(AcquireError::Input(format!(
        "{} already exists and belongs to another acquisition; it will not be overwritten – choose another target",
        found.join(", ")
    )))
}

/// Create a new target file (never overwrite).
#[cfg(any(target_os = "linux", windows))]
fn create_target(target: &Path) -> Result<std::fs::File> {
    if let Some(p) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(p).map_err(|e| AcquireError::Write {
            path: p.to_path_buf(),
            source: e,
        })?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                AcquireError::Input(format!(
                    "The target {} already exists; it will not be overwritten.",
                    target.display()
                ))
            } else {
                AcquireError::Write {
                    path: target.to_path_buf(),
                    source: e,
                }
            }
        })
}

/// Note if the target is on the system disk.
#[cfg(any(target_os = "linux", windows))]
fn system_disk_warning(target: &Path) -> Option<String> {
    let root = PathBuf::from(if cfg!(windows) {
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
    } else {
        "/".into()
    });
    let t = crate::live::backing_disks(target);
    (!t.is_empty() && crate::live::backing_disks(&root).iter().any(|d| t.contains(d))).then(|| {
        "The target is on the system disk: writing overwrites free space that may contain deleted data. Better choose an external target.".to_string()
    })
}

// ------------------------------------------------------------------ /proc/iomem, ELF, LiME

/// Top-level "System RAM" ranges from `/proc/iomem` (start, end inclusive).
pub fn parse_iomem(text: &str) -> Vec<(u64, u64)> {
    text.lines()
        .filter(|l| !l.starts_with(' '))
        .filter_map(|l| {
            let (range, name) = l.split_once(" : ")?;
            if name.trim() != "System RAM" {
                return None;
            }
            let (a, b) = range.trim().split_once('-')?;
            Some((
                u64::from_str_radix(a, 16).ok()?,
                u64::from_str_radix(b, 16).ok()?,
            ))
        })
        .collect()
}

/// A `PT_LOAD` segment of an ELF core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadSegment {
    pub offset: u64,
    pub vaddr: u64,
    pub paddr: u64,
    pub filesz: u64,
    pub memsz: u64,
}

fn le16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .and_then(|x| x.try_into().ok())
        .map(u16::from_le_bytes)
        .unwrap_or(0)
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .and_then(|x| x.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .and_then(|x| x.try_into().ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0)
}

/// `PT_LOAD` segments of an ELF64 core (little-endian), also with `PN_XNUM` (count in the
/// first section header).
pub fn parse_elf_loads(
    read: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
) -> io::Result<Vec<LoadSegment>> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let mut h = [0u8; 64];
    read(0, &mut h)?;
    if &h[..4] != b"\x7fELF" {
        return Err(bad("not an ELF core"));
    }
    if h[4] != 2 || h[5] != 1 {
        return Err(bad("only ELF64 little-endian is supported"));
    }
    let phoff = le64(&h, 0x20);
    let shoff = le64(&h, 0x28);
    let phentsize = le16(&h, 0x36) as u64;
    let mut phnum = le16(&h, 0x38) as u64;
    if phnum == 0xffff {
        let mut sh = [0u8; 64];
        read(shoff, &mut sh)?;
        phnum = le32(&sh, 0x2c) as u64;
    }
    if phentsize < 56 || phnum > 1 << 20 {
        return Err(bad("invalid program headers"));
    }
    let mut buf = vec![0u8; (phnum * phentsize) as usize];
    read(phoff, &mut buf)?;
    Ok(buf
        .chunks_exact(phentsize as usize)
        .filter(|p| le32(p, 0) == 1)
        .map(|p| LoadSegment {
            offset: le64(p, 8),
            vaddr: le64(p, 16),
            paddr: le64(p, 24),
            filesz: le64(p, 32),
            memsz: le64(p, 40),
        })
        .collect())
}

/// A piece to read: physical address, length, offset in the source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub phys: u64,
    pub len: u64,
    pub offset: u64,
}

/// Map RAM ranges via the segments' `p_paddr` to offsets in `/proc/kcore`.
/// Segments without a physical address (`p_paddr` = -1: vmalloc, modules) do not count. What no
/// segment covers is missing (LiME) or stays zero (raw). Adjacent pieces are
/// merged.
pub fn plan_kcore(ram: &[(u64, u64)], segs: &[LoadSegment]) -> Vec<Chunk> {
    let segs: Vec<&LoadSegment> = segs
        .iter()
        .filter(|s| s.paddr != u64::MAX && s.filesz > 0)
        .collect();
    let mut out: Vec<Chunk> = Vec::new();
    for &(start, end) in ram {
        let Some(stop) = end.checked_add(1) else {
            continue;
        };
        let mut cur = start;
        while cur < stop {
            let hit = segs
                .iter()
                .find(|s| s.paddr <= cur && cur < s.paddr.saturating_add(s.filesz));
            match hit {
                Some(s) => {
                    let len = stop.min(s.paddr.saturating_add(s.filesz)) - cur;
                    let c = Chunk {
                        phys: cur,
                        len,
                        offset: s.offset + (cur - s.paddr),
                    };
                    match out.last_mut() {
                        Some(l) if l.phys + l.len == c.phys && l.offset + l.len == c.offset => {
                            l.len += c.len
                        }
                        _ => out.push(c),
                    }
                    cur += len;
                }
                None => {
                    // Next segment that starts in this range.
                    match segs
                        .iter()
                        .map(|s| s.paddr)
                        .filter(|p| *p > cur && *p < stop)
                        .min()
                    {
                        Some(n) => cur = n,
                        None => break,
                    }
                }
            }
        }
    }
    out
}

/// Header of a LiME range (`end` inclusive).
pub fn lime_header(start: u64, end: u64) -> [u8; 32] {
    let mut h = [0u8; 32];
    h[0..4].copy_from_slice(&LIME_MAGIC.to_le_bytes());
    h[4..8].copy_from_slice(&LIME_VERSION.to_le_bytes());
    h[8..16].copy_from_slice(&start.to_le_bytes());
    h[16..24].copy_from_slice(&end.to_le_bytes());
    h
}

/// Result of [`write_image`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteStats {
    pub written: u64,
    pub unreadable: u64,
}

const BLOCK: usize = 4 << 20;
const PAGE: usize = 4096;

/// Writes the pieces as LiME or raw to `out` and hashes on the way. `read(offset, buf)` reads
/// from the source; if a block fails, it is read page by page and unreadable parts are filled with zeros.
pub fn write_image(
    read: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
    chunks: &[Chunk],
    format: MemFormat,
    out: &mut dyn Write,
    hasher: &mut MultiHasher,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<WriteStats> {
    let total: u64 = chunks.iter().map(|c| c.len).sum();
    let mut st = WriteStats::default();
    let mut done = 0u64;
    let mut pos = 0u64; // raw: aktuelle physische Adresse
    let mut buf = vec![0u8; BLOCK];
    let t0 = Instant::now();
    let mut last = Instant::now();
    let mut emit = |b: &[u8], st: &mut WriteStats, out: &mut dyn Write| -> Result<()> {
        out.write_all(b)?;
        hasher.update(b);
        st.written += b.len() as u64;
        Ok(())
    };
    for c in chunks {
        match format {
            MemFormat::Lime => emit(&lime_header(c.phys, c.phys + c.len - 1), &mut st, out)?,
            MemFormat::Raw => {
                buf.fill(0);
                while pos < c.phys {
                    let n = (c.phys - pos).min(BLOCK as u64) as usize;
                    emit(&buf[..n], &mut st, out)?;
                    pos += n as u64;
                }
            }
        }
        let mut off = 0u64;
        while off < c.len {
            if cancel.load(Ordering::Relaxed) {
                return Err(AcquireError::Cancelled);
            }
            let n = (c.len - off).min(BLOCK as u64) as usize;
            let b = &mut buf[..n];
            if read(c.offset + off, b).is_err() {
                for (i, page) in b.chunks_mut(PAGE).enumerate() {
                    if read(c.offset + off + (i * PAGE) as u64, page).is_err() {
                        page.fill(0);
                        st.unreadable += page.len() as u64;
                    }
                }
            }
            emit(b, &mut st, out)?;
            off += n as u64;
            done += n as u64;
            if last.elapsed().as_millis() >= 250 || done == total {
                last = Instant::now();
                let secs = t0.elapsed().as_secs_f64();
                on(Event::Progress {
                    phase: "memory".into(),
                    done,
                    total,
                    bad_bytes: st.unreadable,
                    level: 0,
                    rate: if secs > 0.0 { done as f64 / secs } else { 0.0 },
                });
            }
        }
        pos = c.phys + c.len;
    }
    Ok(st)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::TOOL;
    use crate::hash::HashSet;
    use crate::util::now_ms;
    use crate::volatile::iso_ms;
    use std::fs::File;
    use std::os::unix::fs::FileExt;

    /// An opened source with the pieces to read.
    fn open_source(
        ram: &[(u64, u64)],
        warnings: &mut Vec<String>,
    ) -> Result<(File, Vec<Chunk>, String)> {
        let mut errors = Vec::new();
        match File::open("/proc/kcore") {
            Ok(f) => {
                let segs = parse_elf_loads(&mut |o, b| f.read_exact_at(b, o));
                match segs {
                    Ok(segs) => {
                        let chunks = plan_kcore(ram, &segs);
                        let probe = chunks.first().map(|c| {
                            let mut p = [0u8; PAGE];
                            f.read_exact_at(&mut p[..(c.len as usize).min(PAGE)], c.offset)
                        });
                        match probe {
                            Some(Ok(())) => return Ok((f, chunks, "/proc/kcore".into())),
                            Some(Err(e)) => errors.push(format!("/proc/kcore: {e}")),
                            None => errors
                                .push("/proc/kcore: no segments with physical addresses".into()),
                        }
                    }
                    Err(e) => errors.push(format!("/proc/kcore: {e}")),
                }
            }
            Err(e) => errors.push(format!("/proc/kcore: {e}")),
        }
        for dev in ["/dev/crash", "/dev/mem"] {
            match File::open(dev) {
                Ok(f) => {
                    let chunks: Vec<Chunk> = ram
                        .iter()
                        .map(|&(s, e)| Chunk {
                            phys: s,
                            len: e - s + 1,
                            offset: s,
                        })
                        .collect();
                    let mut p = [0u8; PAGE];
                    let probe = chunks
                        .first()
                        .map(|c| f.read_exact_at(&mut p[..(c.len as usize).min(PAGE)], c.offset));
                    match probe {
                        Some(Ok(())) => {
                            warnings.push(format!(
                                "/proc/kcore not usable ({}); read via {dev}",
                                errors.join("; ")
                            ));
                            return Ok((f, chunks, dev.into()));
                        }
                        Some(Err(e)) => errors.push(format!("{dev}: {e}")),
                        None => {}
                    }
                }
                Err(e) => errors.push(format!("{dev}: {e}")),
            }
        }
        Err(AcquireError::Input(format!(
            "No memory source readable ({}). Root privileges and a kernel with /proc/kcore (CONFIG_PROC_KCORE) are required; under lockdown/Secure Boot access may be blocked.",
            errors.join("; ")
        )))
    }

    pub fn acquire(
        target: &Path,
        format: MemFormat,
        on: &mut dyn FnMut(Event),
        cancel: &AtomicBool,
    ) -> Result<MemoryReport> {
        let started = now_ms();
        let target = memory_target(target, format);
        let iomem = std::fs::read_to_string("/proc/iomem")
            .map_err(|e| AcquireError::Input(format!("/proc/iomem not readable: {e}")))?;
        let ram = parse_iomem(&iomem);
        if ram.is_empty() {
            return Err(AcquireError::Input(
                "/proc/iomem lists no \"System RAM\" ranges.".into(),
            ));
        }
        if ram.iter().all(|&(s, e)| s == 0 && e == 0) {
            return Err(AcquireError::Input(
                "Memory acquisition needs root privileges: without root /proc/iomem shows only zeros and /proc/kcore is blocked. Please start with sudo.".into(),
            ));
        }
        let mut warnings: Vec<String> = system_disk_warning(&target).into_iter().collect();
        on(Event::Phase {
            phase: "open".into(),
            label: "Open the memory source".into(),
        });
        let (src, chunks, method) = open_source(&ram, &mut warnings)?;
        let ram_bytes: u64 = ram.iter().map(|&(s, e)| e - s + 1).sum();
        let covered: u64 = chunks.iter().map(|c| c.len).sum();
        if covered < ram_bytes {
            warnings.push(format!(
                "{} bytes of RAM without a segment in {method} (not acquired)",
                ram_bytes - covered
            ));
        }
        let live = LiveInfo::collect(false, Vec::new(), None);
        refuse_side_files(&target)?;
        let file = create_target(&target)?;
        let mut out = io::BufWriter::with_capacity(BLOCK, file);
        let mut hasher = MultiHasher::new(HashSet::default());
        on(Event::Phase {
            phase: "memory".into(),
            label: format!("Read memory ({method}) → {}", target.display()),
        });
        let res = write_image(
            &mut |o, b| src.read_exact_at(b, o),
            &chunks,
            format,
            &mut out,
            &mut hasher,
            on,
            cancel,
        )
        .and_then(|st| {
            out.flush()?;
            out.get_ref().sync_all()?;
            Ok(st)
        });
        drop(out);
        let st = match res {
            Ok(st) => st,
            Err(e) => {
                let _ = std::fs::remove_file(&target);
                return Err(e);
            }
        };
        if st.unreadable > 0 {
            warnings.push(format!(
                "{} bytes not readable, filled with zeros",
                st.unreadable
            ));
        }
        let finished = now_ms();
        let mut report = MemoryReport {
            version: 1,
            tool: TOOL.to_string(),
            engine_build: Some(crate::BUILD.into()),
            state: "done".into(),
            started: iso_ms(started),
            finished: iso_ms(finished),
            duration_secs: (finished - started) as f64 / 1000.0,
            method,
            format: format.as_str().into(),
            target: target.display().to_string(),
            ram_bytes,
            image_bytes: st.written,
            unreadable_bytes: st.unreadable,
            ranges: chunks
                .iter()
                .map(|c| MemoryRange {
                    start: c.phys,
                    end: c.phys + c.len - 1,
                    bytes: c.len,
                })
                .collect(),
            hashes: hasher.finish(),
            live,
            helper: None,
            warnings,
            report_file: None,
            seal: None,
        };
        report.save(&target)?;
        on(Event::Phase {
            phase: "done".into(),
            label: "Memory acquired".into(),
        });
        Ok(report)
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::TOOL;
    use crate::hash::HashSet;
    use crate::util::now_ms;
    use crate::volatile::iso_ms;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    const MISSING: &str = "Memory acquisition under Windows needs WinPmem (Apache-2.0, https://github.com/Velocidex/WinPmem): put the file winpmem_mini_x64_*.exe next to flowN6.exe or into a folder `tools` next to it (or set FLOWN6_WINPMEM to its path) and start FLOW as administrator. FLOW does not ship its own kernel driver.";

    fn is_winpmem(p: &Path) -> bool {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase())
            .is_some_and(|n| {
                (n.starts_with("winpmem") || n.starts_with("go-winpmem")) && n.ends_with(".exe")
            })
    }

    /// WinPmem: `FLOWN6_WINPMEM`, otherwise next to the program or in `tools` next to it.
    pub fn find_winpmem() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("FLOWN6_WINPMEM").map(PathBuf::from) {
            return p.is_file().then_some(p);
        }
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        for d in [dir.clone(), dir.join("tools")] {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut found: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && is_winpmem(p))
                .collect();
            found.sort();
            if let Some(p) = found.pop() {
                return Some(p);
            }
        }
        None
    }

    fn total_phys() -> u64 {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data; dwLength is set as required.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `m` is valid and correctly sized.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            m.ullTotalPhys
        } else {
            0
        }
    }

    fn sha256_file(p: &Path) -> io::Result<String> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut f = std::fs::File::open(p)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(crate::hash::hex(&h.finalize()))
    }

    /// Hashes the image WinPmem wrote.
    pub(super) fn hash_image(
        target: &Path,
        size: u64,
        on: &mut dyn FnMut(Event),
        cancel: &AtomicBool,
    ) -> Result<Digests> {
        use std::io::Read;
        let mut hasher = MultiHasher::new(HashSet::default());
        let mut f = std::fs::File::open(target)?;
        let mut buf = vec![0u8; BLOCK];
        let mut done = 0u64;
        let t1 = Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(AcquireError::Cancelled);
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            done += n as u64;
            let secs = t1.elapsed().as_secs_f64();
            on(Event::Progress {
                phase: "hash".into(),
                done,
                total: size,
                bad_bytes: 0,
                level: 0,
                rate: if secs > 0.0 { done as f64 / secs } else { 0.0 },
            });
        }
        Ok(hasher.finish())
    }

    pub fn acquire(
        target: &Path,
        format: MemFormat,
        on: &mut dyn FnMut(Event),
        cancel: &AtomicBool,
    ) -> Result<MemoryReport> {
        use std::io::Read;
        let started = now_ms();
        if format != MemFormat::Raw {
            return Err(AcquireError::Input(
                "Under Windows WinPmem writes a raw image; please choose --format raw.".into(),
            ));
        }
        let exe = find_winpmem().ok_or_else(|| AcquireError::Input(MISSING.into()))?;
        let live = LiveInfo::collect(false, Vec::new(), None);
        if !live.elevated {
            return Err(AcquireError::Input(
                "Memory acquisition with WinPmem needs administrator privileges: start FLOW or the command prompt as administrator.".into(),
            ));
        }
        let target = memory_target(target, format);
        refuse_side_files(&target)?;
        // Reserve the target (never overwrite), then release it again for WinPmem.
        drop(create_target(&target)?);
        let _ = std::fs::remove_file(&target);
        let mut warnings: Vec<String> = system_disk_warning(&target).into_iter().collect();
        let helper = format!(
            "{} (SHA-256 {})",
            exe.display(),
            sha256_file(&exe).unwrap_or_else(|e| format!("not readable: {e}"))
        );
        let go = exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with("go-"));
        let mut args: Vec<std::ffi::OsString> = Vec::new();
        if go {
            args.push("acquire".into());
        }
        args.push(target.as_os_str().to_os_string());
        let mut log_path = target.with_extension("").into_os_string();
        log_path.push(".winpmem.log");
        let log_path = PathBuf::from(log_path);
        on(Event::Phase {
            phase: "memory".into(),
            label: format!("Read memory with WinPmem → {}", target.display()),
        });
        let mut child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| {
                AcquireError::Input(format!(
                    "WinPmem cannot be started ({}): {e}",
                    exe.display()
                ))
            })?;
        let mut so = child.stdout.take();
        let mut se = child.stderr.take();
        let t_out = std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(o) = so.as_mut() {
                let _ = o.read_to_end(&mut b);
            }
            b
        });
        let t_err = std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(o) = se.as_mut() {
                let _ = o.read_to_end(&mut b);
            }
            b
        });
        let total = total_phys();
        let t0 = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            let done = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
            let secs = t0.elapsed().as_secs_f64();
            on(Event::Progress {
                phase: "memory".into(),
                done,
                total: total.max(done),
                bad_bytes: 0,
                level: 0,
                rate: if secs > 0.0 { done as f64 / secs } else { 0.0 },
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        let mut log = t_out.join().unwrap_or_default();
        log.extend(t_err.join().unwrap_or_default());
        let _ = std::fs::write(&log_path, &log);
        let Some(status) = status else {
            let _ = std::fs::remove_file(&target);
            return Err(AcquireError::Cancelled);
        };
        let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        if !status.success() || size == 0 {
            let _ = std::fs::remove_file(&target);
            let text = String::from_utf8_lossy(&log);
            let tail: Vec<&str> = text.lines().rev().take(5).collect();
            return Err(AcquireError::Input(format!(
                "WinPmem failed (exit code {}): {}",
                status.code().map_or("-".into(), |c| c.to_string()),
                tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
            )));
        }
        on(Event::Phase {
            phase: "hash".into(),
            label: "Hash image".into(),
        });
        let hashes = match hash_image(&target, size, on, cancel) {
            Ok(h) => h,
            Err(e) => {
                // Without hashes and report the image is not left behind.
                let _ = std::fs::remove_file(&target);
                return Err(e);
            }
        };
        warnings.push(format!(
            "Read with WinPmem; its output is in {}",
            log_path.display()
        ));
        let finished = now_ms();
        let mut report = MemoryReport {
            version: 1,
            tool: TOOL.to_string(),
            engine_build: Some(crate::BUILD.into()),
            state: "done".into(),
            started: iso_ms(started),
            finished: iso_ms(finished),
            duration_secs: (finished - started) as f64 / 1000.0,
            method: "winpmem".into(),
            format: format.as_str().into(),
            target: target.display().to_string(),
            ram_bytes: total,
            image_bytes: size,
            unreadable_bytes: 0,
            ranges: Vec::new(),
            hashes,
            live,
            helper: Some(helper),
            warnings,
            report_file: None,
            seal: None,
        };
        report.save(&target)?;
        on(Event::Phase {
            phase: "done".into(),
            label: "Memory acquired".into(),
        });
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashSet;

    /// The report or log of another acquisition under the same base name is never overwritten.
    #[test]
    fn side_files_of_another_acquisition_are_refused() {
        let d = tempfile::tempdir().expect("tmp");
        let target = d.path().join("ram.raw");
        assert!(refuse_side_files(&target).is_ok());
        let json = d.path().join("ram.acquire.json");
        std::fs::write(&json, b"old").expect("write");
        let e = refuse_side_files(&target).expect_err("exists");
        assert!(e.to_string().contains("ram.acquire.json"), "{e}");
        assert!(MemoryReport::default().save(&target).is_err());
        assert_eq!(std::fs::read(&json).expect("read"), b"old");
    }

    #[test]
    fn iomem_ranges() {
        let t = "00000000-00000fff : Reserved\n00001000-0009ffff : System RAM\n000a0000-000fffff : Reserved\n00100000-bfffffff : System RAM\n  01000000-01ffffff : Kernel code\n100000000-23fffffff : System RAM\n";
        assert_eq!(
            parse_iomem(t),
            vec![
                (0x1000, 0x9ffff),
                (0x100000, 0xbfffffff),
                (0x1_0000_0000, 0x2_3fff_ffff)
            ]
        );
        let user = "00000000-00000000 : System RAM\n00000000-00000000 : System RAM\n";
        assert!(parse_iomem(user).iter().all(|&(s, e)| s == 0 && e == 0));
    }

    /// Synthetic ELF64 core: two RAM segments with physical addresses, one without (vmalloc).
    fn fake_kcore() -> Vec<u8> {
        let phnum = 3u16;
        let data_off = 64 + 56 * phnum as u64;
        let mut f = vec![0u8; 64];
        f[..4].copy_from_slice(b"\x7fELF");
        f[4] = 2;
        f[5] = 1;
        f[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
        f[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        f[0x38..0x3a].copy_from_slice(&phnum.to_le_bytes());
        let ph = |off: u64, vaddr: u64, paddr: u64, size: u64| {
            let mut p = vec![0u8; 56];
            p[0..4].copy_from_slice(&1u32.to_le_bytes());
            p[8..16].copy_from_slice(&off.to_le_bytes());
            p[16..24].copy_from_slice(&vaddr.to_le_bytes());
            p[24..32].copy_from_slice(&paddr.to_le_bytes());
            p[32..40].copy_from_slice(&size.to_le_bytes());
            p[40..48].copy_from_slice(&size.to_le_bytes());
            p
        };
        // vmalloc (no physical address), RAM 0x1000..0x3000, RAM 0x5000..0x6000
        let a = ph(data_off, 0xffff_c900_0000_0000, u64::MAX, 0x1000);
        let b = ph(data_off + 0x1000, 0xffff_8880_0000_1000, 0x1000, 0x2000);
        let c = ph(data_off + 0x3000, 0xffff_8880_0000_5000, 0x5000, 0x1000);
        f.extend(a);
        f.extend(b);
        f.extend(c);
        f.extend(vec![0xEE; 0x1000]);
        f.extend((0..0x2000u32).map(|i| (i % 251) as u8));
        f.extend(vec![0x55; 0x1000]);
        f
    }

    #[test]
    fn kcore_to_lime_and_raw() {
        let core = fake_kcore();
        let mut read = |o: u64, b: &mut [u8]| -> io::Result<()> {
            let s = core
                .get(o as usize..o as usize + b.len())
                .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
            b.copy_from_slice(s);
            Ok(())
        };
        let segs = parse_elf_loads(&mut read).expect("elf");
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[1].paddr, 0x1000);
        // RAM: 0x1000-0x2fff (whole), 0x4000-0x5fff (only 0x5000.. covered)
        let plan = plan_kcore(&[(0x1000, 0x2fff), (0x4000, 0x5fff)], &segs);
        let data_off = 64 + 56 * 3;
        assert_eq!(
            plan,
            vec![
                Chunk {
                    phys: 0x1000,
                    len: 0x2000,
                    offset: data_off + 0x1000
                },
                Chunk {
                    phys: 0x5000,
                    len: 0x1000,
                    offset: data_off + 0x3000
                },
            ]
        );
        let cancel = AtomicBool::new(false);
        let mut lime = Vec::new();
        let mut h = MultiHasher::new(HashSet::default());
        let st = write_image(
            &mut read,
            &plan,
            MemFormat::Lime,
            &mut lime,
            &mut h,
            &mut |_| {},
            &cancel,
        )
        .expect("lime");
        assert_eq!(st.written, 32 + 0x2000 + 32 + 0x1000);
        assert_eq!(le32(&lime, 0), LIME_MAGIC);
        assert_eq!(&lime[0..4], b"EMiL");
        assert_eq!(le32(&lime, 4), 1);
        assert_eq!(le64(&lime, 8), 0x1000);
        assert_eq!(le64(&lime, 16), 0x2fff);
        assert_eq!(lime[32 + 5], 5);
        let second = 32 + 0x2000;
        assert_eq!(le64(&lime, second + 8), 0x5000);
        assert_eq!(le64(&lime, second + 16), 0x5fff);
        assert_eq!(lime[second + 32], 0x55);
        let digest = h.finish();
        use sha2::{Digest, Sha256};
        assert_eq!(digest.sha256, crate::hash::hex(&Sha256::digest(&lime)));

        let mut raw = Vec::new();
        let mut h = MultiHasher::new(HashSet::default());
        write_image(
            &mut read,
            &plan,
            MemFormat::Raw,
            &mut raw,
            &mut h,
            &mut |_| {},
            &cancel,
        )
        .expect("raw");
        assert_eq!(raw.len(), 0x6000);
        assert!(raw[..0x1000].iter().all(|b| *b == 0));
        assert_eq!(raw[0x1000 + 7], 7);
        assert!(raw[0x3000..0x5000].iter().all(|b| *b == 0));
        assert_eq!(raw[0x5000], 0x55);
    }

    #[test]
    fn unreadable_pages_become_zeros() {
        let plan = [Chunk {
            phys: 0,
            len: 3 * PAGE as u64,
            offset: 0,
        }];
        let mut read = |o: u64, b: &mut [u8]| -> io::Result<()> {
            if b.len() > PAGE || o == PAGE as u64 {
                return Err(io::Error::other("unreadable"));
            }
            b.fill(1);
            Ok(())
        };
        let mut out = Vec::new();
        let mut h = MultiHasher::new(HashSet::default());
        let st = write_image(
            &mut read,
            &plan,
            MemFormat::Raw,
            &mut out,
            &mut h,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .expect("raw");
        assert_eq!(st.unreadable, PAGE as u64);
        assert_eq!(out[0], 1);
        assert_eq!(out[PAGE], 0);
        assert_eq!(out[2 * PAGE], 1);
        let cancelled = write_image(
            &mut read,
            &plan,
            MemFormat::Raw,
            &mut Vec::new(),
            &mut MultiHasher::new(HashSet::default()),
            &mut |_| {},
            &AtomicBool::new(true),
        );
        assert!(matches!(cancelled, Err(AcquireError::Cancelled)));
    }

    #[test]
    fn pn_xnum_and_garbage() {
        let mut read_bad = |_: u64, b: &mut [u8]| -> io::Result<()> {
            b.fill(0);
            Ok(())
        };
        assert!(parse_elf_loads(&mut read_bad).is_err());
        // PN_XNUM: count in the first section header (sh_info).
        let mut f = [0u8; 64 + 64 + 56];
        f[..4].copy_from_slice(b"\x7fELF");
        f[4] = 2;
        f[5] = 1;
        f[0x20..0x28].copy_from_slice(&128u64.to_le_bytes());
        f[0x28..0x30].copy_from_slice(&64u64.to_le_bytes());
        f[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        f[0x38..0x3a].copy_from_slice(&0xffffu16.to_le_bytes());
        f[64 + 0x2c..64 + 0x30].copy_from_slice(&1u32.to_le_bytes());
        f[128..132].copy_from_slice(&1u32.to_le_bytes());
        f[128 + 24..128 + 32].copy_from_slice(&0x1000u64.to_le_bytes());
        let mut read = |o: u64, b: &mut [u8]| -> io::Result<()> {
            b.copy_from_slice(
                f.get(o as usize..o as usize + b.len())
                    .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?,
            );
            Ok(())
        };
        let s = parse_elf_loads(&mut read).expect("xnum");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].paddr, 0x1000);
        assert_eq!(
            memory_target(Path::new("/x/ram"), MemFormat::Lime),
            PathBuf::from("/x/ram.lime")
        );
        assert_eq!(MemFormat::parse("RAW"), Some(MemFormat::Raw));
    }
}
