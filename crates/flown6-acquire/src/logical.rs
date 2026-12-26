//! Logical acquisition of selected files and folders into an AFF4-L container (ADR 0061).
//!
//! AFF4-L (AFF4 Logical Image Standard) is a zip (Zip64): one member per file, stored
//! uncompressed (directly readable, also with ordinary zip tools), and `information.turtle` with
//! one `aff4:FileImage` per file: original path, size, timestamps and hashes. Plus
//! case data, the source(s) and the selection. Next to it are the acquisition report
//! (`<target>.acquire.json`/`.txt`) and a hash list of all files (`<target>.files.csv`).
//!
//! The overall hash of a logical acquisition is – as for folders in Processing – the SHA-256
//! over the sorted lines `path sha256`. Verification reads the finished container with
//! the reader from `flown6-image` and compares every file.
//!
//! Working files are created only in the target folder, never in the system's temp folder: that may be on the
//! acquired disk.

use crate::aff4::lit;
use crate::browse::{Browser, FileMeta, Mode};
use crate::hash::{Digests, HashSet, MultiHasher};
use crate::job::{Event, log, phase};
use crate::live::{LiveInfo, Snapshot};
use crate::report::{LogicalInfo, Report, Target, Verification};
use crate::util::{Pace, iso, now_secs, uuid};
use crate::{AcquireError, Metadata, Result};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use zip::write::SimpleFileOptions;

/// At most this many skipped entries appear in the report.
const MAX_SKIPPED: usize = 10_000;

/// A source with its selection.
#[derive(Debug, Clone, Default)]
pub struct Part {
    /// Device (volume, partition, compound volume), image or folder.
    pub source: PathBuf,
    /// Mount point if the volume is mounted (fallback if not readable raw).
    pub mount: Option<PathBuf>,
    /// Selected files and folders relative to the root; `""` = everything.
    pub paths: Vec<String>,
    /// Force the read mode.
    pub mode: Option<Mode>,
}

/// Container format of a logical acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Container {
    /// AFF4-L (default).
    #[default]
    Aff4l,
    /// Ordinary zip (uncompressed) with hash list `$FLOW/files.csv` inside: readable by any
    /// tool, but without timestamps except the modification time (DOS format).
    Zip,
}

impl Container {
    pub fn parse(s: &str) -> Option<Container> {
        match s.to_ascii_lowercase().as_str() {
            "aff4l" | "aff4-l" | "aff4" => Some(Container::Aff4l),
            "zip" => Some(Container::Zip),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Container::Aff4l => "aff4l",
            Container::Zip => "zip",
        }
    }
}

/// Hash list in the zip container.
pub const ZIP_FILE_LIST: &str = "$FLOW/files.csv";

/// Members an AFF4 volume needs itself. An acquired file with this path (e.g.
/// `version.txt` in the root of the selection) gets the prefix [`RESERVED_PREFIX`] in the container.
const AFF4_RESERVED: [&str; 3] = ["version.txt", "information.turtle", "container.description"];
/// `$FLOW-file/` (percent-encoded).
const RESERVED_PREFIX: &str = "%24FLOW-file/";

/// From this size on, sparse files (less than half allocated, e.g. VM disks)
/// are written as a compressed `aff4:ImageStream` instead of an uncompressed member.
const SPARSE_MIN: u64 = 16 << 20;
const STREAM_CHUNK: usize = 32 * 1024;
const STREAM_PER_BEVY: u64 = 2048;

#[derive(Debug, Clone)]
pub struct LogicalOptions {
    pub container: Container,
    pub parts: Vec<Part>,
    /// Target without or with extension `.aff4`.
    pub target: PathBuf,
    pub hashes: HashSet,
    pub verify: bool,
    pub metadata: Metadata,
    /// Windows: read from a shadow copy (consistent state of a running volume).
    pub snapshot: bool,
    pub keys: flown6_image::crypt::Keys,
    /// Folders and files with all versions (deleted, shadow copies, earlier states; ADR
    /// 0064). `false`: only the current state, individually selected versions nevertheless.
    pub versions: bool,
}

impl LogicalOptions {
    pub fn new(parts: Vec<Part>, target: PathBuf) -> LogicalOptions {
        LogicalOptions {
            container: Container::Aff4l,
            parts,
            target,
            hashes: HashSet::default(),
            verify: true,
            metadata: Metadata::default(),
            snapshot: false,
            keys: Default::default(),
            versions: true,
        }
    }
}

/// Target file (`fall` → `fall.aff4` or `fall.zip`).
pub fn target_file(target: &Path) -> PathBuf {
    crate::aff4::target_file(target)
}

/// Existing files a logical acquisition to `target` would write: the container and the files
/// next to it under the same base name (see [`crate::job::target_conflicts`]).
pub fn target_conflicts(target: &Path, c: Container) -> Vec<PathBuf> {
    let first = target_for(target, c);
    let mut out: Vec<PathBuf> = first.exists().then(|| first.clone()).into_iter().collect();
    out.extend(crate::job::side_conflicts(&first.with_extension("")));
    out
}

fn target_for(target: &Path, c: Container) -> PathBuf {
    match c {
        Container::Aff4l => target_file(target),
        Container::Zip => match target.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("zip") => target.to_path_buf(),
            _ => {
                let mut s = target.as_os_str().to_os_string();
                s.push(".zip");
                PathBuf::from(s)
            }
        },
    }
}

/// Is `p` a device of this computer (not an image, not a folder)?
pub fn is_device(p: &Path) -> bool {
    if crate::source::is_device_path(p) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if let Ok(m) = std::fs::metadata(p) {
            let t = m.file_type();
            return t.is_block_device() || t.is_char_device();
        }
    }
    false
}

/// Does the system run on a disk of `source`?
pub fn on_system_disk(source: &Path) -> bool {
    let root = if cfg!(windows) {
        std::env::var("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(r"C:\Windows"))
    } else {
        PathBuf::from("/")
    };
    let sys = crate::live::backing_disks(&root);
    let src = crate::live::backing_disks(source);
    src.iter().any(|d| sys.contains(d))
}

/// Canonical path also for folders not created yet: the nearest existing parent
/// folder is resolved, the rest appended.
fn canon_lenient(p: &Path) -> Option<PathBuf> {
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return Some(out);
        }
        rest.push(cur.file_name()?.to_os_string());
        cur = cur.parent()?.to_path_buf();
    }
}

/// Percent encoding for zip member names and URNs: everything except `A-Za-z0-9._~-` and `/`.
pub fn encode_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || b"._~-/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn zip_time(secs: Option<i64>) -> Option<zip::DateTime> {
    let (y, mo, d, h, mi, s) = crate::util::utc(secs?);
    zip::DateTime::from_date_and_time(
        u16::try_from(y).ok()?,
        mo as u8,
        d as u8,
        h as u8,
        mi as u8,
        s as u8,
    )
    .ok()
}

/// One name per source if several end up in one container (`C`, `Daten`, `sdb1`).
fn part_names(parts: &[(Arc<Browser>, &Part)]) -> Vec<String> {
    let only: Vec<&Part> = parts.iter().map(|(_, p)| *p).collect();
    part_names_for(&only)
}

/// Prefix per source if several end up in one container or one preview.
pub(crate) fn part_names_for(parts: &[&Part]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for p in parts {
        let raw = p
            .mount
            .as_ref()
            .and_then(|m| {
                let s = m.display().to_string();
                let s = s.trim_end_matches(['\\', '/']).to_string();
                (s.len() == 2 && s.ends_with(':')).then(|| s[..1].to_string())
            })
            .or_else(|| {
                p.source
                    .file_name()
                    .map(|n| n.to_string_lossy().trim_end_matches(':').to_string())
            })
            .unwrap_or_else(|| "volume".into());
        let mut base: String = raw
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if base.is_empty() {
            base = "volume".into();
        }
        let mut name = base.clone();
        let mut i = 2;
        while names.contains(&name) {
            name = format!("{base}-{i}");
            i += 1;
        }
        names.push(name);
    }
    names
}

/// An acquired file or empty folder (`meta.dir`).
struct Done {
    /// Path in the container; an empty folder ends in `/` (as in the hash list).
    path: String,
    meta: FileMeta,
    size: u64,
    digests: Digests,
    urn: String,
    /// Stored as a compressed `aff4:ImageStream` (sparse file).
    stream: bool,
    /// Original path (raw bytes) if the stored one is escaped or renamed (see [`stored_path`]).
    orig: Option<Vec<u8>>,
}

impl Done {
    /// Path without the `/` of a folder.
    fn name(&self) -> &str {
        self.path.strip_suffix('/').unwrap_or(&self.path)
    }
}

/// Path under which a file is stored, and its original raw bytes if they differ.
///
/// Files read via the operating system come escaped from the walk ([`crate::browse::escape_name`]:
/// `\` → `%5C`, `%` → `%25` and invalid UTF-8 bytes → `%XX`, only in such names) with their raw
/// path. Paths read raw from a file system are UTF-8 already; a `\` in a name (ext4, HFS+) is
/// escaped the same way, because readers of zip and AFF4-L treat it as a separator.
fn stored_path(meta: &FileMeta) -> (String, Option<Vec<u8>>) {
    if let Some(raw) = &meta.raw_path {
        return (meta.path.clone(), Some(raw.clone()));
    }
    // A real file or folder `[deleted]`, written `[[deleted]]` by the reader of the file system.
    let source = flown6_image::versions::source_path(&meta.path).map(String::into_bytes);
    if !meta.path.contains('\\') {
        return (meta.path.clone(), source);
    }
    let esc: Vec<String> = meta
        .path
        .split('/')
        .map(|seg| {
            if seg.contains('\\') {
                crate::browse::escape_name(std::ffi::OsStr::new(seg)).0
            } else {
                seg.to_string()
            }
        })
        .collect();
    let path = meta.path.as_bytes().to_vec();
    (esc.join("/"), Some(source.unwrap_or(path)))
}

/// Report line for a file stored under an escaped or changed name: the original name visibly marked.
fn escaped_line(stored: &str, raw: &[u8]) -> String {
    format!(
        "{stored}  <- ORIGINAL NAME \"{}\" (bytes hex {})",
        String::from_utf8_lossy(raw),
        crate::hash::hex(raw)
    )
}

/// Writes a file as `aff4:ImageStream`: chunks of 32 KiB, snappy (raw if not
/// smaller), every 2048 chunks one bevy `<name>/NNNNNNNN` with index `<name>/NNNNNNNN.index`
/// (u64 offset + u32 length per chunk) – like the disk writer, just per file.
struct StreamSink {
    name: String,
    bevy: u64,
    in_bevy: u64,
    off: u64,
    index: Vec<u8>,
    pending: Vec<u8>,
    open: bool,
}

impl StreamSink {
    fn new(name: &str) -> StreamSink {
        StreamSink {
            name: name.to_string(),
            bevy: 0,
            in_bevy: 0,
            off: 0,
            index: Vec::new(),
            pending: Vec::new(),
            open: false,
        }
    }

    fn opts() -> SimpleFileOptions {
        SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .large_file(true)
    }

    fn chunk<W: Write + io::Seek>(
        &mut self,
        zip: &mut zip::ZipWriter<W>,
        c: &[u8],
    ) -> io::Result<()> {
        if !self.open {
            zip.start_file(format!("{}/{:08}", self.name, self.bevy), Self::opts())
                .map_err(io::Error::other)?;
            self.open = true;
            self.off = 0;
            self.index.clear();
        }
        let data = crate::aff4::encode(c, crate::Compression::Snappy, STREAM_CHUNK);
        zip.write_all(&data)?;
        self.index.extend_from_slice(&self.off.to_le_bytes());
        self.index
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.off += data.len() as u64;
        self.in_bevy += 1;
        if self.in_bevy == STREAM_PER_BEVY {
            self.close_bevy(zip)?;
        }
        Ok(())
    }

    fn close_bevy<W: Write + io::Seek>(&mut self, zip: &mut zip::ZipWriter<W>) -> io::Result<()> {
        if !self.open {
            return Ok(());
        }
        zip.start_file(
            format!("{}/{:08}.index", self.name, self.bevy),
            Self::opts(),
        )
        .map_err(io::Error::other)?;
        zip.write_all(&self.index)?;
        self.open = false;
        self.bevy += 1;
        self.in_bevy = 0;
        Ok(())
    }

    fn write<W: Write + io::Seek>(
        &mut self,
        zip: &mut zip::ZipWriter<W>,
        mut data: &[u8],
    ) -> io::Result<()> {
        if !self.pending.is_empty() {
            let need = STREAM_CHUNK - self.pending.len();
            let take = need.min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.pending.len() == STREAM_CHUNK {
                let p = std::mem::take(&mut self.pending);
                self.chunk(zip, &p)?;
            }
        }
        while data.len() >= STREAM_CHUNK {
            self.chunk(zip, &data[..STREAM_CHUNK])?;
            data = &data[STREAM_CHUNK..];
        }
        self.pending.extend_from_slice(data);
        Ok(())
    }

    fn finish<W: Write + io::Seek>(&mut self, zip: &mut zip::ZipWriter<W>) -> io::Result<()> {
        if !self.pending.is_empty() {
            let p = std::mem::take(&mut self.pending);
            self.chunk(zip, &p)?;
        }
        self.close_bevy(zip)
    }
}

/// Acquires the selection. `open` returns the browser per source (the UI keeps already
/// opened ones); with `snapshot` a shadow copy is opened instead.
pub fn acquire_logical(
    o: &LogicalOptions,
    open: &mut dyn FnMut(&Part) -> io::Result<Arc<Browser>>,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<Report> {
    if o.parts.is_empty() || o.parts.iter().all(|p| p.paths.is_empty()) {
        return Err(AcquireError::Input("No files or folders selected".into()));
    }
    // Absolute paths in the report (see `job::acquire`).
    let mut abs = o.clone();
    abs.target = crate::util::absolute(&o.target);
    for p in &mut abs.parts {
        p.source = crate::util::absolute(&p.source);
    }
    let o = &abs;
    let started = now_secs();
    let first = target_for(&o.target, o.container);
    let dir = first
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if first.exists() {
        return Err(AcquireError::Input(format!(
            "{} already exists – images are never overwritten; choose another target",
            first.display()
        )));
    }
    // Report, hash list and error log of another image with the same base name are never
    // overwritten either (`A1.aff4` next to `A1.E01` would share `A1.acquire.json`).
    let side = target_conflicts(&o.target, o.container);
    if !side.is_empty() {
        return Err(crate::job::conflict_error(&side));
    }
    // Target never on a disk that is acquired raw; for folders a note (the
    // container then occupies free space of the acquired volume, where deleted data may
    // reside).
    let mut same_disk = Vec::new();
    for p in &o.parts {
        if let Some(msg) = crate::live::target_on_source(&dir, &p.source) {
            if is_device(&p.source) {
                return Err(AcquireError::Input(msg));
            }
            if p.source.is_dir() {
                same_disk.push(format!(
                    "The target is on the same disk as the acquired folder {}; the container occupies free space in which deleted data may reside.",
                    p.source.display()
                ));
            }
        }
        if p.source.is_dir()
            && let (Some(a), Ok(b)) = (canon_lenient(&dir), std::fs::canonicalize(&p.source))
            && a.starts_with(&b)
        {
            return Err(AcquireError::Input(format!(
                "The destination {} is inside the acquired folder {}",
                dir.display(),
                p.source.display()
            )));
        }
    }

    // Create only after the check: otherwise the folder would be created on the source.
    std::fs::create_dir_all(&dir).map_err(|e| AcquireError::Write {
        path: dir.clone(),
        source: e,
    })?;
    phase(on, "open", "Opening the sources");
    let mut snapshots: Vec<Snapshot> = Vec::new();
    // Notes of the sources, for the log and the report.
    let mut notes: Vec<String> = Vec::new();
    let mut opened: Vec<(Arc<Browser>, &Part)> = Vec::new();
    for p in o.parts.iter().filter(|p| !p.paths.is_empty()) {
        let b = if o.snapshot && is_device(&p.source) {
            log(
                on,
                format!("Creating a shadow copy of {} …", p.source.display()),
            );
            let s = Snapshot::create(&p.source)
                .map_err(|e| AcquireError::Input(format!("Shadow copy: {e}")))?;
            log(on, format!("Shadow copy: {}", s.device.display()));
            let b = Browser::open(&s.device, None, Some(Mode::Raw), &o.keys)
                .map_err(|e| AcquireError::Input(format!("Shadow copy not readable: {e}")))?;
            snapshots.push(s);
            Arc::new(b)
        } else {
            open(p).map_err(|e| AcquireError::Input(format!("{}: {e}", p.source.display())))?
        };
        for w in &b.warnings {
            let w = format!("{}: {w}", p.source.display());
            log(on, w.clone());
            notes.push(w);
        }
        opened.push((b, p));
    }
    let names = part_names(&opened);
    let multi = opened.len() > 1;

    // File list.
    let mut skipped: Vec<String> = Vec::new();
    let mut work: Vec<(usize, FileMeta)> = Vec::new();
    for (i, (b, p)) in opened.iter().enumerate() {
        // Versions from existing shadow copies: read first (waits if the view is
        // currently reading them in the background).
        if o.versions && !b.snapshots().is_empty() && !b.snapshot_status().loaded {
            log(
                on,
                format!(
                    "{}: reading {} shadow copies …",
                    p.source.display(),
                    b.snapshots().len()
                ),
            );
            b.load_snapshots();
            let st = b.snapshot_status();
            log(
                on,
                format!(
                    "{}: {} versions from shadow copies",
                    p.source.display(),
                    st.versions
                ),
            );
            for e in st.errors {
                let w = format!("{}: {e}", p.source.display());
                log(on, w.clone());
                notes.push(w);
            }
        }
        let mut sk = Vec::new();
        for f in b.collect_with(&p.paths, &mut sk, o.versions) {
            work.push((i, f));
        }
        skipped.extend(
            sk.into_iter()
                .map(|s| format!("{}: {s}", p.source.display())),
        );
    }
    let total: u64 = work.iter().map(|(_, f)| f.size).sum();
    log(
        on,
        match work.iter().filter(|(_, f)| f.dir).count() {
            0 => format!("{} files, {} bytes selected", work.len(), total),
            n => format!(
                "{} files, {} bytes and {n} empty folders selected",
                work.len() - n,
                total
            ),
        },
    );
    // Selected paths that do not exist on the source: named, never dropped silently.
    let not_found: Vec<String> = skipped
        .iter()
        .filter(|s| s.ends_with(crate::browse::NOT_FOUND))
        .cloned()
        .collect();
    for nf in &not_found {
        log(on, format!("Selection not found: {nf}"));
    }
    if work.is_empty() {
        return Err(AcquireError::Input(if not_found.is_empty() {
            "The selection contains no files".into()
        } else {
            format!(
                "The selection contains no files; not found on the source: {}",
                not_found.join("; ")
            )
        }));
    }

    // Source for the report: the first one.
    let (b0, p0) = &opened[0];
    let mut src_info = crate::source::open_source(&b0.source)
        .map(|s| s.info().clone())
        .unwrap_or_else(|_| crate::source::SourceInfo {
            path: p0.source.display().to_string(),
            kind: if p0.source.is_dir() { "folder" } else { "file" }.into(),
            // A folder has no size of its own: the selected bytes.
            size: total,
            ..Default::default()
        });
    src_info.path = p0.source.display().to_string();
    let live_parts: Vec<&Part> = opened
        .iter()
        .map(|(_, p)| *p)
        .filter(|p| is_device(&p.source) || p.source.is_dir())
        .collect();
    let live = (!live_parts.is_empty()).then(|| {
        let (mut mounted, mut unknown) = (Vec::new(), false);
        for p in &live_parts {
            if let Some(m) = &p.mount {
                mounted.push(m.display().to_string());
            } else if p.source.is_dir() {
                // A folder of this computer is in use like a mounted volume.
                mounted.push(p.source.display().to_string());
            } else {
                match crate::live::mounts_of(&p.source) {
                    Some(m) => mounted.extend(m),
                    None => unknown = true,
                }
            }
        }
        let mut l = LiveInfo::collect(
            live_parts.iter().any(|p| on_system_disk(&p.source)),
            mounted,
            snapshots.first().map(|s| s.device.display().to_string()),
        );
        l.mounted_unknown = unknown;
        l
    });
    let mut report = Report {
        version: 1,
        tool: crate::TOOL.into(),
        engine_build: Some(crate::BUILD.into()),
        state: "running".into(),
        started: iso(started),
        source: src_info,
        source_size: total,
        media_size: total,
        metadata: o.metadata.clone(),
        target: Target {
            format: o.container.as_str().into(),
            compression: "none".into(),
            ..Target::default()
        },
        live,
        host: Some(crate::report::HostInfo::collect()),
        ..Report::default()
    };
    report.repair.mode = "logical".into();
    report.warnings.extend(same_disk);
    report.warnings.append(&mut notes);
    if opened.iter().any(|(b, _)| b.mode == Mode::Host) {
        report.warnings.push(HOST_LIMITS.into());
    }

    // Write.
    phase(on, "acquire", "Acquiring files");
    let salt = first.display().to_string();
    let vol = format!("aff4://{}", uuid(&salt));
    let case = format!("aff4://{}", uuid(&salt));
    let f = File::options()
        .write(true)
        .create_new(true)
        .open(&first)
        .map_err(|e| AcquireError::Write {
            path: first.clone(),
            source: e,
        })?;
    let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, f));
    let fail = |zip: zip::ZipWriter<BufWriter<File>>, e: AcquireError| -> AcquireError {
        drop(zip);
        let _ = std::fs::remove_file(&first);
        e
    };
    let werr = |e: zip::result::ZipError| AcquireError::Write {
        path: first.clone(),
        source: io::Error::other(e),
    };
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    if o.container == Container::Aff4l
        && let Err(e) = zip.set_comment(vol.clone()).map_err(werr)
    {
        return Err(fail(zip, e));
    }
    if o.container == Container::Aff4l
        && let Err(e) = zip
            .start_file("version.txt", stored)
            .map_err(werr)
            .and_then(|_| {
                zip.write_all(format!("major=1\nminor=1\ntool={}\n", crate::TOOL).as_bytes())
                    .map_err(|e| AcquireError::Write {
                        path: first.clone(),
                        source: e,
                    })
            })
    {
        return Err(fail(zip, e));
    }

    let mut done: Vec<Done> = Vec::with_capacity(work.len());
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0u64;
    let mut pace = Pace::new();
    let mut changed = 0u64;
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut escaped: Vec<String> = Vec::new();
    // Files read from damaged parts of a source image.
    let mut damaged: Vec<String> = Vec::new();
    let (mut damaged_total, mut zeroed) = (0u64, 0u64);
    for (i, meta) in &work {
        if cancel.load(Ordering::Relaxed) {
            return Err(fail(zip, AcquireError::Cancelled));
        }
        let (b, _) = &opened[*i];
        let (rel, mut orig) = stored_path(meta);
        let mut in_container = if multi {
            format!("{}/{}", names[*i], rel)
        } else {
            rel
        };
        // An escaped name may coincide with a literal one (`a%5Cb` next to `a\b`): the later
        // one gets a suffix, its original path is recorded.
        if used.contains(&in_container) {
            let base = in_container.clone();
            let mut k = 2;
            while used.contains(&format!("{base}~{k}")) {
                k += 1;
            }
            in_container = format!("{base}~{k}");
            orig.get_or_insert_with(|| meta.path.as_bytes().to_vec());
        }
        if meta.dir {
            // A folder is no data: in a zip an ordinary directory entry, in AFF4-L only described
            // in the turtle (`aff4:Folder`). In the hash list it has the hash of zero bytes.
            if o.container == Container::Zip {
                let mut opts = stored;
                if let Some(t) = zip_time(meta.mtime) {
                    opts = opts.last_modified_time(t);
                }
                if let Err(e) = zip.add_directory(format!("{in_container}/"), opts) {
                    return Err(fail(zip, werr(e)));
                }
            }
            if let Some(raw) = &orig {
                let l = escaped_line(&in_container, raw);
                log(on, format!("Name escaped: {l}"));
                escaped.push(l);
            }
            used.insert(in_container.clone());
            let name = if AFF4_RESERVED.contains(&in_container.as_str()) {
                format!("{RESERVED_PREFIX}{}", encode_path(&in_container))
            } else {
                encode_path(&in_container)
            };
            done.push(Done {
                urn: format!("{vol}/{name}"),
                path: format!("{in_container}/"),
                meta: meta.clone(),
                size: 0,
                digests: MultiHasher::new(o.hashes).finish(),
                stream: false,
                orig,
            });
            continue;
        }
        // Which damaged parts of the image this file comes from (also its metadata).
        let (r, mut damage) = flown6_image::damage::track(|| b.open_meta(meta));
        let mut r = match r {
            Ok(r) => r,
            Err(e) => {
                skipped.push(format!("{in_container}: {e}"));
                pos += meta.size;
                continue;
            }
        };
        let name = match o.container {
            // Members the container itself needs keep their name; an acquired
            // file of the same name gives way (its path is in `aff4:originalFileName`).
            Container::Aff4l if AFF4_RESERVED.contains(&in_container.as_str()) => {
                format!("{RESERVED_PREFIX}{}", encode_path(&in_container))
            }
            Container::Aff4l => encode_path(&in_container),
            Container::Zip if in_container == ZIP_FILE_LIST => {
                skipped.push(format!(
                    "{in_container}: the name is reserved for the hash list in the zip container (acquire as AFF4-L)"
                ));
                pos += meta.size;
                continue;
            }
            Container::Zip => in_container.clone(),
        };
        let sparse = o.container == Container::Aff4l
            && meta.size >= SPARSE_MIN
            && meta.allocated.is_some_and(|a| a < meta.size / 2);
        let mut sink = sparse.then(|| StreamSink::new(&name));
        if sink.is_none() {
            let mut opts = stored.large_file(meta.size >= (1 << 31));
            if let Some(t) = zip_time(meta.mtime) {
                opts = opts.last_modified_time(t);
            }
            match zip.start_file(name.as_str(), opts) {
                Ok(()) => {}
                // A duplicate name (detected before writing) costs only this file,
                // not the whole acquisition.
                Err(zip::result::ZipError::InvalidArchive(m))
                    if m.starts_with("Duplicate filename") =>
                {
                    skipped.push(format!(
                        "{in_container}: name already taken in the container"
                    ));
                    pos += meta.size;
                    continue;
                }
                Err(e) => return Err(fail(zip, werr(e))),
            }
        }
        let mut h = MultiHasher::new(o.hashes);
        let mut n = 0u64;
        let mut read_err = None;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(fail(zip, AcquireError::Cancelled));
            }
            let (got, d) = flown6_image::damage::track(|| r.read(&mut buf));
            add_damage(&mut damage, d);
            let k = match got {
                Ok(0) => break,
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    read_err = Some(e);
                    break;
                }
            };
            // A file that grows during the acquisition is only written up to the limit for
            // non-Zip64 members if it was announced as small.
            if sink.is_none() && meta.size < (1 << 31) && n + k as u64 >= u64::from(u32::MAX) {
                read_err = Some(io::Error::other(
                    "File grew beyond 4 GiB during the acquisition",
                ));
                break;
            }
            h.update(&buf[..k]);
            let w = match sink.as_mut() {
                Some(st) => st.write(&mut zip, &buf[..k]),
                None => zip.write_all(&buf[..k]),
            };
            if let Err(e) = w {
                return Err(fail(
                    zip,
                    AcquireError::Write {
                        path: first.clone(),
                        source: e,
                    },
                ));
            }
            n += k as u64;
            if let Some(rate) = pace.due(pos + n, false) {
                on(Event::Progress {
                    phase: "acquire".into(),
                    done: (pos + n).min(total),
                    total,
                    bad_bytes: 0,
                    level: 0,
                    rate,
                });
            }
        }
        drop(r);
        if read_err.is_none()
            && let Some(st) = sink.as_mut()
            && let Err(e) = st.finish(&mut zip)
        {
            return Err(fail(
                zip,
                AcquireError::Write {
                    path: first.clone(),
                    source: e,
                },
            ));
        }
        if let Some(e) = read_err {
            // With a stream, already completed bevies remain as unused members;
            // without an entry in the turtle they belong to no file.
            if sink.as_ref().is_none_or(|st| st.open)
                && let Err(e) = zip.abort_file().map_err(werr)
            {
                return Err(fail(zip, e));
            }
            skipped.push(format!("{in_container}: {e}"));
            log(on, format!("Not acquired: {in_container}: {e}"));
            pos += meta.size;
            continue;
        }
        if n != meta.size {
            changed += 1;
            if changed <= 100 {
                log(
                    on,
                    format!(
                        "Size changed during the acquisition: {in_container} ({} → {n} bytes)",
                        meta.size
                    ),
                );
            }
        }
        pos += meta.size;
        if let Some(raw) = &orig {
            let l = escaped_line(&in_container, raw);
            log(on, format!("Name escaped: {l}"));
            escaped.push(l);
        }
        if !damage.is_empty() {
            damaged_total += 1;
            zeroed = zeroed.saturating_add(damage.zeroed_bytes.min(n));
            let l = format!("{in_container}: {}", damage.message());
            if damaged.len() < MAX_SKIPPED {
                log(on, l.clone());
                damaged.push(l);
            }
        }
        used.insert(in_container.clone());
        done.push(Done {
            urn: format!("{vol}/{name}"),
            path: in_container,
            meta: meta.clone(),
            size: n,
            digests: h.finish(),
            stream: sparse,
            orig,
        });
    }
    if let Some(rate) = pace.due(total, true) {
        on(Event::Progress {
            phase: "acquire".into(),
            done: total,
            total,
            bad_bytes: 0,
            level: 0,
            rate,
        });
    }

    // Metadata.
    phase(on, "finish", "Finishing the container");
    let finished = now_secs();
    // The overall hash is defined over the lines sorted by path (recomputable from the hash
    // list): several parts, reserved and escaped names can leave the acquisition order unsorted.
    done.sort_by(|a, b| a.path.cmp(&b.path));
    let mut list_hasher = sha2_list();
    for d in &done {
        list_hasher.line(&d.path, &d.digests.sha256);
    }
    let list_hash = list_hasher.finish();
    let folders = done.iter().filter(|d| d.meta.dir).count();
    let files = done.len() - folders;
    let sources: Vec<String> = opened
        .iter()
        .enumerate()
        .map(|(i, (b, p))| {
            format!(
                "<{vol}/source/{i}>\n    a flown6:LogicalSource ;\n    flown6:device {} ;\n    flown6:name {} ;\n    flown6:filesystem {} ;\n    flown6:readMode {} ;\n{}{}    aff4:stored <{vol}> .\n",
                lit(&p.source.display().to_string()),
                lit(if multi { &names[i] } else { "" }),
                lit(&b.kind),
                lit(match b.mode {
                    Mode::Raw => "raw",
                    Mode::Host => "host",
                }),
                p.mount
                    .as_ref()
                    .map(|m| format!("    flown6:mountPoint {} ;\n", lit(&m.display().to_string())))
                    .unwrap_or_default(),
                p.paths
                    .iter()
                    .map(|s| format!("    flown6:selected {} ;\n", lit(if s.is_empty() { "/" } else { s })))
                    .collect::<String>(),
            )
        })
        .collect();
    let m = &o.metadata;
    let mut head = format!(
        "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
@prefix aff4: <http://aff4.org/Schema#> .\n\
@prefix flown6: <https://flow-n6.github.io/ns/flow#> .\n\n\
<{vol}>\n    a aff4:ZipVolume ;\n    aff4:creationTime \"{created}\"^^xsd:dateTime ;\n    aff4:startTime \"{created}\"^^xsd:dateTime ;\n    aff4:endTime \"{ended}\"^^xsd:dateTime ;\n    aff4:tool {tool} ;\n    flown6:fileCount \"{count}\"^^xsd:long ;\n    flown6:listHash {lh}^^aff4:SHA256 .\n\n\
<{case}>\n    a aff4:CaseDetails ;\n    aff4:caseNumber {cn} ;\n    aff4:evidenceNumber {en} ;\n    aff4:examiner {ex} ;\n    aff4:caseDescription {de} ;\n    aff4:caseNotes {no} ;\n    aff4:target <{vol}> ;\n    aff4:stored <{vol}> .\n\n",
        created = iso(started),
        ended = iso(finished),
        tool = lit(crate::TOOL),
        count = files,
        lh = lit(&list_hash),
        cn = lit(&m.case_number),
        en = lit(&m.evidence_number),
        ex = lit(&m.examiner),
        de = lit(&m.description),
        no = lit(&m.notes),
    );
    for s in &sources {
        head.push_str(s);
        head.push('\n');
    }
    let ttl_opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    let res = (|| -> io::Result<()> {
        if o.container == Container::Zip {
            zip.start_file(ZIP_FILE_LIST, ttl_opts)
                .map_err(io::Error::other)?;
            write_csv_to(&mut zip, &done)?;
            return Ok(());
        }
        zip.start_file("information.turtle", ttl_opts)
            .map_err(io::Error::other)?;
        zip.write_all(head.as_bytes())?;
        for d in &done {
            zip.write_all(file_turtle(d, &vol).as_bytes())?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        return Err(fail(
            zip,
            AcquireError::Write {
                path: first.clone(),
                source: e,
            },
        ));
    }
    let w = match zip.finish() {
        Ok(w) => w,
        Err(e) => {
            let _ = std::fs::remove_file(&first);
            return Err(werr(e));
        }
    };
    // Target full only now: a container without its end is not left behind either.
    let synced = w
        .into_inner()
        .map_err(|e| e.into_error())
        .and_then(|f| f.sync_all());
    if let Err(e) = synced {
        let _ = std::fs::remove_file(&first);
        return Err(AcquireError::Write {
            path: first.clone(),
            source: e,
        });
    }
    drop(snapshots);

    // Hash list.
    let base = first.with_extension("");
    let csv = {
        let mut s = base.as_os_str().to_os_string();
        s.push(".files.csv");
        PathBuf::from(s)
    };
    let listed = write_csv(&csv, &done);
    if let Err(e) = &listed {
        // Half a list would look like missing files on a later verification.
        let _ = std::fs::remove_file(&csv);
        let w = format!(
            "The hash list {} could not be written: {e}; the hashes of the files are in the container",
            csv.display()
        );
        log(on, w.clone());
        report.warnings.push(w);
    }

    report.target.files = vec![first.display().to_string()];
    report.target.stored_bytes = std::fs::metadata(&first).map(|m| m.len()).unwrap_or(0);
    report.hashes = Some(Digests {
        md5: None,
        sha1: None,
        sha256: list_hash.clone(),
    });
    let skipped_total = skipped.len() as u64;
    // Compact error log: one message per file not acquired (grouped).
    let mut probs = flown6_guard::problems::Collector::new();
    for sk in &skipped {
        let kind = if sk.to_lowercase().contains("permission denied")
            || sk.contains("Zugriff verweigert") // localized Windows error text
            || sk.contains("os error 13")
        {
            "permission"
        } else if sk.ends_with(crate::browse::NOT_FOUND) {
            "not-found"
        } else if sk.contains("(not followed)") || sk.contains("not acquired)") {
            // Symlink or special file: left out on purpose, not a read error.
            "skipped"
        } else {
            flown6_guard::problems::classify(sk)
        };
        probs.add(flown6_guard::problems::Problem::new(
            "acquire",
            kind,
            sk.clone(),
        ));
    }
    report.logical = Some(LogicalInfo {
        mode: {
            let raw = opened.iter().filter(|(b, _)| b.mode == Mode::Raw).count();
            if raw == opened.len() {
                "raw".into()
            } else if raw == 0 {
                "host".into()
            } else {
                "mixed".into()
            }
        },
        sources: opened
            .iter()
            .map(|(b, p)| {
                format!(
                    "{} – {}, {}",
                    p.source.display(),
                    match b.mode {
                        Mode::Raw => "raw",
                        Mode::Host => "via the operating system",
                    },
                    b.kind
                )
            })
            .collect(),
        filesystem: opened
            .iter()
            .map(|(b, _)| b.kind.clone())
            .collect::<Vec<_>>()
            .join(", "),
        selection: opened
            .iter()
            .flat_map(|(_, p)| {
                p.paths.iter().map(move |s| {
                    format!(
                        "{}: {}",
                        p.source.display(),
                        if s.is_empty() { "/" } else { s }
                    )
                })
            })
            .collect(),
        files: files as u64,
        streams: done.iter().filter(|d| d.meta.stream.is_some()).count() as u64,
        empty_folders: folders as u64,
        bytes: done.iter().map(|d| d.size).sum(),
        skipped: skipped.into_iter().take(MAX_SKIPPED).collect(),
        skipped_total,
        escaped_total: escaped.len() as u64,
        escaped: escaped.iter().take(MAX_SKIPPED).cloned().collect(),
        damaged_total,
        damaged,
        file_list: listed.is_ok().then(|| csv.display().to_string()),
    });
    report.warnings.push(
        "Overall hash = SHA-256 over the sorted lines \"path SHA-256\" of all acquired files; the hashes of every file are in the container and in the hash list.".into(),
    );
    for (b, p) in &opened {
        for w in b.late_warnings() {
            let w = format!("{}: {w}", p.source.display());
            log(on, w.clone());
            probs.add(flown6_guard::problems::Problem::new(
                "acquire",
                "source-damage",
                w.clone(),
            ));
            report.warnings.push(w);
        }
    }
    if damaged_total > 0 {
        // Like unreadable sectors of a disk image (`--strict`).
        report.repair.damaged_bytes = zeroed;
        report.warnings.push(format!(
            "{damaged_total} file(s) were read from damaged parts of the source image; their content is incomplete or altered (see \"Damaged files\")."
        ));
    }
    if changed > 0 {
        report.warnings.push(format!(
            "{changed} file(s) changed their size during the acquisition (running system)."
        ));
    }
    if !escaped.is_empty() {
        report.warnings.push(format!(
            "{} file name(s) contain a backslash or bytes that are not valid UTF-8, or are called [deleted] like FLOW's folder of deleted files (or collide with such a name); they are stored percent-escaped or as [[deleted]], the original name and its bytes are in the container metadata, the hash list and under \"Escaped names\".",
            escaped.len()
        ));
    }
    if !not_found.is_empty() {
        report.warnings.push(format!(
            "{} selected path(s) do not exist on the source and are missing from the container: {}",
            not_found.len(),
            not_found
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    if skipped_total > 0 {
        report.warnings.push(format!(
            "{skipped_total} file(s) or folder(s) could not be acquired (see \"Not acquired\")."
        ));
    }
    // Read via the operating system: the last-access time is kept where the system allows it
    // (Linux O_NOATIME, Windows SetFileTime −1); say where it may have changed.
    for (b, p) in &opened {
        if let Some((n, why)) = b.atime_unprotected() {
            report.warnings.push(format!(
                "{}: {n} file(s) read via the operating system without protection of the \
                 last-access time – the system may have updated it: {why}",
                p.source.display()
            ));
        }
    }

    // Verification.
    if o.verify {
        phase(on, "verify", "Verifying the container");
        let extra = usize::from(o.container == Container::Zip);
        // An error while verifying (container not readable) does not undo the
        // acquisition: it is recorded in the verification.
        report.verification = match verify_logical(&first, &done, extra, total, on, cancel) {
            Ok(v) => v,
            Err(AcquireError::Cancelled) => Verification {
                cancelled: true,
                notes: vec!["Verification cancelled".into()],
                ..Verification::default()
            },
            Err(e) => Verification {
                ok: Some(false),
                notes: vec![e.to_string()],
                ..Verification::default()
            },
        };
    }
    report.state = "done".into();
    if report.verification.ok == Some(false) {
        report.state = "failed".into();
        report.error = Some(format!(
            "Verification failed: {}",
            report.verification.notes.join("; ")
        ));
    }
    report.finished = iso(now_secs());
    report.duration_secs = (now_secs() - started) as f64;
    if let Some(e) = &report.error {
        probs.add(flown6_guard::problems::Problem::new(
            "acquire",
            "verify",
            e.clone(),
        ));
    }
    let errors = {
        let mut s = base.as_os_str().to_os_string();
        s.push(".errors.jsonl");
        PathBuf::from(s)
    };
    match probs.write(&errors) {
        Ok(_) => report.errors_file = Some(errors.display().to_string()),
        Err(e) => {
            log(
                on,
                format!("Error log {} not writable: {e}", errors.display()),
            );
        }
    }
    if let Err(e) = report.save(&base) {
        // No report path: the callers show this as an error (see `job::save_all`).
        report.report_file = None;
        let msg = format!("The report could not be written: {e}");
        log(on, msg.clone());
        report.warnings.push(msg);
    }
    phase(on, "done", "Done");
    Ok(report)
}

/// What reading via the operating system does not deliver, stated in the report.
#[cfg(windows)]
const HOST_LIMITS: &str = "Read via the operating system (mounted): extended attributes and the timestamps and attributes of folders that are not empty are not included in the container.";
#[cfg(not(windows))]
const HOST_LIMITS: &str = "Read via the operating system (mounted): alternate data streams, extended attributes and the timestamps and attributes of folders that are not empty are not included in the container.";

/// Adds the damage of a further read of the same file.
fn add_damage(all: &mut flown6_image::damage::FileDamage, d: flown6_image::damage::FileDamage) {
    if d.is_empty() {
        return;
    }
    let (mut zeroed, mut checksum) = (d.zeroed_bytes, d.checksum_bytes);
    for r in d.ranges {
        if all.ranges.contains(&r) {
            // Read again (metadata): count once.
            match r.kind {
                flown6_image::damage::DamageKind::Zeroed => zeroed = zeroed.saturating_sub(r.len),
                flown6_image::damage::DamageKind::Checksum => {
                    checksum = checksum.saturating_sub(r.len);
                }
            }
            continue;
        }
        // Consecutive reads of one damaged range: one entry.
        if let Some(l) = all.ranges.last_mut()
            && l.device == r.device
            && l.kind == r.kind
            && l.offset.saturating_add(l.len) == r.offset
        {
            l.len += r.len;
        } else if all.ranges.len() < flown6_image::damage::RANGES_PER_FILE {
            all.ranges.push(r);
        } else {
            all.more += 1;
        }
    }
    all.more += d.more;
    all.zeroed_bytes = all.zeroed_bytes.saturating_add(zeroed);
    all.checksum_bytes = all.checksum_bytes.saturating_add(checksum);
}

fn xsd_time(t: i64) -> String {
    format!("\"{}\"^^xsd:dateTime", iso(t))
}

fn file_turtle(d: &Done, vol: &str) -> String {
    let mut s = if d.meta.dir {
        format!(
            "<{}>\n    a aff4:Folder ;\n    aff4:originalFileName {}^^xsd:string ;\n",
            d.urn,
            lit(d.name())
        )
    } else if d.stream {
        format!(
            "<{}>\n    a aff4:FileImage, aff4:Image, aff4:ImageStream ;\n    aff4:originalFileName {}^^xsd:string ;\n    aff4:size \"{}\"^^xsd:long ;\n    aff4:chunkSize \"{STREAM_CHUNK}\"^^xsd:int ;\n    aff4:chunksInSegment \"{STREAM_PER_BEVY}\"^^xsd:int ;\n    aff4:compressionMethod <http://code.google.com/p/snappy/> ;\n",
            d.urn,
            lit(&d.path),
            d.size
        )
    } else {
        format!(
            "<{}>\n    a aff4:FileImage, aff4:Image, aff4:ZipSegment ;\n    aff4:originalFileName {}^^xsd:string ;\n    aff4:size \"{}\"^^xsd:long ;\n",
            d.urn,
            lit(&d.path),
            d.size
        )
    };
    for (k, v) in [
        ("lastWritten", d.meta.mtime),
        ("lastAccessed", d.meta.atime),
        ("recordChanged", d.meta.ctime),
        ("birthTime", d.meta.btime),
    ] {
        if let Some(v) = v {
            s.push_str(&format!("    aff4:{k} {} ;\n", xsd_time(v)));
        }
    }
    if !d.meta.dir {
        let mut hashes = Vec::new();
        if let Some(m) = &d.digests.md5 {
            hashes.push(format!("{}^^aff4:MD5", lit(m)));
        }
        if let Some(m) = &d.digests.sha1 {
            hashes.push(format!("{}^^aff4:SHA1", lit(m)));
        }
        hashes.push(format!("{}^^aff4:SHA256", lit(&d.digests.sha256)));
        s.push_str(&format!("    aff4:hash {} ;\n", hashes.join(", ")));
    }
    if let Some(n) = &d.meta.stream {
        s.push_str(&format!("    flown6:stream {} ;\n", lit(n)));
    }
    if let Some(del) = &d.meta.deleted {
        s.push_str(&format!("    flown6:deleted {} ;\n", lit(del)));
        // Version (ADR 0064): kind of state and original path.
        let (kind, orig) = version_of(&d.path, Some(del), d.size);
        s.push_str(&format!("    flown6:state {} ;\n", lit(kind.as_str())));
        s.push_str(&format!("    flown6:originalPath {} ;\n", lit(&orig)));
    }
    if let Some(a) = d.meta.attributes {
        s.push_str(&format!("    flown6:attributes \"{a}\"^^xsd:int ;\n"));
    }
    // Inode / MFT record number and recorded size of the source file system: provenance of
    // the file, readable again as the inode of the entry.
    if let Some(i) = &d.meta.inode {
        s.push_str(&format!("    flown6:inode {} ;\n", lit(i)));
    }
    if let Some(n) = d.meta.recorded_size {
        s.push_str(&format!("    flown6:recordedSize \"{n}\"^^xsd:long ;\n"));
    }
    if d.meta.path != d.name() {
        s.push_str(&format!("    flown6:sourcePath {} ;\n", lit(&d.meta.path)));
    }
    if let Some(raw) = &d.orig {
        // The stored name is escaped: original bytes exact (hex), as text with U+FFFD for
        // invalid bytes.
        s.push_str("    flown6:nameEscaped \"true\"^^xsd:boolean ;\n");
        s.push_str(&format!(
            "    flown6:originalNameBytes {} ;\n",
            lit(&crate::hash::hex(raw))
        ));
        s.push_str(&format!(
            "    flown6:originalName {} ;\n",
            lit(&String::from_utf8_lossy(raw))
        ));
    }
    s.push_str(&format!("    aff4:stored <{vol}> .\n\n"));
    s
}

/// Kind of state and original path of an acquired file (ADR 0064).
fn version_of(
    path: &str,
    state: Option<&str>,
    size: u64,
) -> (flown6_image::versions::StateKind, String) {
    let (s, orig) = flown6_image::versions::split_state(path);
    (
        flown6_image::versions::state_kind(state.or(s), size),
        orig.into_owned(),
    )
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn write_csv(path: &Path, done: &[Done]) -> io::Result<()> {
    let mut w = BufWriter::new(File::create(path)?);
    write_csv_to(&mut w, done)?;
    w.flush()
}

fn write_csv_to(w: &mut impl Write, done: &[Done]) -> io::Result<()> {
    writeln!(
        w,
        "path,size,modified_utc,md5,sha1,sha256,deleted,state,original_path,escaped_from_hex,escaped_from,stream"
    )?;
    for d in done {
        let (kind, orig) = version_of(&d.path, d.meta.deleted.as_deref(), d.size);
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_field(&d.path),
            d.size,
            d.meta.mtime.map(iso).unwrap_or_default(),
            d.digests.md5.as_deref().unwrap_or(""),
            d.digests.sha1.as_deref().unwrap_or(""),
            d.digests.sha256,
            d.meta.deleted.as_deref().unwrap_or(""),
            kind.as_str(),
            csv_field(&orig),
            d.orig.as_deref().map(crate::hash::hex).unwrap_or_default(),
            csv_field(
                &d.orig
                    .as_deref()
                    .map(String::from_utf8_lossy)
                    .unwrap_or_default()
            ),
            csv_field(d.meta.stream.as_deref().unwrap_or(""))
        )?;
    }
    Ok(())
}

/// SHA-256 over `path sha256\n` (like `flown6_image::entries_hash`).
struct ListHash(sha2::Sha256);

fn sha2_list() -> ListHash {
    use sha2::Digest;
    ListHash(sha2::Sha256::new())
}

impl ListHash {
    fn line(&mut self, path: &str, sha256: &str) {
        use sha2::Digest;
        self.0.update(path.as_bytes());
        self.0.update(b" ");
        self.0.update(sha256.as_bytes());
        self.0.update(b"\n");
    }

    fn finish(self) -> String {
        use sha2::Digest;
        crate::hash::hex(&self.0.finalize())
    }
}

/// Reads the finished container with the reader from `flown6-image` and compares every file.
fn verify_logical(
    first: &Path,
    done: &[Done],
    extra: usize,
    total: u64,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<Verification> {
    let img = flown6_image::open_image_opts(
        first,
        &flown6_image::OpenOptions {
            skip_nested: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .map_err(|e| AcquireError::Verify(format!("Container not readable: {e}")))?;
    let mut notes = Vec::new();
    let mut list = sha2_list();
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0u64;
    let mut pace = Pace::new();
    let mut bad = 0usize;
    for d in done {
        if cancel.load(Ordering::Relaxed) {
            return Err(AcquireError::Cancelled);
        }
        if d.meta.dir {
            let f = img.empty_folders();
            if f.binary_search_by(|e| e.path.as_str().cmp(d.name()))
                .is_ok()
            {
                list.line(&d.path, &d.digests.sha256);
            } else {
                bad += 1;
                if notes.len() < 100 {
                    notes.push(format!("Empty folder missing: {}", d.path));
                }
            }
            continue;
        }
        let sha = (|| -> io::Result<String> {
            use sha2::Digest;
            let mut r = img
                .open(&d.path)
                .map_err(|e| io::Error::other(e.to_string()))?;
            r.seek(SeekFrom::Start(0))?;
            let mut h = sha2::Sha256::new();
            loop {
                let k = r.read(&mut buf)?;
                if k == 0 {
                    break;
                }
                h.update(&buf[..k]);
                pos += k as u64;
                if let Some(rate) = pace.due(pos, false) {
                    on(Event::Progress {
                        phase: "verify".into(),
                        done: pos.min(total),
                        total,
                        bad_bytes: 0,
                        level: 0,
                        rate,
                    });
                }
            }
            Ok(crate::hash::hex(&h.finalize()))
        })();
        match sha {
            Ok(s) => {
                if s != d.digests.sha256 {
                    bad += 1;
                    if notes.len() < 100 {
                        notes.push(format!("Mismatch: {}", d.path));
                    }
                }
                list.line(&d.path, &s);
            }
            Err(e) => {
                bad += 1;
                if notes.len() < 100 {
                    notes.push(format!("Not readable: {}: {e}", d.path));
                }
                list.line(&d.path, "");
            }
        }
    }
    let files = done.iter().filter(|d| !d.meta.dir).count();
    if img.entries().len() != files + extra {
        notes.push(format!(
            "The container holds {} files, {files} were acquired",
            img.entries().len()
        ));
        bad += 1;
    }
    Ok(Verification {
        ok: Some(bad == 0),
        image: Some(Digests {
            md5: None,
            sha1: None,
            sha256: list.finish(),
        }),
        source: None,
        notes,
        ..Verification::default()
    })
}

/// SHA-256 of zero bytes: the line of an empty folder in the hash list.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Result of re-verifying a finished logical container ([`verify_logical_container`]).
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct LogicalCheck {
    /// Files in the container (without the embedded hash list `$FLOW/files.csv`).
    pub files: usize,
    /// Empty folders in the container.
    #[serde(skip_serializing_if = "is_zero")]
    pub empty_folders: usize,
    /// Where the expected per-file hashes came from (`<name>.files.csv`, the hash list in the
    /// container); `None` if there is none (then only the overall hash can be compared).
    pub list: Option<String>,
    /// Files whose SHA-256 matches the hash list.
    pub matched: usize,
    /// Files whose SHA-256 differs from the hash list.
    pub mismatched: Vec<String>,
    /// In the hash list, but not in the container.
    pub missing: Vec<String>,
    /// In the container, but not in the hash list.
    pub unlisted: Vec<String>,
    /// In the container, but not readable.
    pub unreadable: Vec<String>,
    /// Bytes read.
    pub bytes: u64,
    /// Overall hash: SHA-256 over the sorted lines `path sha256` of all files (as in the
    /// acquisition report).
    pub list_sha256: String,
    /// Files compared with the hashes stored inside an AFF4-L container (`aff4:hash` per file,
    /// MD5/SHA-1/SHA-256 as present), in addition to the hash list; `None` for other containers
    /// or without stored hashes.
    pub stored_checked: Option<usize>,
    /// Files whose content differs from the hash stored for them inside the container.
    pub stored_mismatched: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl LogicalCheck {
    /// Every file readable and, where a hash list exists, every file listed and matching.
    pub fn ok(&self) -> bool {
        self.mismatched.is_empty()
            && self.missing.is_empty()
            && self.unlisted.is_empty()
            && self.unreadable.is_empty()
            && self.stored_mismatched.is_empty()
    }

    /// Whether anything was compared (a hash list or hashes stored in the container).
    pub fn compared(&self) -> bool {
        self.list.is_some() || self.stored_checked.is_some()
    }
}

/// Parses a hash list written by [`write_csv_to`]: path → SHA-256.
fn parse_files_csv(text: &str) -> Option<std::collections::HashMap<String, String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let (mut row, mut field, mut quoted, mut chars) =
        (Vec::new(), String::new(), false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') if field.is_empty() => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    let mut it = rows.into_iter();
    let head = it.next()?;
    let col = |n: &str| head.iter().position(|h| h == n);
    let (p, h) = (col("path")?, col("sha256")?);
    Some(
        it.filter_map(|r| Some((r.get(p)?.clone(), r.get(h)?.to_ascii_lowercase())))
            .collect(),
    )
}

/// Re-verifies a finished logical container (AFF4-L or ZIP, ADR 0061) on its own, as
/// `image verify` does for block images: opens it with the reader from `flown6-image`, re-hashes
/// every file and compares it with the hash list (`<name>.files.csv` next to the container, or
/// the hash list inside a ZIP) and, for AFF4-L, with the hashes stored per file inside the
/// container (`aff4:hash`). A file listed but not in the container is reported as missing, one
/// in the container but not listed as extra (`unlisted`). The overall hash is returned for
/// comparison with the report.
pub fn verify_logical_container(
    first: &Path,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<LogicalCheck> {
    let img = flown6_image::open_image_opts(
        first,
        &flown6_image::OpenOptions {
            skip_nested: true,
            ..Default::default()
        },
        &mut |_| {},
    )
    .map_err(|e| AcquireError::Verify(format!("Container not readable: {e}")))?;
    let read_all = |path: &str| -> Option<String> {
        let mut r = img.open(path).ok()?;
        let mut s = String::new();
        r.read_to_string(&mut s).ok()?;
        Some(s)
    };
    let external = {
        let mut s = first.with_extension("").into_os_string();
        s.push(".files.csv");
        PathBuf::from(s)
    };
    let mut check = LogicalCheck::default();
    let mut expected = match std::fs::read_to_string(&external)
        .ok()
        .and_then(|t| parse_files_csv(&t))
    {
        Some(m) => {
            check.list = Some(external.display().to_string());
            Some(m)
        }
        None => read_all(ZIP_FILE_LIST)
            .and_then(|t| parse_files_csv(&t))
            .inspect(|_| check.list = Some(format!("{ZIP_FILE_LIST} in the container"))),
    };
    let mut paths: Vec<&str> = img
        .entries()
        .iter()
        .map(|e| e.path.as_str())
        .filter(|p| *p != ZIP_FILE_LIST)
        .collect();
    paths.sort_unstable();
    let total: u64 = img
        .entries()
        .iter()
        .filter(|e| e.path != ZIP_FILE_LIST)
        .map(|e| e.size)
        .sum();
    check.files = paths.len();
    // AFF4-L: per-file hashes inside the container. They travel with it, so a container whose
    // `.files.csv` stayed behind can still be checked file by file.
    let stored = flown6_image::stored_file_hashes(first);
    let mut stored_list = false;
    if let Some(st) = &stored {
        check.stored_checked = Some(0);
        if expected.is_none() {
            check.list = Some("aff4:hash in the container".into());
            stored_list = true;
            // Every file with a stored hash is expected; a file without is "not listed".
            expected = Some(
                st.iter()
                    .filter_map(|(p, h)| Some((p.clone(), h.sha256.clone()?)))
                    .collect(),
            );
            // Files with only MD5/SHA-1 stored (other tools) are compared through those.
            if let Some(e) = expected.as_mut() {
                for (p, h) in st {
                    if h.sha256.is_none() {
                        e.insert(p.clone(), String::new());
                    }
                }
            }
        }
    }
    // The overall hash and the hash list hold the names of the container: one from before
    // 2026-12-26 has a real folder `[deleted]` under its bare name, listed here as `[[deleted]]`.
    let names = if paths
        .iter()
        .any(|p| flown6_image::versions::source_path(p).is_some())
    {
        flown6_image::stored_file_names(first)
    } else {
        Default::default()
    };
    let mut files: Vec<(String, &str)> = paths
        .into_iter()
        .map(|p| {
            let listed = |n: &str| expected.as_ref().is_some_and(|e| e.contains_key(n));
            let name = match names.get(p) {
                Some(n) => n.clone(),
                None if listed(p) => p.to_string(),
                None => flown6_image::versions::source_path(p)
                    .filter(|n| listed(n))
                    .unwrap_or_else(|| p.to_string()),
            };
            (name, p)
        })
        .collect();
    // An empty folder is a line `path/` with the hash of zero bytes.
    let folders: Vec<String> = img
        .empty_folders()
        .iter()
        .map(|f| format!("{}/", f.path))
        .collect();
    check.empty_folders = folders.len();
    files.extend(folders.iter().map(|f| (f.clone(), f.as_str())));
    files.sort_unstable();
    // From the hashes in the container the list has the paths of the entries.
    if stored_list && let Some(exp) = expected.as_mut() {
        for (name, p) in &files {
            if name != p
                && let Some(h) = exp.remove(*p)
            {
                exp.insert(name.clone(), h);
            }
        }
    }
    let mut list = sha2_list();
    let mut buf = vec![0u8; 1 << 20];
    let mut pace = Pace::new();
    for (name, path) in &files {
        let (name, path) = (name.as_str(), *path);
        if path.ends_with('/') {
            list.line(name, EMPTY_SHA256);
            // The hashes stored in the container do not cover folders.
            if let Some(exp) = expected.as_mut().filter(|_| !stored_list) {
                match exp.remove(name) {
                    Some(h) if h == EMPTY_SHA256 => {}
                    Some(_) => check.mismatched.push(path.to_string()),
                    None => check.unlisted.push(path.to_string()),
                }
            }
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(AcquireError::Cancelled);
        }
        let bytes = &mut check.bytes;
        let want = stored.as_ref().and_then(|s| s.get(path));
        let (mut md5, mut sha1) = (None, None);
        let sha = (|| -> io::Result<String> {
            use sha2::Digest;
            let mut r = img
                .open(path)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let mut h = sha2::Sha256::new();
            let mut h5 = want.and_then(|w| w.md5.as_ref()).map(|_| md5::Md5::new());
            let mut h1 = want
                .and_then(|w| w.sha1.as_ref())
                .map(|_| sha1::Sha1::new());
            loop {
                let k = r.read(&mut buf)?;
                if k == 0 {
                    break;
                }
                h.update(&buf[..k]);
                if let Some(x) = h5.as_mut() {
                    x.update(&buf[..k]);
                }
                if let Some(x) = h1.as_mut() {
                    x.update(&buf[..k]);
                }
                *bytes += k as u64;
                if let Some(rate) = pace.due(*bytes, false) {
                    on(Event::Progress {
                        phase: "verify".into(),
                        done: (*bytes).min(total),
                        total,
                        bad_bytes: 0,
                        level: 0,
                        rate,
                    });
                }
            }
            md5 = h5.map(|x| crate::hash::hex(&x.finalize()));
            sha1 = h1.map(|x| crate::hash::hex(&x.finalize()));
            Ok(crate::hash::hex(&h.finalize()))
        })();
        let sha = match sha {
            Ok(s) => s,
            Err(e) => {
                check.unreadable.push(format!("{path}: {e}"));
                list.line(name, "");
                // Listed but unreadable: not also "missing".
                if let Some(exp) = expected.as_mut() {
                    exp.remove(name);
                }
                continue;
            }
        };
        list.line(name, &sha);
        // Against the hashes stored for this file inside the container (every algorithm present).
        let stored_ok = want.map(|w| {
            [
                (&w.md5, &md5),
                (&w.sha1, &sha1),
                (&w.sha256, &Some(sha.clone())),
            ]
            .iter()
            .all(|(want, got)| match (want, got) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => true,
            })
        });
        if let Some(ok) = stored_ok {
            if let Some(n) = check.stored_checked.as_mut() {
                *n += 1;
            }
            if !ok {
                check.stored_mismatched.push(path.to_string());
            }
        }
        if let Some(exp) = expected.as_mut() {
            match exp.remove(name) {
                // Only MD5/SHA-1 stored (no SHA-256 to list): decided by the stored hashes.
                Some(want) if want.is_empty() => {
                    if stored_ok == Some(true) {
                        check.matched += 1;
                    } else {
                        check.mismatched.push(path.to_string());
                    }
                }
                Some(want) if want == sha => check.matched += 1,
                Some(_) => check.mismatched.push(path.to_string()),
                None => check.unlisted.push(path.to_string()),
            }
        }
    }
    if let Some(exp) = expected {
        check.missing = exp.into_keys().collect();
        check.missing.sort_unstable();
    }
    check.list_sha256 = list.finish();
    Ok(check)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_paths_for_zip_and_urn() {
        assert_eq!(encode_path("Users/a b/ä.txt"), "Users/a%20b/%C3%A4.txt");
        assert_eq!(encode_path("x:stream"), "x%3Astream");
        assert_eq!(encode_path("[deleted]/f"), "%5Bdeleted%5D/f");
    }

    /// Damage of the source image found while reading a file is in the report, with the file.
    #[test]
    fn damage_while_reading_is_reported() {
        let d = tempfile::tempdir().expect("tmp");
        let img = crate::browse::tests::fixture("ext4", d.path());
        let b = Browser::open(&img, None, None, &Default::default()).expect("open");
        let mut sk = Vec::new();
        let file = b
            .collect_with(&[String::new()], &mut sk, false)
            .into_iter()
            // Not the sparse file of the image (gigabytes of zeros).
            .filter(|f| f.size < 1 << 20)
            .max_by_key(|f| f.size)
            .expect("file");
        let mut content = Vec::new();
        b.open_file(&file.path)
            .expect("open file")
            .read_to_end(&mut content)
            .expect("read");
        let no = AtomicBool::new(false);
        let mut o = crate::Options::new(img, d.path().join("a"), crate::Format::E01);
        o.compression = crate::Compression::None;
        let r = crate::acquire(&o, &mut |_| {}, &no).expect("e01");
        let e01 = PathBuf::from(&r.target.files[0]);
        // Flip one byte of the file inside the E01: the chunk fails its checksum.
        let mut raw = std::fs::read(&e01).expect("read");
        let probe = &content[..content.len().min(512)];
        let at = raw
            .windows(probe.len())
            .position(|w| w == probe)
            .expect("content in the image");
        raw[at] ^= 0xff;
        std::fs::write(&e01, raw).expect("write");
        let lo = LogicalOptions::new(
            vec![Part {
                source: e01,
                paths: vec![file.path.clone()],
                ..Part::default()
            }],
            d.path().join("l"),
        );
        let r = acquire_logical(
            &lo,
            &mut |p| Browser::open(&p.source, None, None, &Default::default()).map(Arc::new),
            &mut |_| {},
            &no,
        )
        .expect("logical");
        let l = r.logical.as_ref().expect("logical info");
        assert!(l.damaged_total > 0, "{:?}", r.warnings);
        assert!(
            l.damaged.iter().any(|x| x.starts_with(&file.path)),
            "{:?}",
            l.damaged
        );
        assert!(
            r.warnings.iter().any(|w| w.contains("stored checksum")),
            "{:?}",
            r.warnings
        );
        assert!(r.text().contains("Damaged files:"));
    }

    #[test]
    fn logical_roundtrip_from_folder() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("quelle");
        std::fs::create_dir_all(src.join("Dokumente/Unter Ordner")).expect("mkdir");
        std::fs::write(src.join("Dokumente/Unter Ordner/brief.txt"), b"Hallo Welt").expect("w");
        std::fs::write(src.join("Dokumente/ä,b.bin"), vec![7u8; 300_000]).expect("w");
        std::fs::write(src.join("nicht.txt"), b"nein").expect("w");
        let out = d.path().join("ziel/A1");
        let mut o = LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec!["Dokumente".into()],
                ..Part::default()
            }],
            out.clone(),
        );
        o.metadata.case_number = "2026-1".into();
        let cancel = AtomicBool::new(false);
        let r = acquire_logical(
            &o,
            &mut |p| {
                Ok(Arc::new(Browser::open(
                    &p.source,
                    None,
                    None,
                    &Default::default(),
                )?))
            },
            &mut |_| {},
            &cancel,
        )
        .expect("sichern");
        assert_eq!(r.state, "done");
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let l = r.logical.as_ref().expect("logical");
        assert_eq!(l.files, 2);
        assert_eq!(
            r.verification.image.as_ref().map(|h| h.sha256.clone()),
            r.hashes.as_ref().map(|h| h.sha256.clone())
        );
        // With the reader from flown6-image as in Processing.
        let img = flown6_image::open_image(&d.path().join("ziel/A1.aff4")).expect("open");
        let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            ["Dokumente/Unter Ordner/brief.txt", "Dokumente/ä,b.bin"]
        );
        let mut s = String::new();
        img.open("Dokumente/Unter Ordner/brief.txt")
            .expect("open")
            .read_to_string(&mut s)
            .expect("read");
        assert_eq!(s, "Hallo Welt");
        assert!(img.entries()[0].mtime.is_some());
        assert!(d.path().join("ziel/A1.files.csv").exists());
        assert!(d.path().join("ziel/A1.acquire.txt").exists());
        // Re-verification later (`image verify`): every file against the hash list, the overall
        // hash as in the report.
        let aff4 = d.path().join("ziel/A1.aff4");
        let c = verify_logical_container(&aff4, &mut |_| {}, &cancel).expect("verify");
        assert!(c.ok(), "{c:?}");
        assert_eq!((c.files, c.matched), (2, 2));
        assert_eq!(
            Some(c.list_sha256.clone()),
            r.hashes.as_ref().map(|h| h.sha256.clone())
        );
        // A hash list that no longer matches is detected per file.
        let csv = d.path().join("ziel/A1.files.csv");
        let text = std::fs::read_to_string(&csv).expect("csv");
        let brief = text
            .lines()
            .find(|l| l.starts_with("Dokumente/Unter Ordner/brief.txt,"))
            .expect("line")
            .to_string();
        let forged = brief.replace(brief.split(',').nth(5).expect("sha256"), &"0".repeat(64));
        std::fs::write(&csv, text.replace(&brief, &forged)).expect("w");
        let c = verify_logical_container(&aff4, &mut |_| {}, &cancel).expect("verify");
        assert!(!c.ok());
        assert_eq!(c.mismatched, ["Dokumente/Unter Ordner/brief.txt"]);
        assert_eq!(c.matched, 1);
        // Target inside the acquired folder is rejected.
        let o2 = LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec![String::new()],
                ..Part::default()
            }],
            src.join("innen/B"),
        );
        let e = acquire_logical(
            &o2,
            &mut |p| {
                Ok(Arc::new(Browser::open(
                    &p.source,
                    None,
                    None,
                    &Default::default(),
                )?))
            },
            &mut |_| {},
            &cancel,
        );
        assert!(e.is_err());
    }

    #[test]
    fn logical_from_raw_fat_with_two_parts() {
        let d = tempfile::tempdir().expect("tmp");
        let img = crate::browse::tests::fixture("fat16", d.path());
        let folder = d.path().join("f");
        std::fs::create_dir_all(&folder).expect("mkdir");
        std::fs::write(folder.join("x.txt"), b"x").expect("w");
        let o = LogicalOptions::new(
            vec![
                Part {
                    source: img.clone(),
                    paths: vec![String::new()],
                    ..Part::default()
                },
                Part {
                    source: folder.clone(),
                    paths: vec!["x.txt".into()],
                    ..Part::default()
                },
            ],
            d.path().join("out/L"),
        );
        let cancel = AtomicBool::new(false);
        let r = acquire_logical(
            &o,
            &mut |p| {
                Ok(Arc::new(Browser::open(
                    &p.source,
                    None,
                    None,
                    &Default::default(),
                )?))
            },
            &mut |_| {},
            &cancel,
        )
        .expect("sichern");
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let c = flown6_image::open_image(&d.path().join("out/L.aff4")).expect("open");
        assert!(c.entries().iter().any(|e| e.path == "f/x.txt"));
        assert!(
            c.entries().iter().any(|e| e.path.starts_with("fat16_img/")),
            "{:?}",
            c.entries().iter().map(|e| &e.path).collect::<Vec<_>>()
        );
        // The parts come in user order (`fat16_img/…` before `f/x.txt`); the overall hash is
        // nevertheless over the lines sorted by path, recomputable from the hash list.
        let csv = std::fs::read_to_string(d.path().join("out/L.files.csv")).expect("csv");
        let mut lines: Vec<(String, String)> = csv
            .lines()
            .skip(1)
            .map(|l| {
                let f: Vec<&str> = l.split(',').collect();
                (f[0].to_string(), f[5].to_string())
            })
            .collect();
        lines.sort();
        let mut h = sha2_list();
        for (p, s) in &lines {
            h.line(p, s);
        }
        assert_eq!(
            r.hashes.as_ref().map(|x| x.sha256.clone()),
            Some(h.finish())
        );
    }

    fn run(o: &LogicalOptions) -> Report {
        let cancel = AtomicBool::new(false);
        acquire_logical(
            o,
            &mut |p| {
                Ok(Arc::new(Browser::open(
                    &p.source,
                    p.mount.as_deref(),
                    p.mode,
                    &Default::default(),
                )?))
            },
            &mut |_| {},
            &cancel,
        )
        .expect("sichern")
    }

    #[cfg(unix)]
    #[test]
    fn sparse_file_is_written_as_compressed_stream() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(&src).expect("mkdir");
        let f = std::fs::File::create(src.join("vm.img")).expect("create");
        f.set_len(40 << 20).expect("len");
        {
            use std::os::unix::fs::FileExt;
            f.write_all_at(b"MITTE", 20 << 20).expect("w");
        }
        drop(f);
        // Only check if the file system supports sparse files.
        let blocks = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(src.join("vm.img")).expect("md").blocks() * 512
        };
        if blocks >= 20 << 20 {
            return;
        }
        let r = run(&LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec![String::new()],
                ..Part::default()
            }],
            d.path().join("z/S"),
        ));
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let size = std::fs::metadata(d.path().join("z/S.aff4"))
            .expect("md")
            .len();
        assert!(size < 4 << 20, "Container {size} bytes");
        let img = flown6_image::open_image(&d.path().join("z/S.aff4")).expect("open");
        let mut r = img.open("vm.img").expect("open");
        r.seek(SeekFrom::Start(20 << 20)).expect("seek");
        let mut b = [0u8; 5];
        r.read_exact(&mut b).expect("read");
        assert_eq!(&b, b"MITTE");
    }

    /// Files named like the container's management members are acquired instead of
    /// letting the whole acquisition fail with "Duplicate filename".
    #[test]
    fn files_named_like_container_members_are_kept() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(&src).expect("mkdir");
        std::fs::write(src.join("version.txt"), b"1.2.3").expect("w");
        std::fs::write(src.join("information.turtle"), b"@prefix x: <y> .").expect("w");
        std::fs::write(src.join("a.txt"), b"a").expect("w");
        let r = run(&LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec![String::new()],
                ..Part::default()
            }],
            d.path().join("z/R"),
        ));
        assert_eq!(r.state, "done", "{:?}", r.error);
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let l = r.logical.as_ref().expect("logical");
        assert_eq!((l.files, l.skipped_total), (3, 0), "{:?}", l.skipped);
        let img = flown6_image::open_image(&d.path().join("z/R.aff4")).expect("open");
        let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "information.turtle", "version.txt"]);
        let mut s = String::new();
        img.open("version.txt")
            .expect("open")
            .read_to_string(&mut s)
            .expect("read");
        assert_eq!(s, "1.2.3");
    }

    /// The selected root may be a symlink; symlinks below it are not followed.
    #[cfg(unix)]
    #[test]
    fn root_symlink_is_followed_inner_symlinks_are_not() {
        let d = tempfile::tempdir().expect("tmp");
        let real = d.path().join("echt");
        std::fs::create_dir_all(real.join("sub")).expect("mkdir");
        std::fs::write(real.join("sub/f.txt"), b"inhalt").expect("w");
        std::fs::write(d.path().join("aussen.txt"), b"geheim").expect("w");
        std::os::unix::fs::symlink(d.path().join("aussen.txt"), real.join("link.txt"))
            .expect("symlink");
        std::os::unix::fs::symlink(&real, real.join("sub/schleife")).expect("symlink");
        let link = d.path().join("wurzel");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let r = run(&LogicalOptions::new(
            vec![Part {
                source: link,
                paths: vec![String::new()],
                ..Part::default()
            }],
            d.path().join("z/L"),
        ));
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let img = flown6_image::open_image(&d.path().join("z/L.aff4")).expect("open");
        let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["sub/f.txt"]);
        // The links left out are named in the report, not silently dropped.
        let l = r.logical.as_ref().expect("logical");
        assert_eq!(l.skipped_total, 2, "{:?}", l.skipped);
        assert!(
            l.skipped
                .iter()
                .any(|s| s.contains("link.txt: symbolic link to")),
            "{:?}",
            l.skipped
        );
    }

    #[test]
    fn zip_container_with_file_list() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(src.join("o")).expect("mkdir");
        std::fs::write(src.join("o/a.txt"), b"a").expect("w");
        let mut o = LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec!["o".into()],
                ..Part::default()
            }],
            d.path().join("z/Z"),
        );
        o.container = Container::Zip;
        let r = run(&o);
        assert_eq!(r.target.format, "zip");
        // A folder as source: kind `folder` and the selected bytes, not a device size.
        assert_eq!((r.source.kind.as_str(), r.source.size), ("folder", 1));
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let img = flown6_image::open_image(&d.path().join("z/Z.zip")).expect("open");
        let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, [ZIP_FILE_LIST, "o/a.txt"]);
        // Re-verification uses the hash list inside the zip when there is none next to it.
        std::fs::remove_file(d.path().join("z/Z.files.csv")).expect("rm");
        let c = verify_logical_container(
            &d.path().join("z/Z.zip"),
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .expect("verify");
        assert!(c.ok() && c.matched == 1 && c.files == 1, "{c:?}");
        assert!(c.list.as_deref().is_some_and(|l| l.contains(ZIP_FILE_LIST)));
    }

    /// Empty folders of a folder read via the operating system: in the container, the hash list and
    /// the verification, and still there when acquired again from the container. A folder that only
    /// holds an empty one is not empty itself.
    #[test]
    fn empty_folders_are_acquired() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(src.join("a/leer")).expect("mkdir");
        std::fs::create_dir_all(src.join("[deleted]")).expect("mkdir");
        std::fs::write(src.join("b.txt"), b"b").expect("w");
        let want = ["[[deleted]]", "a/leer"];
        for (c, ext) in [(Container::Aff4l, "aff4"), (Container::Zip, "zip")] {
            let mut from = src.clone();
            for round in 0..2 {
                let base = d.path().join(format!("z{round}/{ext}"));
                let mut o = LogicalOptions::new(
                    vec![Part {
                        source: from.clone(),
                        paths: vec!["".into()],
                        ..Part::default()
                    }],
                    base.clone(),
                );
                o.container = c;
                let r = run(&o);
                assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
                let l = r.logical.as_ref().expect("logical");
                // Acquired again from a zip: its hash list is reported as left out.
                let list = u64::from(round == 1 && c == Container::Zip);
                assert_eq!((l.files, l.empty_folders, l.skipped_total), (1, 2, list));
                assert!(r.text().contains("Empty folders:"));
                let file = base.with_extension(ext);
                let img = flown6_image::open_image(&file).expect("open");
                let names = |v: &[flown6_image::Entry]| -> Vec<String> {
                    v.iter().map(|e| e.path.clone()).collect()
                };
                assert_eq!(names(img.empty_folders()), want);
                assert!(img.empty_folders()[1].mtime.is_some());
                assert!(!names(img.entries()).iter().any(|p| p.contains("leer")));
                assert!(
                    img.warnings()
                        .iter()
                        .any(|w| w.contains("2 empty folder(s)"))
                );
                let b = Browser::open(&file, None, None, &Default::default()).expect("browser");
                assert!(
                    b.list("a")
                        .expect("list")
                        .iter()
                        .any(|n| n.dir && n.name == "leer")
                );

                let verify = || {
                    verify_logical_container(&file, &mut |_| {}, &AtomicBool::new(false))
                        .expect("verify")
                };
                let c = verify();
                assert!(
                    c.ok() && c.empty_folders == 2 && c.files == c.matched,
                    "{c:?}"
                );
                assert_eq!(Some(&c.list_sha256), r.hashes.as_ref().map(|h| &h.sha256));
                // Without the list next to it; and with one that names a folder more.
                let csv = base.with_extension("files.csv");
                let text = std::fs::read_to_string(&csv).expect("csv");
                std::fs::remove_file(&csv).expect("rm");
                assert!(verify().ok());
                std::fs::write(&csv, format!("{text}a/weg/,0,,,,{EMPTY_SHA256},,,,,,\n"))
                    .expect("csv");
                assert_eq!(verify().missing, ["a/weg/"]);
                from = file;
            }
        }
        // Nothing but an empty folder selected.
        let r = run(&LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec!["a".into()],
                ..Part::default()
            }],
            d.path().join("nur"),
        ));
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        assert!(flown6_image::open_image(&d.path().join("nur.aff4")).is_ok());
    }

    /// Alternate data streams on a real NTFS folder: content, name and hash like other files; a
    /// stream that cannot be read is reported; one stream can be selected.
    #[cfg(windows)]
    #[test]
    fn alternate_data_streams_are_acquired() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(src.join("dir")).expect("mkdir");
        std::fs::write(src.join("a.txt"), b"main").expect("w");
        let put = |p: &str, v: &[u8]| {
            std::fs::write(format!("{}{p}", src.display()), v).expect("stream");
        };
        put("\\a.txt:Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n");
        put("\\a.txt:gr\u{f6}\u{df}e, 1", &vec![7u8; 3 << 20]);
        put("\\a.txt:leer", b"");
        put("\\dir:am Ordner", b"folder stream");
        put(":an der Wurzel", b"root stream");
        let want = [
            ":an der Wurzel",
            "a.txt",
            "a.txt:Zone.Identifier",
            "a.txt:gr\u{f6}\u{df}e, 1",
            "a.txt:leer",
            "dir:am Ordner",
        ];
        let opts = |from: &Path, sel: &str, base: &Path, c: Container| {
            let mut o = LogicalOptions::new(
                vec![Part {
                    source: from.to_path_buf(),
                    paths: vec![sel.into()],
                    ..Part::default()
                }],
                base.to_path_buf(),
            );
            o.container = c;
            o
        };
        for (c, ext) in [(Container::Aff4l, "aff4"), (Container::Zip, "zip")] {
            let mut from = src.clone();
            for round in 0..2 {
                let base = d.path().join(format!("z{round}/{ext}"));
                let r = run(&opts(&from, "", &base, c));
                assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
                let l = r.logical.as_ref().expect("logical");
                assert_eq!((l.files, l.streams, l.empty_folders), (6, 5, 1), "{l:?}");
                let list = usize::from(round == 1 && c == Container::Zip);
                assert_eq!(l.skipped.len(), list, "{:?}", l.skipped);
                assert!(!r.warnings.iter().any(|w| w.contains("alternate")));
                let file = base.with_extension(ext);
                let img = flown6_image::open_image(&file).expect("open");
                let got: Vec<&str> = img
                    .entries()
                    .iter()
                    .map(|e| e.path.as_str())
                    .filter(|p| *p != ZIP_FILE_LIST)
                    .collect();
                assert_eq!(got, want);
                for (p, stream, size) in [
                    ("a.txt:Zone.Identifier", Some("Zone.Identifier"), 26),
                    ("dir:am Ordner", Some("am Ordner"), 13),
                    ("a.txt", None, 4),
                ] {
                    let e = img.entry(p).expect("entry");
                    assert_eq!((e.stream.as_deref(), e.size), (stream, size), "{p}");
                }
                let mut s = String::new();
                img.open("a.txt:Zone.Identifier")
                    .expect("open")
                    .read_to_string(&mut s)
                    .expect("read");
                assert!(s.contains("ZoneId=3"));
                let v = verify_logical_container(&file, &mut |_| {}, &AtomicBool::new(false))
                    .expect("verify");
                assert!(v.ok() && v.matched == 6, "{v:?}");
                from = file;
            }
        }
        // One file takes its streams along; a stream alone; one that does not exist.
        for (sel, n) in [("a.txt", 4), ("dir:am Ordner", 1), (":an der Wurzel", 1)] {
            let base = d.path().join(format!("sel{n}{}", sel.len()));
            let r = run(&opts(&src, sel, &base, Container::Aff4l));
            assert_eq!(r.logical.map(|l| l.files), Some(n), "{sel}");
        }
        let b = Browser::open(&src, None, None, &Default::default()).expect("browser");
        let mut sk = Vec::new();
        assert!(b.collect(&["a.txt:fehlt".into()], &mut sk).is_empty());
        assert_eq!(sk, [format!("a.txt:fehlt: {}", crate::browse::NOT_FOUND)]);

        // Held open without sharing: reported, everything else is there.
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(format!("{}\\a.txt:Zone.Identifier", src.display()))
            .expect("hold");
        let r = run(&opts(&src, "", &d.path().join("zu"), Container::Aff4l));
        drop(hold);
        let l = r.logical.as_ref().expect("logical");
        assert_eq!((l.files, l.skipped_total), (5, 1));
        assert!(
            l.skipped[0].starts_with("a.txt:Zone.Identifier: "),
            "{:?}",
            l.skipped
        );
        assert_eq!(r.verification.ok, Some(true));
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("could not be acquired"))
        );

        // Preview: the streams are readable without a container.
        let part = Part {
            source: src.clone(),
            paths: vec!["".into()],
            ..Part::default()
        };
        let pv = crate::preview::PreviewSource::new(&[part], &mut |p| {
            Browser::open(&p.source, None, None, &Default::default()).map(Arc::new)
        })
        .expect("preview");
        use flown6_image::ImageSource;
        for p in want {
            let mut v = Vec::new();
            pv.open(p).expect(p).read_to_end(&mut v).expect("read");
            assert_eq!(v.len() as u64, pv.entry(p).expect(p).size, "{p}");
        }
        assert!(
            pv.warnings()
                .iter()
                .any(|w| w.contains("dir: empty folder"))
        );
    }

    /// A live folder called `[deleted]` is acquired as `[[deleted]]` with its original name
    /// recorded, reads back as current files, and can be acquired again from the container.
    #[test]
    fn live_folder_called_deleted_is_no_deleted_file() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(src.join("[deleted]/mft")).expect("mkdir");
        std::fs::write(src.join("[deleted]/mft/a.txt"), b"alive").expect("w");
        std::fs::write(src.join("b.txt"), b"b").expect("w");
        let b = Browser::open(&src, None, None, &Default::default()).expect("browser");
        let root = b.list("").expect("list");
        assert!(root.iter().any(|n| n.path == "[[deleted]]" && !n.deleted));
        assert_eq!(b.list("[[deleted]]/mft").expect("list").len(), 1);

        let part = |source: &Path, paths: &[&str]| Part {
            source: source.to_path_buf(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            ..Part::default()
        };
        let check = |file: &Path, r: &Report| {
            assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
            let l = r.logical.as_ref().expect("logical");
            assert_eq!(l.escaped_total, 1, "{:?}", l.escaped);
            assert!(l.escaped[0].contains("ORIGINAL NAME \"[deleted]/mft/a.txt\""));
            let img = flown6_image::open_image(file).expect("open");
            let e = img.entry("[[deleted]]/mft/a.txt").expect("entry");
            assert_eq!(e.deleted, None);
            assert_eq!(
                flown6_image::versions::locate(e).0,
                flown6_image::versions::StateKind::Current
            );
            let c = verify_logical_container(file, &mut |_| {}, &AtomicBool::new(false))
                .expect("verify");
            assert!(c.ok(), "{c:?}");
            assert_eq!(Some(&c.list_sha256), r.hashes.as_ref().map(|h| &h.sha256));
        };
        for (c, ext) in [(Container::Aff4l, "aff4"), (Container::Zip, "zip")] {
            // Chosen as shown and as typed by hand.
            for (i, sel) in ["[[deleted]]", "[deleted]"].iter().enumerate() {
                let base = d.path().join(format!("z{i}/{ext}"));
                let mut o = LogicalOptions::new(vec![part(&src, &[sel])], base.clone());
                o.container = c;
                check(&base.with_extension(ext), &run(&o));
            }
            let first = d.path().join(format!("z0/{ext}.{ext}"));
            let base = d.path().join(format!("again/{ext}"));
            let mut o = LogicalOptions::new(vec![part(&first, &["[[deleted]]"])], base.clone());
            o.container = c;
            check(&base.with_extension(ext), &run(&o));
        }
    }

    /// Containers from before 2026-12-26 hold a live `[deleted]` under its bare name next to
    /// FLOW's deleted files: they open, tell both apart, and still verify against their hash list
    /// and overall hash.
    #[test]
    fn older_container_with_a_live_deleted_folder_still_verifies() {
        use sha2::Digest;
        let d = tempfile::tempdir().expect("tmp");
        let sha = |b: &[u8]| crate::hash::hex(&sha2::Sha256::digest(b));
        // (path, deleted, content)
        let files = [
            ("[deleted]/mft/gone.txt", "mft", &b"gone"[..]),
            ("[deleted]/notes/live.txt", "", b"live"),
            ("b.txt", "", b"b"),
        ];
        let mut list = sha2_list();
        let mut csv = String::from("path,size,modified_utc,md5,sha1,sha256,deleted,state\n");
        let mut ttl = String::from(
            "@prefix aff4: <http://aff4.org/Schema#> .\n@prefix flown6: <https://flow-n6.github.io/ns/flow#> .\n<aff4://v> a aff4:ZipVolume .\n",
        );
        for (p, del, data) in files {
            list.line(p, &sha(data));
            csv.push_str(&format!("{p},{},,,,{},{del},\n", data.len(), sha(data)));
            let prop = if del.is_empty() {
                String::new()
            } else {
                format!("flown6:deleted \"{del}\" ; ")
            };
            ttl.push_str(&format!(
                "<aff4://v/{}> a aff4:FileImage, aff4:ZipSegment ; aff4:originalFileName \"{p}\" ; {prop}aff4:hash \"{}\"^^aff4:SHA256 ; aff4:stored <aff4://v> .\n",
                encode_path(p),
                sha(data)
            ));
        }
        let overall = list.finish();
        let write = |file: &Path, aff4: bool| {
            let mut z = zip::ZipWriter::new(File::create(file).expect("zip"));
            let mut add = |n: &str, data: &[u8]| {
                z.start_file(n, SimpleFileOptions::default())
                    .expect("start");
                z.write_all(data).expect("w");
            };
            for (p, _, data) in files {
                add(&if aff4 { encode_path(p) } else { p.into() }, data);
            }
            if aff4 {
                add("information.turtle", ttl.as_bytes());
            } else {
                add(ZIP_FILE_LIST, csv.as_bytes());
            }
            z.finish().expect("finish");
        };
        let (aff4, zip) = (d.path().join("a.aff4"), d.path().join("z.zip"));
        write(&aff4, true);
        write(&zip, false);
        for with_list in [false, true] {
            if with_list {
                std::fs::write(d.path().join("a.files.csv"), &csv).expect("csv");
            }
            for f in [&aff4, &zip] {
                let img = flown6_image::open_image(f).expect("open");
                assert!(img.entry("[deleted]/mft/gone.txt").is_some());
                assert_eq!(
                    img.entry("[deleted]/notes/live.txt")
                        .expect("old path")
                        .path,
                    "[[deleted]]/notes/live.txt"
                );
                let c = verify_logical_container(f, &mut |_| {}, &AtomicBool::new(false))
                    .expect("verify");
                assert!(c.ok() && c.matched == 3, "{}: {c:?}", f.display());
                assert_eq!(c.list_sha256, overall, "{}", f.display());
            }
        }
    }

    /// IMG-5: an AFF4-L container is re-verified against the hashes stored inside it (also
    /// without its `.files.csv`); with a hash list, missing and extra files are named.
    #[test]
    fn aff4l_reverification_uses_in_container_hashes_and_names_missing_and_extra() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(src.join("o")).expect("mkdir");
        std::fs::write(src.join("o/a.txt"), b"a").expect("w");
        std::fs::write(src.join("o/b.txt"), b"bb").expect("w");
        let o = LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec!["o".into()],
                ..Part::default()
            }],
            d.path().join("l/L"),
        );
        let r = run(&o);
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let aff4 = d.path().join("l/L.aff4");
        let csv = d.path().join("l/L.files.csv");
        let check = || {
            verify_logical_container(&aff4, &mut |_| {}, &AtomicBool::new(false)).expect("verify")
        };
        // With the hash list: files compared with it and with the stored hashes.
        let c = check();
        assert!(
            c.ok() && c.matched == 2 && c.stored_checked == Some(2),
            "{c:?}"
        );
        assert_eq!(
            Some(c.list_sha256.as_str()),
            r.verification.image.as_ref().map(|h| h.sha256.as_str())
        );
        // Without it: the hashes inside the container are the list.
        let text = std::fs::read_to_string(&csv).expect("csv");
        std::fs::remove_file(&csv).expect("rm");
        let c = check();
        assert!(c.ok() && c.matched == 2 && c.compared(), "{c:?}");
        assert_eq!(c.list.as_deref(), Some("aff4:hash in the container"));
        // A list naming a file the container lacks, without one it has, and a wrong hash.
        let sha_b = {
            use sha2::Digest;
            crate::hash::hex(&sha2::Sha256::digest(b"bb"))
        };
        let edited: String = text
            .lines()
            .filter(|l| !l.starts_with("o/a.txt,"))
            .map(|l| format!("{}\n", l.replace(&sha_b, &"0".repeat(64))))
            .collect::<String>()
            + "o/gone.txt,1,,,,"
            + &"1".repeat(64)
            + ",,,,,\n";
        std::fs::write(&csv, edited).expect("w");
        let c = check();
        assert!(!c.ok());
        assert_eq!(c.missing, ["o/gone.txt"]);
        assert_eq!(c.unlisted, ["o/a.txt"]);
        assert_eq!(c.mismatched, ["o/b.txt"]);
        // The content itself still matches what the container stored for it.
        assert!(
            c.stored_mismatched.is_empty() && c.stored_checked == Some(2),
            "{c:?}"
        );
    }

    /// Names with `\` or invalid UTF-8 are acquired (Linux), stored escaped with their
    /// original bytes, and read back consistently from AFF4-L and zip.
    /// Not on macOS: APFS refuses names that are not valid UTF-8.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn odd_host_names_are_acquired_escaped() {
        use sha2::Digest;
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(src.join("sub/deeper")).expect("mkdir");
        let bad = std::ffi::OsStr::from_bytes(b"bad\xff.txt");
        let files: [(std::path::PathBuf, &[u8], &str); 5] = [
            (src.join("a\\b.txt"), b"backslash", "a%5Cb.txt~2"),
            (src.join(bad), b"invalid utf-8", "bad%FF.txt"),
            (src.join("normal 100%.txt"), b"normal", "normal 100%.txt"),
            (src.join("sub/deeper/n.txt"), b"nested", "sub/deeper/n.txt"),
            (src.join("sub").join(bad), b"nested bad", "sub/bad%FF.txt"),
        ];
        for (p, data, _) in &files {
            std::fs::write(p, data).expect("w");
        }
        // A literal name equal to an escaped one: keeps its name, the escaped one gets a suffix.
        std::fs::write(src.join("a%5Cb.txt"), b"literal").expect("w");
        let sha = |b: &[u8]| crate::hash::hex(&sha2::Sha256::digest(b));
        for c in [Container::Aff4l, Container::Zip] {
            let mut o = LogicalOptions::new(
                vec![Part {
                    source: src.clone(),
                    paths: vec![String::new()],
                    ..Part::default()
                }],
                d.path().join(format!("z/{}", c.as_str())),
            );
            o.container = c;
            let r = run(&o);
            assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
            let l = r.logical.as_ref().expect("logical");
            assert_eq!((l.files, l.skipped_total), (6, 0), "{:?}", l.skipped);
            assert_eq!(l.escaped_total, 3, "{:?}", l.escaped);
            assert!(
                l.escaped.iter().any(|x| x
                    == "a%5Cb.txt~2  <- ORIGINAL NAME \"a\\b.txt\" (bytes hex 615c622e747874)")
            );
            assert!(
                l.escaped
                    .iter()
                    .any(|x| x.starts_with("sub/bad%FF.txt  <- ")
                        && x.contains("7375622f626164ff2e747874"))
            );
            let target = r.target.files[0].clone();
            let img = flown6_image::open_image(Path::new(&target)).expect("open");
            let mut want: Vec<(String, String)> = files
                .iter()
                .map(|(_, data, name)| (name.to_string(), sha(data)))
                .collect();
            want.push(("a%5Cb.txt".into(), sha(b"literal")));
            for (name, h) in &want {
                let mut buf = Vec::new();
                img.open(name)
                    .unwrap_or_else(|e| panic!("{name}: {e}"))
                    .read_to_end(&mut buf)
                    .expect("read");
                assert_eq!(&sha(&buf), h, "{name}");
            }
            let csv = std::fs::read_to_string(Path::new(&target).with_extension("files.csv"))
                .expect("csv");
            assert!(
                csv.contains(",626164ff2e747874,bad\u{FFFD}.txt,\n"),
                "{csv}"
            );
            assert!(csv.contains(",615c622e747874,a\\b.txt,\n"), "{csv}");
            assert!(
                csv.lines()
                    .any(|x| x.starts_with("normal 100%.txt,") && x.ends_with(",,"))
            );
            if c == Container::Aff4l {
                let z = zip::ZipArchive::new(File::open(&target).expect("f")).expect("zip");
                let names: Vec<String> = z
                    .file_names()
                    .filter_map(|n| n.ok().map(|n| n.into_owned()))
                    .collect();
                assert!(
                    names.iter().any(|n| n == "a%255Cb.txt")
                        && names.iter().any(|n| n == "bad%25FF.txt"),
                    "{names:?}"
                );
                let mut z = z;
                let mut ttl = String::new();
                z.by_name("information.turtle")
                    .expect("ttl")
                    .read_to_string(&mut ttl)
                    .expect("read");
                assert!(
                    ttl.contains("flown6:originalNameBytes \"626164ff2e747874\""),
                    "{ttl}"
                );
                assert!(ttl.contains("flown6:originalName \"a\\\\b.txt\""), "{ttl}");
                assert_eq!(ttl.matches("flown6:nameEscaped").count(), 3);
            }
        }
        // Escaped names are also usable as a selection and in the view.
        let b = Browser::open(&src, None, None, &Default::default()).expect("open");
        let names: Vec<String> = b
            .list("")
            .expect("list")
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert!(names.contains(&"bad%FF.txt".to_string()), "{names:?}");
        let mut sk = Vec::new();
        let sel = b.collect(&["bad%FF.txt".into(), "a\\b.txt".into()], &mut sk);
        assert!(sk.is_empty(), "{sk:?}");
        let got: Vec<&str> = sel.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(got, ["a%5Cb.txt", "bad%FF.txt"]);
        let mut s = String::new();
        b.open_file("bad%FF.txt")
            .expect("open")
            .read_to_string(&mut s)
            .expect("r");
        assert_eq!(s, "invalid utf-8");
    }

    /// A file name with a newline survives AFF4-L (Turtle escapes are decoded when reading) and
    /// is printed escaped in the text report; a selected path that does not exist is listed
    /// under "Not acquired" with a warning, and a selection of only such paths names them.
    #[cfg(unix)]
    #[test]
    fn newline_names_and_missing_selections() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q");
        std::fs::create_dir_all(&src).expect("mkdir");
        std::fs::write(src.join("nl\nx.txt"), b"newline").expect("w");
        let mut o = LogicalOptions::new(
            vec![Part {
                source: src.clone(),
                paths: vec!["nl\nx.txt".into(), "nothere".into()],
                ..Part::default()
            }],
            d.path().join("out/nl"),
        );
        let r = run(&o);
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification.notes);
        let l = r.logical.as_ref().expect("logical");
        assert_eq!((l.files, l.skipped_total), (1, 1), "{:?}", l.skipped);
        assert!(l.skipped[0].ends_with(&format!("nothere: {}", crate::browse::NOT_FOUND)));
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("do not exist on the source"))
        );
        let txt = std::fs::read_to_string(d.path().join("out/nl.acquire.txt")).expect("txt");
        assert!(
            !txt.lines().any(|l| l == "x.txt" || l.starts_with("x.txt")),
            "{txt}"
        );
        let img = flown6_image::open_image(&d.path().join("out/nl.aff4")).expect("open");
        assert!(img.entries().iter().any(|e| e.path == "nl\nx.txt"));

        o.parts[0].paths = vec!["nothere".into()];
        o.target = d.path().join("out/none");
        let cancel = AtomicBool::new(false);
        let e = acquire_logical(
            &o,
            &mut |p| {
                Ok(Arc::new(Browser::open(
                    &p.source,
                    p.mount.as_deref(),
                    p.mode,
                    &Default::default(),
                )?))
            },
            &mut |_| {},
            &cancel,
        )
        .expect_err("nothing selected")
        .to_string();
        assert!(e.contains("nothere"), "{e}");
    }
}
