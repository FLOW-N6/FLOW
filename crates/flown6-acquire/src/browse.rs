//! Browse volumes and select files for a logical acquisition (ADR 0061).
//!
//! Two ways:
//! * **raw** – the volume (partition, drive, compound volume, also an existing image) is
//!   read block by block and opened with the file system readers from `flown6-image`. This also makes
//!   files readable that the running system locks (registry hives, `$MFT`, `pagefile.sys`), and
//!   deleted files appear under `[deleted]/`. Needs read permission on the device.
//! * **mounted** – via the operating system's file system from a mount point or folder.
//!   Works without administrator privileges, but only sees what the system hands out.
//!
//! Paths are relative to the root of the volume, separated by `/`, without a leading `/`.
//!
//! Versions (ADR 0064): read raw, every file appears at its original path, including
//! deleted ones and those from shadow copies. If a path has several versions (current, shadow copy,
//! deleted), the view shows one row with the number of versions; [`Browser::versions`]
//! returns them individually. Internally the versions keep their unique path
//! `[deleted]/<state>/<path>` (ADR 0026); they also end up under this path in the container.
//! Carved files have no path and are under [`CARVED_DIR`].
//!
//! Shadow copies of a device (NTFS volume) are read by [`Browser::load_snapshots`] after opening,
//! in the background: the tree shows the current state at once, the versions are added afterwards.

use crate::source::{Source, open_source};
use flown6_image::fs::{FileSystem, SnapshotInfo, Snapshots, VersionDiff};
use flown6_image::versions::{Compare, StateKind, compare, locate, split_state, version_order};
use flown6_image::{BlockDevice, Entry, ImageSource, ReadSeek};
use serde::Serialize;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Folder of the carved files in the view (they have no original path).
pub const CARVED_DIR: &str = "[carved]";

/// How a volume is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Raw,
    Host,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "raw" | "roh" => Some(Mode::Raw),
            "host" | "mount" | "eingehaengt" => Some(Mode::Host),
            _ => None,
        }
    }
}

/// An entry in a folder view.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub name: String,
    /// Path relative to the root.
    pub path: String,
    pub dir: bool,
    /// File: size; folder (raw): sum of all files below.
    pub size: u64,
    /// Folder: number of files below (only known raw).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// Not in the current state (file: the shown version; folder: nothing below).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// Kind of the shown version if not `current` ([`StateKind::as_str`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<&'static str>,
    /// File: number of further versions under the same path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<u32>,
    /// File: of those, the ones differing from the current state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub differs: Option<u32>,
}

/// A version of a file ([`Browser::versions`]).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    /// Unique path (for selecting and opening): the current path or `[deleted]/<state>/…`.
    pub path: String,
    /// [`StateKind::as_str`].
    pub state: &'static str,
    /// State in the file system (`vss-2`, `mft`, `usn` …); `None` for current.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Shadow copy: number and creation time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// Relation to the current state ([`Compare::as_str`]).
    pub compare: &'static str,
}

/// Progress of reading the shadow copies.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStatus {
    pub total: usize,
    pub done: usize,
    pub loading: bool,
    pub loaded: bool,
    /// Delivered versions.
    pub versions: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// What is known about a file for the acquisition.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileMeta {
    pub path: String,
    pub size: u64,
    pub mtime: Option<i64>,
    pub atime: Option<i64>,
    pub ctime: Option<i64>,
    pub btime: Option<i64>,
    /// Deleted (state, e.g. `unalloc`).
    pub deleted: Option<String>,
    pub attributes: Option<u32>,
    /// Actually allocated bytes (without sparse ranges), if known.
    pub allocated: Option<u64>,
    /// Inode / MFT record number in the source file system, if known.
    pub inode: Option<String>,
    /// Size recorded in the file system when it differs from the content read (deleted
    /// files whose content is not, or only partly, recoverable).
    pub recorded_size: Option<u64>,
    /// Read via the operating system only: the original path relative to the root as raw
    /// bytes (`/`-separated; Unix: the bytes of the name, Windows: WTF-8), set when at least
    /// one name had to be escaped in [`FileMeta::path`] (see [`escape_name`]).
    pub raw_path: Option<Vec<u8>>,
    /// Name of the alternate data stream (NTFS); the path then ends in `:<name>`.
    pub stream: Option<String>,
    /// An empty folder: no content, only its name and metadata.
    pub dir: bool,
}

impl From<&Entry> for FileMeta {
    fn from(e: &Entry) -> FileMeta {
        FileMeta {
            path: e.path.clone(),
            size: e.size,
            mtime: e.mtime,
            atime: e.atime,
            ctime: e.ctime,
            btime: e.btime,
            deleted: e.deleted.clone(),
            attributes: e.attributes,
            allocated: None,
            inode: e.inode.clone(),
            recorded_size: e.recorded_size,
            raw_path: None,
            stream: e.stream.clone(),
            dir: false,
        }
    }
}

enum Inner {
    Raw(Box<dyn ImageSource>),
    Host(PathBuf),
}

/// An opened volume for browsing and reading.
pub struct Browser {
    pub source: PathBuf,
    pub mode: Mode,
    /// Format chain (`ntfs`, `gpt+ext4,fat32`) or `folder`.
    pub kind: String,
    pub warnings: Vec<String>,
    inner: Inner,
    snaps: Option<Snaps>,
    /// Versions from shadow copies (`[deleted]/vss-<n>/…`), sorted; set after
    /// [`Browser::load_snapshots`].
    snap_versions: OnceLock<Vec<Entry>>,
    /// View by original path: without or with the versions from shadow copies.
    index: OnceLock<Vec<Item>>,
    index_full: OnceLock<Vec<Item>>,
    status: Mutex<SnapshotStatus>,
    /// Held by whoever is reading the shadow copies; a second caller waits for it.
    load_lock: Mutex<()>,
    /// Files read via the operating system whose access time could not be protected.
    atime: AtimeLog,
}

/// Shadow copies of a volume read raw; each is opened on first access.
struct Snaps {
    set: Snapshots,
    list: Vec<SnapshotInfo>,
    open: Vec<OnceLock<Result<Box<dyn FileSystem>, String>>>,
}

/// Reference to an entry: from `entries()` of the volume or from `snap_versions`.
#[derive(Debug, Clone, Copy)]
struct Item {
    snap: bool,
    idx: u32,
}

/// Original path and kind of an entry; carved ones under [`CARVED_DIR`].
fn origin(e: &Entry) -> (StateKind, Cow<'_, str>) {
    let (k, o) = locate(e);
    if k == StateKind::Carved {
        return (k, Cow::Owned(format!("{CARVED_DIR}/{o}")));
    }
    (k, o)
}

/// `[deleted]/vss-<n>/<path>` → (n, path).
fn snapshot_of(path: &str) -> Option<(usize, &str)> {
    let rest = path
        .strip_prefix(flown6_image::DELETED_DIR)?
        .strip_prefix("/vss-")?;
    let (n, p) = rest.split_once('/')?;
    Some((n.parse().ok()?, p))
}

/// A device as [`BlockDevice`]: always reads whole sectors (Windows requires that for devices)
/// and keeps the last block read, because file system readers often read small pieces one after
/// another.
pub struct SourceDevice {
    src: Mutex<(Box<dyn Source>, u64, Vec<u8>)>,
    size: u64,
    sector: u64,
}

const CACHE_BLOCK: u64 = 256 * 1024;

impl SourceDevice {
    pub fn new(src: Box<dyn Source>) -> SourceDevice {
        let size = src.size();
        let sector = u64::from(src.sector_size().max(512));
        SourceDevice {
            src: Mutex::new((src, u64::MAX, Vec::new())),
            size,
            sector,
        }
    }

    /// Runs `f` on the source itself (reopen, direct reading). The cached block stays valid:
    /// the data of the device does not change.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut dyn Source) -> R) -> R {
        let mut g = self.src.lock().unwrap_or_else(|p| p.into_inner());
        f(g.0.as_mut())
    }

    pub fn info(&self) -> crate::source::SourceInfo {
        self.with(|s| s.info().clone())
    }

    pub fn into_inner(self) -> Box<dyn Source> {
        self.src.into_inner().unwrap_or_else(|p| p.into_inner()).0
    }

    /// Reads `[offset, offset + want)` directly, aligned to whole sectors.
    fn read_direct(
        &self,
        src: &mut dyn Source,
        offset: u64,
        want: u64,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        // Already aligned (the normal case when reading files): without an intermediate buffer.
        if offset.is_multiple_of(self.sector) && want.is_multiple_of(self.sector) {
            src.read_at(offset, &mut buf[..want as usize])?;
            return Ok(want as usize);
        }
        let start = offset / self.sector * self.sector;
        let end = (offset + want).div_ceil(self.sector) * self.sector;
        let end = end.min(self.size.div_ceil(self.sector) * self.sector);
        let mut tmp = vec![0u8; (end - start) as usize];
        read_tail_safe(src, start, &mut tmp, self.size)?;
        let from = (offset - start) as usize;
        buf[..want as usize].copy_from_slice(&tmp[from..from + want as usize]);
        Ok(want as usize)
    }
}

impl BlockDevice for SourceDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let mut g = self
            .src
            .lock()
            .map_err(|_| io::Error::other("lock poisoned"))?;
        let (src, cached_at, cache) = &mut *g;
        let want = (buf.len() as u64).min(self.size - offset);
        // Large reads directly (aligned to sectors), small ones via the block cache.
        if want >= CACHE_BLOCK {
            return self.read_direct(src.as_mut(), offset, want, buf);
        }
        let block = offset / CACHE_BLOCK * CACHE_BLOCK;
        if *cached_at != block {
            let len = CACHE_BLOCK.min(self.size - block);
            let len = len.div_ceil(self.sector) * self.sector;
            cache.resize(len as usize, 0);
            if read_tail_safe(src.as_mut(), block, cache, self.size).is_err() {
                // A bad sector somewhere in the block must not fail reads of the good sectors
                // next to it (rescue reads sector by sector): read just the requested range.
                *cached_at = u64::MAX;
                return self.read_direct(src.as_mut(), offset, want, buf);
            }
            *cached_at = block;
        }
        let from = (offset - block) as usize;
        let n = (want as usize).min(cache.len() - from);
        buf[..n].copy_from_slice(&cache[from..from + n]);
        Ok(n)
    }
}

/// Reads `buf` from `offset`; if the range extends beyond the device end (last partial sector), the
/// missing bytes are filled with zeros.
fn read_tail_safe(src: &mut dyn Source, offset: u64, buf: &mut [u8], size: u64) -> io::Result<()> {
    if offset + buf.len() as u64 <= size {
        return src.read_at(offset, buf);
    }
    let have = size.saturating_sub(offset) as usize;
    buf[have..].fill(0);
    if have > 0 {
        src.read_at(offset, &mut buf[..have])?;
    }
    Ok(())
}

impl Browser {
    /// Opens `source`: a folder is read mounted, a device or image raw. If
    /// raw reading fails (no permission, unknown file system) and `mount` is given, it is
    /// read via the mount point. `prefer` forces a way.
    pub fn open(
        source: &Path,
        mount: Option<&Path>,
        prefer: Option<Mode>,
        keys: &flown6_image::crypt::Keys,
    ) -> io::Result<Browser> {
        if source.is_dir() || prefer == Some(Mode::Host) {
            let root = if source.is_dir() {
                source.to_path_buf()
            } else {
                mount.map(Path::to_path_buf).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "The volume is not mounted – readable raw only",
                    )
                })?
            };
            return Ok(Browser::host(source, &root, Vec::new()));
        }
        match Browser::raw(source, keys) {
            Ok(b) if !b.is_empty_raw() || mount.is_none() => Ok(b),
            Ok(b) => {
                let mut w = b.warnings;
                w.push(
                    "No file system found in raw mode – reading goes through the mounted volume."
                        .into(),
                );
                Ok(Browser::host(source, mount.unwrap_or(source), w))
            }
            Err(e) => match mount {
                Some(m) if prefer != Some(Mode::Raw) => Ok(Browser::host(
                    source,
                    m,
                    vec![format!(
                        "Not readable raw ({e}) – reading goes through the mounted volume; locked files are then missing."
                    )],
                )),
                _ => Err(e),
            },
        }
    }

    fn host(source: &Path, root: &Path, warnings: Vec<String>) -> Browser {
        Browser {
            source: source.to_path_buf(),
            mode: Mode::Host,
            kind: "folder".into(),
            warnings,
            inner: Inner::Host(root.to_path_buf()),
            snaps: None,
            snap_versions: OnceLock::new(),
            index: OnceLock::new(),
            index_full: OnceLock::new(),
            status: Mutex::new(SnapshotStatus::default()),
            load_lock: Mutex::new(()),
            atime: AtimeLog::default(),
        }
    }

    fn raw(source: &Path, keys: &flown6_image::crypt::Keys) -> io::Result<Browser> {
        let opts = flown6_image::OpenOptions {
            keys: keys.clone(),
            skip_nested: true,
            // A device is usually a running system: only its current state. Shadow copies
            // of an image stay visible (there they are traces).
            skip_snapshots: crate::logical::is_device(source),
            ..Default::default()
        };
        // Image files (E01, AFF4, AFF4-L, AD1, zip, …) with all readers from flown6-image;
        // devices block by block with aligned reads.
        if !crate::logical::is_device(source) && source.is_file() {
            let vs = flown6_image::open_image_opts(source, &opts, &mut |_| {})
                .map_err(|e| io::Error::other(e.to_string()))?;
            return Ok(Browser::raw_from(source, vs, None));
        }
        let dev: Arc<dyn BlockDevice> = Arc::new(SourceDevice::new(open_source(source)?));
        Browser::on_device(source, dev, &opts)
    }

    /// Opens a device raw; shadow copies of an NTFS volume are only registered (catalog)
    /// and read only when expanded.
    pub(crate) fn on_device(
        source: &Path,
        dev: Arc<dyn BlockDevice>,
        opts: &flown6_image::OpenOptions,
    ) -> io::Result<Browser> {
        let snaps = Snapshots::read(dev.clone()).map(|set| {
            let list = set.list();
            Snaps {
                open: list.iter().map(|_| OnceLock::new()).collect(),
                list,
                set,
            }
        });
        let vs =
            flown6_image::VolumeSource::open_opts(dev, "device", Vec::new(), opts, &mut |_| {})
                .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Browser::raw_from(
            source,
            flown6_image::with_real_names(Box::new(vs)),
            snaps,
        ))
    }

    fn raw_from(source: &Path, vs: Box<dyn ImageSource>, snaps: Option<Snaps>) -> Browser {
        let mut warnings = vs.warnings();
        for v in vs.encrypted() {
            if !v.unlocked {
                warnings.push(format!(
                    "Encrypted volume {} ({}) – unlock it to browse",
                    v.name, v.label
                ));
            }
        }
        let kind = vs.kind();
        Browser {
            source: source.to_path_buf(),
            mode: Mode::Raw,
            kind: kind.strip_prefix("device+").unwrap_or(&kind).to_string(),
            warnings,
            status: Mutex::new(SnapshotStatus {
                total: snaps.as_ref().map_or(0, |s| s.list.len()),
                ..Default::default()
            }),
            inner: Inner::Raw(vs),
            snaps,
            snap_versions: OnceLock::new(),
            index: OnceLock::new(),
            index_full: OnceLock::new(),
            load_lock: Mutex::new(()),
            atime: AtimeLog::default(),
        }
    }

    /// Notes of the source that only came up while reading (damage of an image is found when the
    /// damaged part is read); those from opening are in `warnings`.
    pub fn late_warnings(&self) -> Vec<String> {
        match &self.inner {
            Inner::Raw(s) => {
                let mut w = s.warnings();
                w.retain(|x| !self.warnings.contains(x));
                w
            }
            Inner::Host(_) => Vec::new(),
        }
    }

    fn is_empty_raw(&self) -> bool {
        matches!(&self.inner, Inner::Raw(s) if s.entries().is_empty())
    }

    /// Root in the host file system (read mounted).
    pub fn host_root(&self) -> Option<&Path> {
        match &self.inner {
            Inner::Host(p) => Some(p),
            Inner::Raw(_) => None,
        }
    }

    /// Entries of a folder (`""` = root): folders first, then files, each by name.
    /// Read raw by original path, versions grouped.
    pub fn list(&self, dir: &str) -> io::Result<Vec<Node>> {
        let dir = dir.trim_matches('/');
        let mut out = match &self.inner {
            Inner::Raw(_) => self.list_index(dir),
            Inner::Host(root) => list_host(root, dir)?,
        };
        sort_nodes(&mut out);
        Ok(out)
    }

    /// Shadow copies of the volume (empty if none or not read raw).
    pub fn snapshots(&self) -> &[SnapshotInfo] {
        self.snaps.as_ref().map_or(&[], |s| &s.list)
    }

    /// Progress of reading the shadow copies.
    pub fn snapshot_status(&self) -> SnapshotStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Reads the shadow copies (newest first) and adds their versions to the view.
    /// Takes minutes on a system volume; meant for a background thread. If another thread is
    /// reading right now, the call waits until it is done; afterwards it returns at once.
    pub fn load_snapshots(&self) {
        let Some(s) = &self.snaps else { return };
        let Inner::Raw(src) = &self.inner else { return };
        let Ok(_guard) = self.load_lock.lock() else {
            return;
        };
        {
            let Ok(mut st) = self.status.lock() else {
                return;
            };
            if st.loaded {
                return;
            }
            st.loading = true;
        }
        let mut diff = VersionDiff::new(src.entries());
        let mut out: Vec<Entry> = Vec::new();
        let mut errors = Vec::new();
        for (i, info) in s.list.iter().enumerate().rev() {
            let failed = |e: &dyn std::fmt::Display| format!("Shadow copy {}: {e}", info.number);
            match s.open[i].get() {
                // Already fully opened: compare from it.
                Some(Ok(fs)) => out.extend(diff.add(info.number, fs.entries())),
                Some(Err(e)) => errors.push(failed(e)),
                // Otherwise only the versions and a reader for them: the full index of every old
                // state would stay in memory for all shadow copies at once (with millions
                // of files per shadow copy hundreds of MiB).
                None => match s.set.versions(info.number, &mut diff) {
                    Ok((add, fs)) => {
                        out.extend(add);
                        let _ = s.open[i].set(Ok(fs));
                    }
                    Err(e) => {
                        errors.push(failed(&e));
                        let _ = s.open[i].set(Err(e.to_string()));
                    }
                },
            }
            if let Ok(mut st) = self.status.lock() {
                st.done += 1;
                st.versions = out.len();
            }
        }
        let out = flown6_image::finalize_entries(out);
        let n = out.len();
        let _ = self.snap_versions.set(out);
        let _ = self.index_full.get_or_init(|| self.build_index(true));
        if let Ok(mut st) = self.status.lock() {
            st.loading = false;
            st.loaded = true;
            st.versions = n;
            st.errors = errors;
        }
    }

    /// File system in the state of shadow copy `n`; opened on first access.
    fn snapshot(&self, n: usize) -> io::Result<&dyn FileSystem> {
        let s = self.snaps.as_ref().ok_or_else(|| no_snapshot(n))?;
        let i = s
            .list
            .iter()
            .position(|x| x.number == n)
            .ok_or_else(|| no_snapshot(n))?;
        match s.open[i].get_or_init(|| s.set.open(n).map_err(|e| e.to_string())) {
            Ok(fs) => Ok(fs.as_ref()),
            Err(e) => Err(io::Error::other(format!("Shadow copy {n}: {e}"))),
        }
    }

    /// The entry an index item points to. Items are only built over raw sources and loaded
    /// versions; one that points nowhere (a bug, never caused by data) gives an empty entry
    /// instead of a panic.
    fn entry(&self, it: Item) -> &Entry {
        static NONE: OnceLock<Entry> = OnceLock::new();
        self.try_entry(it)
            .unwrap_or_else(|| NONE.get_or_init(Entry::default))
    }

    fn try_entry(&self, it: Item) -> Option<&Entry> {
        if it.snap {
            self.snap_versions.get()?.get(it.idx as usize)
        } else {
            match &self.inner {
                Inner::Raw(src) => src.entries().get(it.idx as usize),
                Inner::Host(_) => None,
            }
        }
    }

    /// View by original path; after loading the shadow copies with their versions.
    fn items(&self) -> &[Item] {
        if let Some(i) = self.index_full.get() {
            return i;
        }
        self.index.get_or_init(|| self.build_index(false))
    }

    fn build_index(&self, with_snaps: bool) -> Vec<Item> {
        let base = match &self.inner {
            Inner::Raw(src) => src.entries().len(),
            Inner::Host(_) => 0,
        };
        let snaps = if with_snaps {
            self.snap_versions.get().map_or(0, Vec::len)
        } else {
            0
        };
        let mut v: Vec<Item> = (0..base)
            .map(|i| Item {
                snap: false,
                idx: i as u32,
            })
            .chain((0..snaps).map(|i| Item {
                snap: true,
                idx: i as u32,
            }))
            .collect();
        v.sort_by(|a, b| {
            let (ea, eb) = (self.entry(*a), self.entry(*b));
            let ((ka, oa), (kb, ob)) = (origin(ea), origin(eb));
            oa.cmp(&ob)
                .then_with(|| version_order(ka).cmp(&version_order(kb)))
                .then_with(|| ea.path.cmp(&eb.path))
        });
        v
    }

    /// Entries with original path exactly `p`.
    fn exact(&self, p: &str) -> &[Item] {
        let items = self.items();
        let start = items.partition_point(|it| origin(self.entry(*it)).1.as_ref() < p);
        let len = items[start..]
            .iter()
            .take_while(|it| origin(self.entry(**it)).1 == p)
            .count();
        &items[start..start + len]
    }

    /// Entries below the folder `p` (`""` = everything). Between `p` and `p/…` other paths may
    /// lie (`p b`, `p.txt`), hence separate from [`Browser::exact`].
    fn below(&self, p: &str) -> &[Item] {
        let items = self.items();
        if p.is_empty() {
            return items;
        }
        let prefix = format!("{p}/");
        let start =
            items.partition_point(|it| origin(self.entry(*it)).1.as_ref() < prefix.as_str());
        let len = items[start..]
            .iter()
            .take_while(|it| origin(self.entry(**it)).1.starts_with(&prefix))
            .count();
        &items[start..start + len]
    }

    fn list_index(&self, dir: &str) -> Vec<Node> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let items = self.below(dir);
        let mut out: Vec<Node> = Vec::new();
        // Folder: whether something below it exists currently.
        let mut current_below: Vec<bool> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            let e = self.entry(items[i]);
            let (kind, orig) = origin(e);
            let Some(rest) = orig.strip_prefix(prefix.as_str()) else {
                i += 1;
                continue;
            };
            // All versions of the same path are adjacent, the shown one first.
            let mut j = i + 1;
            while j < items.len() && origin(self.entry(items[j])).1 == orig {
                j += 1;
            }
            let group = &items[i..j];
            match rest.find('/') {
                Some(k) => {
                    let name = &rest[..k];
                    let cur = kind == StateKind::Current;
                    match out.last_mut() {
                        Some(n) if n.dir && n.name == name => {
                            n.size += e.size;
                            n.files = Some(n.files.unwrap_or(0) + 1);
                            n.mtime = n.mtime.max(e.mtime);
                            if let Some(c) = current_below.last_mut() {
                                *c |= cur;
                            }
                        }
                        _ => {
                            out.push(Node {
                                name: name.to_string(),
                                path: format!("{prefix}{name}"),
                                dir: true,
                                size: e.size,
                                files: Some(1),
                                mtime: e.mtime,
                                deleted: false,
                                state: None,
                                versions: None,
                                differs: None,
                            });
                            current_below.push(cur);
                        }
                    }
                }
                None if !rest.is_empty() => {
                    let (versions, differs) = self.stack(group);
                    out.push(Node {
                        name: rest.to_string(),
                        path: orig.into_owned(),
                        dir: false,
                        size: e.size,
                        files: None,
                        mtime: e.mtime,
                        deleted: kind != StateKind::Current,
                        state: (kind != StateKind::Current).then_some(kind.as_str()),
                        versions: (versions > 0).then_some(versions),
                        differs: (differs > 0).then_some(differs),
                    });
                    current_below.push(true);
                }
                None => {}
            }
            i = j;
        }
        // A folder can be interrupted by a path of the same name with an extension; merge duplicate
        // folders.
        let mut merged: Vec<Node> = Vec::with_capacity(out.len());
        for (n, cur) in out.into_iter().zip(current_below) {
            if n.dir
                && let Some(m) = merged.iter_mut().rev().find(|m| m.dir && m.name == n.name)
            {
                m.size += n.size;
                m.files = Some(m.files.unwrap_or(0) + n.files.unwrap_or(0));
                m.mtime = m.mtime.max(n.mtime);
                m.deleted &= !cur;
                continue;
            }
            let mut n = n;
            if n.dir {
                n.deleted = !cur;
            }
            merged.push(n);
        }
        // Empty folders of a logical container: they exist, whatever else has their name below it.
        for f in self.empty_folders() {
            let Some(name) = f
                .path
                .strip_prefix(prefix.as_str())
                .and_then(|r| r.split('/').next())
                .filter(|n| !n.is_empty())
            else {
                continue;
            };
            if let Some(n) = merged.iter_mut().find(|n| n.dir && n.name == name) {
                n.deleted = false;
                continue;
            }
            let path = format!("{prefix}{name}");
            merged.push(Node {
                name: name.to_string(),
                dir: true,
                size: 0,
                files: Some(0),
                mtime: f.mtime.filter(|_| path == f.path),
                path,
                deleted: false,
                state: None,
                versions: None,
                differs: None,
            });
        }
        merged
    }

    fn empty_folders(&self) -> &[Entry] {
        match &self.inner {
            Inner::Raw(src) => src.empty_folders(),
            Inner::Host(_) => &[],
        }
    }

    /// Further versions and differing ones in a group (first = shown).
    fn stack(&self, group: &[Item]) -> (u32, u32) {
        let first = self.entry(group[0]);
        let cur =
            (locate(first).0 == StateKind::Current).then_some((first.size, first.mtime, None));
        let mut differs = 0;
        for it in &group[1..] {
            let e = self.entry(*it);
            if compare(locate(e).0, (e.size, e.mtime, None), cur) == Compare::Differs {
                differs += 1;
            }
        }
        ((group.len() - 1) as u32, differs)
    }

    /// All versions of the file with original path `path`, the shown one first.
    pub fn versions(&self, path: &str) -> Vec<Version> {
        let path = path.trim_matches('/');
        let items: Vec<&Entry> = self.exact(path).iter().map(|it| self.entry(*it)).collect();
        let cur = items
            .iter()
            .find(|e| locate(e).0 == StateKind::Current)
            .map(|e| (e.size, e.mtime, None));
        items
            .iter()
            .map(|e| {
                let (kind, _) = locate(e);
                let snap = match kind {
                    StateKind::Snapshot(n) => Some(n),
                    _ => None,
                };
                Version {
                    path: e.path.clone(),
                    state: kind.as_str(),
                    source: e
                        .deleted
                        .clone()
                        .or_else(|| split_state(&e.path).0.map(str::to_string)),
                    snapshot: snap,
                    created: snap.and_then(|n| {
                        self.snapshots()
                            .iter()
                            .find(|i| i.number == n)
                            .and_then(|i| i.created)
                    }),
                    size: e.size,
                    mtime: e.mtime,
                    compare: if kind == StateKind::Current {
                        Compare::Same.as_str()
                    } else {
                        compare(kind, (e.size, e.mtime, None), cur).as_str()
                    },
                }
            })
            .collect()
    }
}

fn no_snapshot(n: usize) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("no shadow copy {n}"))
}

/// Folders first, then files, each by name.
fn sort_nodes(out: &mut [Node]) {
    out.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

impl Browser {
    /// All files below the selected paths (files or folders; `""` = everything), each once,
    /// sorted, with all versions; also alternate data streams (as `path:stream`) and empty folders
    /// ([`FileMeta::dir`]) as far as the source has them. Unreadable folders (mounted) end up in `skipped`.
    pub fn collect(&self, selection: &[String], skipped: &mut Vec<String>) -> Vec<FileMeta> {
        self.collect_with(selection, skipped, true)
    }

    /// Like [`Browser::collect`]; `versions = false` takes only the current state for folders and
    /// files. Individually selected versions (`[deleted]/…`) always come along, carved files only
    /// if [`CARVED_DIR`] or a path in it is selected; bare names (without content) only individually.
    pub fn collect_with(
        &self,
        selection: &[String],
        skipped: &mut Vec<String>,
        versions: bool,
    ) -> Vec<FileMeta> {
        let mut out: Vec<FileMeta> = Vec::new();
        for sel in selection {
            let sel = sel.trim_matches('/');
            match &self.inner {
                Inner::Raw(_) => {
                    // A single version via its unique path.
                    if split_state(sel).0.is_some() {
                        match self.find(sel) {
                            Some(e) => out.push(self.meta(e)),
                            None => skipped.push(format!("{sel}: {NOT_FOUND}")),
                        }
                        continue;
                    }
                    let carved = sel == CARVED_DIR || sel.starts_with(&format!("{CARVED_DIR}/"));
                    let exact = if sel.is_empty() {
                        &[][..]
                    } else {
                        self.exact(sel)
                    };
                    let below = self.below(sel);
                    let known = out.len();
                    out.extend(self.empty_folders().iter().filter_map(|f| {
                        let r = f.path.strip_prefix(sel)?;
                        let inside = sel.is_empty() || r.is_empty() || r.starts_with('/');
                        inside.then(|| FileMeta {
                            dir: true,
                            ..FileMeta::from(f)
                        })
                    }));
                    // A selection that names nothing on the volume is never dropped silently.
                    if !sel.is_empty() && exact.is_empty() && below.is_empty() && out.len() == known
                    {
                        skipped.push(format!("{sel}: {NOT_FOUND}"));
                        continue;
                    }
                    for it in exact.iter().chain(below) {
                        let e = self.entry(*it);
                        let take = match locate(e).0 {
                            StateKind::Current => true,
                            StateKind::Carved => carved,
                            StateKind::NameOnly => {
                                // No content to acquire, but the acquisition must show what it
                                // left out (the name, recorded size and times stay in the source).
                                skipped.push(format!(
                                    "{}: deleted, name only without content{} (not acquired)",
                                    e.path,
                                    e.recorded_size
                                        .map(|n| format!(", recorded size {n} bytes"))
                                        .unwrap_or_default()
                                ));
                                false
                            }
                            _ => versions,
                        };
                        if take {
                            out.push(self.meta(e));
                        }
                    }
                }
                Inner::Host(root) => walk_host(root, sel, &mut out, skipped),
            }
        }
        out.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.raw_path.cmp(&b.raw_path))
        });
        // A literal `a%5Cb` and an escaped `a\b` share the path, not the raw bytes: both stay.
        out.dedup_by(|a, b| a.path == b.path && a.raw_path == b.raw_path);
        out
    }

    fn meta(&self, e: &Entry) -> FileMeta {
        let mut m = FileMeta::from(e);
        m.allocated = self.allocated(&e.path);
        m
    }

    /// Entry via its unique path.
    fn find(&self, path: &str) -> Option<&Entry> {
        let Inner::Raw(src) = &self.inner else {
            return None;
        };
        if let Some(e) = src.entry(path) {
            return Some(e);
        }
        let v = self.snap_versions.get()?;
        v.binary_search_by(|x| x.path.as_str().cmp(path))
            .ok()
            .map(|i| &v[i])
    }

    /// Version from a shadow copy of this device (not from `entries()` of the volume).
    fn snapshot_version<'a>(&self, path: &'a str) -> Option<(usize, &'a str)> {
        let v = self.snap_versions.get()?;
        v.binary_search_by(|x| x.path.as_str().cmp(path)).ok()?;
        snapshot_of(path)
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        if let Some((n, rest)) = self.snapshot_version(path) {
            return self.snapshot(n).ok()?.allocated(rest);
        }
        match &self.inner {
            Inner::Raw(src) => src.allocated(path),
            Inner::Host(_) => None,
        }
    }

    /// Files read via the operating system so far whose last-access time could not be protected:
    /// (count, first reason). `None` if all were protected (or none was read that way).
    pub fn atime_unprotected(&self) -> Option<(u64, String)> {
        let n = self.atime.count.load(std::sync::atomic::Ordering::Relaxed);
        (n > 0).then(|| (n, self.atime.reason.get().cloned().unwrap_or_default()))
    }

    /// Opens a file returned by [`Browser::collect`]. Files read via the operating system
    /// whose name was escaped are opened via their raw path, never via the escaped one.
    pub fn open_meta(&self, m: &FileMeta) -> io::Result<Box<dyn ReadSeek + '_>> {
        #[cfg(windows)]
        if let (Inner::Host(root), Some(raw), Some(_)) = (&self.inner, &m.raw_path, &m.stream) {
            // File and stream names hold no `:` on Windows.
            let at = raw.iter().rposition(|b| *b == b':').unwrap_or(raw.len());
            let part = |b: Option<&[u8]>| {
                b.and_then(os_from_bytes).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "raw path not decodable")
                })
            };
            let (base, name) = (part(raw.get(..at))?, part(raw.get(at + 1..))?);
            let p = crate::ads::stream_path(&root.join(base), &name);
            return Ok(Box::new(open_host_file(&p, &self.atime)?));
        }
        if let (Inner::Host(root), Some(raw)) = (&self.inner, &m.raw_path) {
            let rel = os_from_bytes(raw).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "raw path not decodable")
            })?;
            return Ok(Box::new(open_host_file(&root.join(rel), &self.atime)?));
        }
        self.open_file(&m.path)
    }

    /// Opens a file for reading (unique path, as returned by [`Browser::collect`]).
    pub fn open_file(&self, path: &str) -> io::Result<Box<dyn ReadSeek + '_>> {
        if let Some((n, rest)) = self.snapshot_version(path) {
            return self
                .snapshot(n)?
                .open(rest)
                .map_err(|e| io::Error::other(e.to_string()));
        }
        match &self.inner {
            Inner::Raw(src) => src.open(path).map_err(|e| io::Error::other(e.to_string())),
            Inner::Host(root) => {
                #[cfg(windows)]
                if let Some((base, name)) = split_stream(path) {
                    let base = host_path(root, base)?;
                    let name = crate::ads::streams(&base, true)?
                        .into_iter()
                        .map(|s| s.name)
                        .find(|n| stream_name(n) == name)
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::NotFound, format!("no stream {name}"))
                        })?;
                    let p = crate::ads::stream_path(&base, &name);
                    return Ok(Box::new(open_host_file(&p, &self.atime)?));
                }
                let p = host_path(root, path)?;
                Ok(Box::new(open_host_file(&p, &self.atime)?))
            }
        }
    }
}

/// Files of the running system opened without protection of their last-access time (count and
/// the first reason), for a note in the report.
#[derive(Debug, Default)]
pub(crate) struct AtimeLog {
    count: std::sync::atomic::AtomicU64,
    reason: OnceLock<String>,
}

impl AtimeLog {
    fn note(&self, reason: impl FnOnce() -> String) {
        self.count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.reason.get_or_init(reason);
    }
}

/// Opens a file of the running system for reading, preserving its last-access time where the
/// system allows it; when it does not, the file is still read and `log` counts it.
///
/// - Linux: `O_NOATIME` (only for own files or root; otherwise opened normally and counted).
/// - Windows: opened with `FILE_WRITE_ATTRIBUTES` in addition to reading, then
///   `SetFileTime` with last-access `0xFFFFFFFF/0xFFFFFFFF`, the documented way to keep
///   operations on this handle from updating the last-access time; no timestamp is written. If
///   that access is denied (ACL, read-only medium) or the call fails, opened normally and counted.
/// - macOS and other Unix: no per-file switch exists; counted (the mount options decide).
///
/// Unix: without following a symlink and without blocking on a FIFO (the file may have been
/// replaced since listing).
fn open_host_file(p: &Path, log: &AtimeLog) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let open = |extra: libc::c_int| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | extra)
                .open(p)
        };
        #[cfg(target_os = "linux")]
        let f = match open(libc::O_NOATIME) {
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                let f = open(0)?;
                log.note(|| {
                    "O_NOATIME not permitted (file of another user; acquire as root to preserve \
                     access times)"
                        .into()
                });
                f
            }
            r => r?,
        };
        #[cfg(not(target_os = "linux"))]
        let f = {
            let f = open(0)?;
            log.note(|| {
                "no per-file protection of the access time on this system (the mount options \
                 decide, e.g. noatime)"
                    .into()
            });
            f
        };
        if !f.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file (special file)",
            ));
        }
        Ok(f)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_GENERIC_READ, FILE_WRITE_ATTRIBUTES, SetFileTime,
        };
        match std::fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES)
            .open(p)
        {
            Ok(f) => {
                let keep = FILETIME {
                    dwLowDateTime: u32::MAX,
                    dwHighDateTime: u32::MAX,
                };
                // SAFETY: the handle is open and valid for the lifetime of `f`; null pointers
                // leave creation and write time untouched, `keep` is a valid FILETIME.
                let ok = unsafe {
                    SetFileTime(f.as_raw_handle(), std::ptr::null(), &keep, std::ptr::null())
                };
                if ok == 0 {
                    let e = io::Error::last_os_error();
                    log.note(|| format!("SetFileTime to keep the access time failed ({e})"));
                }
                Ok(f)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
            Err(e) => {
                let f = std::fs::File::open(p)?;
                log.note(|| format!("no attribute access to keep the access time ({e})"));
                Ok(f)
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        log.note(|| "no protection of the access time on this system".into());
        std::fs::File::open(p)
    }
}

/// `path:stream` → (path, stream): on Windows no file or folder name holds a `:`.
#[cfg(windows)]
fn split_stream(path: &str) -> Option<(&str, &str)> {
    let (base, name) = path.rsplit_once(':')?;
    (!name.is_empty() && !name.contains('/')).then_some((base, name))
}

/// Name of a data stream in a path: like [`escape_name`], but `[deleted]` is an ordinary name.
#[cfg(windows)]
fn stream_name(n: &OsStr) -> String {
    match n.to_str() {
        Some(s) => s.to_string(),
        None => escape_name(n).0,
    }
}

/// Path in the host file system; `..` and absolute paths are rejected. A segment that does
/// not exist literally but contains `%` is tried percent-decoded ([`unescape_name`]).
fn host_path(root: &Path, rel: &str) -> io::Result<PathBuf> {
    host_resolve(root, rel).map(|(p, _)| p)
}

/// Like [`host_path`], plus the names of the segments as found on disk.
fn host_resolve(root: &Path, rel: &str) -> io::Result<(PathBuf, Vec<OsString>)> {
    let mut p = root.to_path_buf();
    let mut names = Vec::new();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        // `\` is a separator only on Windows; on Unix it is an ordinary name character.
        if seg == "." || seg == ".." || cfg!(windows) && (seg.contains('\\') || seg.contains(':')) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid path: {rel}"),
            ));
        }
        let there = |n: &OsStr| std::fs::symlink_metadata(p.join(n)).is_ok();
        // `[[deleted]]` always means a real `[deleted]` if there is one: the folder view shows a
        // real `[[deleted]]` next to it in one more pair of brackets.
        let bracketed = flown6_image::versions::source_name(seg).is_some();
        let name = match unescape_name(seg) {
            Some(u) if !there(OsStr::new(seg)) || bracketed && there(&u) => u,
            _ => OsString::from(seg),
        };
        p.push(&name);
        names.push(name);
    }
    Ok((p, names))
}

/// Name of a host file as a path segment: `(segment, escaped)`.
///
/// Paths in the view and in the containers are UTF-8 with `/` as separator, and readers also
/// treat `\` as a separator. A name that is not valid UTF-8 (Unix bytes; Windows: unpaired
/// UTF-16 surrogates, as WTF-8 bytes) or contains `\` is therefore percent-escaped: each
/// invalid byte becomes `%XX`, `\` becomes `%5C` and `%` becomes `%25`; everything else stays.
/// Other names are taken unchanged (also with `%`), except a real `[deleted]`: it becomes
/// `[[deleted]]`, because `[deleted]/` is FLOW's tree of deleted files
/// ([`flown6_image::versions::real_name`]). The escaping is reversible
/// ([`unescape_name`]); the raw bytes are kept in [`FileMeta::raw_path`].
pub fn escape_name(name: &OsStr) -> (String, bool) {
    if let Some(s) = name.to_str()
        && !s.contains('\\')
    {
        return match flown6_image::versions::real_name(s) {
            Some(n) => (n, true),
            None => (s.to_string(), false),
        };
    }
    let mut out = String::new();
    for chunk in name.as_encoded_bytes().utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '%' => out.push_str("%25"),
                '\\' => out.push_str("%5C"),
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    (out, true)
}

/// Reverses [`escape_name`]; `None` if `s` is not `[[deleted]]` and has no valid `%XX`, or the
/// bytes are no valid name on this system.
pub fn unescape_name(s: &str) -> Option<OsString> {
    if let Some(n) = flown6_image::versions::source_name(s) {
        return Some(OsString::from(n));
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut any = false;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(&[h, l]) = b.get(i + 1..i + 3)
            && h.is_ascii_hexdigit()
            && l.is_ascii_hexdigit()
        {
            let v = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            out.push(v(h) << 4 | v(l));
            any = true;
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    if any { os_from_bytes(&out) } else { None }
}

/// Platform string from its encoded bytes (Unix: any bytes; Windows: WTF-8).
fn os_from_bytes(b: &[u8]) -> Option<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(OsString::from_vec(b.to_vec()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        Some(OsString::from_wide(&wtf8_to_utf16(b)?))
    }
    #[cfg(not(any(unix, windows)))]
    {
        String::from_utf8(b.to_vec()).ok().map(OsString::from)
    }
}

/// WTF-8 (UTF-8 that may also encode surrogates) to UTF-16 units.
#[cfg_attr(not(windows), allow(dead_code))]
fn wtf8_to_utf16(b: &[u8]) -> Option<Vec<u16>> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let (len, init) = match c {
            0x00..=0x7f => (1, u32::from(c)),
            0xc2..=0xdf => (2, u32::from(c & 0x1f)),
            0xe0..=0xef => (3, u32::from(c & 0x0f)),
            0xf0..=0xf4 => (4, u32::from(c & 0x07)),
            _ => return None,
        };
        let mut cp = init;
        for k in 1..len {
            let t = *b.get(i + k)?;
            if t & 0xc0 != 0x80 {
                return None;
            }
            cp = (cp << 6) | u32::from(t & 0x3f);
        }
        if (len == 3 && cp < 0x800) || (len == 4 && !(0x10000..=0x10ffff).contains(&cp)) {
            return None;
        }
        if cp >= 0x10000 {
            let v = cp - 0x10000;
            out.push(0xd800 | (v >> 10) as u16);
            out.push(0xdc00 | (v & 0x3ff) as u16);
        } else {
            out.push(cp as u16);
        }
        i += len;
    }
    Some(out)
}

fn secs(t: io::Result<std::time::SystemTime>) -> Option<i64> {
    let t = t.ok()?;
    Some(match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    })
}

fn ctime(md: &std::fs::Metadata) -> Option<i64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(md.ctime())
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

fn attributes(md: &std::fs::Metadata) -> Option<u32> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Some(md.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = md;
        None
    }
}

fn allocated(md: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(md.blocks() * 512)
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        None
    }
}

fn list_host(root: &Path, dir: &str) -> io::Result<Vec<Node>> {
    let base = host_path(root, dir)?;
    let mut out = Vec::new();
    for e in std::fs::read_dir(&base)? {
        let Ok(e) = e else { continue };
        let (name, _) = escape_name(&e.file_name());
        let Ok(md) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        // Do not follow symlinks and special files.
        if !md.is_dir() && !md.is_file() {
            continue;
        }
        out.push(Node {
            path: if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            },
            name,
            dir: md.is_dir(),
            size: if md.is_file() { md.len() } else { 0 },
            files: None,
            mtime: secs(md.modified()),
            deleted: false,
            state: None,
            versions: None,
            differs: None,
        });
    }
    Ok(out)
}

/// More deeply nested folders are almost always a loop (bind mount, junction).
const MAX_DEPTH: usize = 256;

/// Reason in the "Not acquired" list for a selected path that does not exist on the source.
pub const NOT_FOUND: &str = "not found on the source";

fn walk_host(root: &Path, rel: &str, out: &mut Vec<FileMeta>, skipped: &mut Vec<String>) {
    // A single stream (`file:stream`), as the container lists it.
    #[cfg(windows)]
    if let Some((base, name)) = split_stream(rel) {
        let (mut all, mut why) = (Vec::new(), Vec::new());
        walk_host(root, base, &mut all, &mut why);
        match all
            .into_iter()
            .find(|m| m.stream.as_deref() == Some(name) && (m.path == rel || base.is_empty()))
        {
            Some(m) => out.push(m),
            None if why.is_empty() => skipped.push(format!("{rel}: {NOT_FOUND}")),
            None => skipped.append(&mut why),
        }
        return;
    }
    let Ok((p, names)) = host_resolve(root, rel) else {
        skipped.push(format!("{rel}: invalid path"));
        return;
    };
    // Path and raw bytes are derived from the names on disk, so that a selection typed with
    // a literal `\` ends up escaped like the same file found while walking.
    let mut path = String::new();
    let mut raw = Vec::new();
    let mut escaped = false;
    for n in &names {
        push_name(&mut path, &mut raw, &mut escaped, n);
    }
    walk_host_at(&p, path, raw, escaped, names.len(), true, out, skipped);
}

/// Appends a name to the escaped path and to the raw path.
fn push_name(path: &mut String, raw: &mut Vec<u8>, escaped: &mut bool, name: &OsStr) {
    let (seg, e) = escape_name(name);
    if !path.is_empty() {
        path.push('/');
        raw.push(b'/');
    }
    path.push_str(&seg);
    raw.extend_from_slice(name.as_encoded_bytes());
    *escaped |= e;
}

#[allow(clippy::too_many_arguments)]
fn walk_host_at(
    p: &Path,
    rel: String,
    raw: Vec<u8>,
    escaped: bool,
    depth: usize,
    top: bool,
    out: &mut Vec<FileMeta>,
    skipped: &mut Vec<String>,
) {
    if depth > MAX_DEPTH {
        skipped.push(format!(
            "{rel}: nested too deeply (more than {MAX_DEPTH} levels)"
        ));
        return;
    }
    // The selected root may itself be a symlink (`/tmp` under macOS, a mount point via
    // a link); below it symlinks are never followed.
    let md = if top && rel.is_empty() {
        std::fs::metadata(p)
    } else {
        std::fs::symlink_metadata(p)
    };
    let md = match md {
        Ok(m) => m,
        Err(e) => {
            let name = if rel.is_empty() { "/" } else { &rel };
            if top && e.kind() == std::io::ErrorKind::NotFound {
                skipped.push(format!("{name}: {NOT_FOUND}"));
            } else {
                skipped.push(format!("{name}: {e}"));
            }
            return;
        }
    };
    let meta = FileMeta {
        path: rel.clone(),
        size: md.len(),
        mtime: secs(md.modified()),
        atime: secs(md.accessed()),
        ctime: ctime(&md),
        btime: secs(md.created()),
        attributes: attributes(&md),
        allocated: allocated(&md),
        raw_path: escaped.then(|| raw.clone()),
        ..FileMeta::default()
    };
    if md.is_file() || md.is_dir() {
        push_streams(p, &meta, &raw, top && rel.is_empty(), out, skipped);
    }
    if md.is_file() {
        out.push(meta);
        return;
    }
    if !md.is_dir() {
        // Symlinks and special files are not acquired, but the log names them: a
        // logical acquisition must show what it left out.
        let what = if md.file_type().is_symlink() {
            match std::fs::read_link(p) {
                Ok(t) => format!("symbolic link to {} (not followed)", t.display()),
                Err(_) => "symbolic link (not followed)".to_string(),
            }
        } else {
            "special file (device, FIFO or socket; not acquired)".to_string()
        };
        skipped.push(format!("{rel}: {what}"));
        return;
    }
    let rd = match std::fs::read_dir(p) {
        Ok(r) => r,
        Err(e) => {
            skipped.push(format!("{}: {e}", if rel.is_empty() { "/" } else { &rel }));
            return;
        }
    };
    let mut names: Vec<OsString> = Vec::new();
    let mut complete = true;
    for e in rd {
        match e {
            Ok(e) => names.push(e.file_name()),
            // Entries that cannot be read are missing from the container: say so.
            Err(e) => {
                complete = false;
                skipped.push(format!(
                    "{}: folder not completely readable: {e}",
                    if rel.is_empty() { "/" } else { &rel }
                ));
            }
        }
    }
    if names.is_empty() && complete {
        if rel.is_empty() {
            // The root has no name in the container.
            skipped.push("/: the folder is empty".into());
        } else {
            out.push(FileMeta {
                dir: true,
                size: 0,
                allocated: None,
                ..meta
            });
        }
        return;
    }
    names.sort();
    for n in names {
        let (mut path, mut r, mut e) = (rel.clone(), raw.clone(), escaped);
        push_name(&mut path, &mut r, &mut e, &n);
        walk_host_at(&p.join(&n), path, r, e, depth + 1, false, out, skipped);
    }
}

/// Adds the alternate data streams of the file or folder `p` (`meta`, `raw`: its raw path).
#[cfg(windows)]
fn push_streams(
    p: &Path,
    meta: &FileMeta,
    raw: &[u8],
    root: bool,
    out: &mut Vec<FileMeta>,
    skipped: &mut Vec<String>,
) {
    let list = match crate::ads::streams(p, root) {
        Ok(l) => l,
        Err(e) => {
            let name = if meta.path.is_empty() {
                "/"
            } else {
                &meta.path
            };
            skipped.push(format!("{name}: alternate data streams not readable: {e}"));
            return;
        }
    };
    for s in list {
        let name = stream_name(&s.name);
        let raw_path = (meta.raw_path.is_some() || s.name.to_str().is_none())
            .then(|| [raw, b":", s.name.as_encoded_bytes()].concat());
        out.push(FileMeta {
            path: format!("{}:{name}", meta.path),
            size: s.size,
            allocated: Some(s.allocated),
            stream: Some(name),
            raw_path,
            ..meta.clone()
        });
    }
}

#[cfg(not(windows))]
fn push_streams(
    _: &Path,
    _: &FileMeta,
    _: &[u8],
    _: bool,
    _: &mut Vec<FileMeta>,
    _: &mut Vec<String>,
) {
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn e(p: &str, size: u64) -> Entry {
        Entry::new(p, size)
    }

    /// Source with fixed entries (content = path).
    struct Fixed(Vec<Entry>);

    impl ImageSource for Fixed {
        fn kind(&self) -> String {
            "test".into()
        }
        fn entries(&self) -> &[Entry] {
            &self.0
        }
        fn open(&self, path: &str) -> flown6_image::Result<Box<dyn ReadSeek + '_>> {
            Ok(Box::new(std::io::Cursor::new(path.as_bytes().to_vec())))
        }
        fn image_hash(&self) -> flown6_image::Result<String> {
            Ok(String::new())
        }
    }

    fn fixed(v: Vec<Entry>) -> Browser {
        Browser::raw_from(
            Path::new("test"),
            Box::new(Fixed(flown6_image::finalize_entries(v))),
            None,
        )
    }

    fn at(p: &str, size: u64, mtime: i64) -> Entry {
        let mut x = Entry::new(p, size);
        x.mtime = Some(mtime);
        x
    }

    fn del(state: &str, p: &str, size: u64, mtime: i64) -> Entry {
        let mut x = Entry::deleted(state, p, size);
        x.mtime = Some(mtime);
        x
    }

    #[test]
    fn lists_direct_children_with_totals() {
        let b = fixed(vec![
            e("a.txt", 1),
            e("a/b.txt", 2),
            e("a/c/d.txt", 3),
            e("a b/x", 4),
            e("z", 5),
        ]);
        let root = b.list("").expect("list");
        let a = root.iter().find(|n| n.name == "a").expect("a");
        assert!(a.dir && !a.deleted);
        assert_eq!((a.size, a.files), (5, Some(2)));
        assert!(root.iter().any(|n| n.name == "a.txt" && !n.dir));
        assert!(root.iter().any(|n| n.name == "a b" && n.dir));
        let sub = b.list("a").expect("list");
        assert_eq!(sub.len(), 2);
        assert!(sub.iter().any(|n| n.path == "a/c" && n.dir));
    }

    /// Deleted files and versions at the original location, stacked (ADR 0064).
    #[test]
    fn versions_are_stacked_at_their_original_path() {
        let b = fixed(vec![
            at("docs/a.txt", 10, 100),
            del("vss-2", "docs/a.txt", 12, 90),
            del("vss-1", "docs/a.txt", 10, 100),
            del("mft", "docs/a.txt", 8, 50),
            del("usn", "docs/a.txt", 0, 40),
            del("mft", "docs/gone.txt", 5, 60),
            del("vss-1", "old/only.txt", 3, 20),
            del("carved", "jpg/f1.jpg", 7, 0),
        ]);
        let root = b.list("").expect("list");
        let names: Vec<(&str, bool)> = root.iter().map(|n| (n.path.as_str(), n.deleted)).collect();
        assert_eq!(names, [("[carved]", true), ("docs", false), ("old", true)]);
        let docs = b.list("docs").expect("list");
        let a = &docs[0];
        assert_eq!(a.path, "docs/a.txt");
        assert!(!a.deleted && a.state.is_none());
        assert_eq!((a.size, a.versions, a.differs), (10, Some(4), Some(2)));
        let gone = &docs[1];
        assert_eq!(
            (gone.path.as_str(), gone.deleted, gone.state),
            ("docs/gone.txt", true, Some("deleted"))
        );
        assert_eq!(gone.versions, None);

        let v = b.versions("docs/a.txt");
        let states: Vec<(&str, &str)> = v.iter().map(|x| (x.state, x.compare)).collect();
        assert_eq!(
            states,
            [
                ("current", "same"),
                ("snapshot", "differs"),
                ("snapshot", "same"),
                ("deleted", "differs"),
                ("name-only", "unknown"),
            ]
        );
        assert_eq!(v[1].path, "[deleted]/vss-2/docs/a.txt");
        assert_eq!(v[1].snapshot, Some(2));
        assert_eq!(v[3].source.as_deref(), Some("mft"));

        // Folder: by default all versions (without bare names and carved files) …
        let mut sk = Vec::new();
        let all: Vec<String> = b
            .collect(&["".into()], &mut sk)
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(
            all,
            [
                "[deleted]/mft/docs/a.txt",
                "[deleted]/mft/docs/gone.txt",
                "[deleted]/vss-1/docs/a.txt",
                "[deleted]/vss-1/old/only.txt",
                "[deleted]/vss-2/docs/a.txt",
                "docs/a.txt",
            ]
        );
        // … or only the current state; individually selected versions and carved files nevertheless.
        let cur: Vec<String> = b
            .collect_with(
                &[
                    "docs".into(),
                    "[deleted]/vss-2/docs/a.txt".into(),
                    CARVED_DIR.into(),
                ],
                &mut sk,
                false,
            )
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(
            cur,
            [
                "[deleted]/carved/jpg/f1.jpg",
                "[deleted]/vss-2/docs/a.txt",
                "docs/a.txt"
            ]
        );
        // The bare name (USN, no content) is not acquired with the folder, but named (once per
        // selection above that contains it).
        assert_eq!(sk.len(), 2, "{sk:?}");
        assert!(
            sk.iter().all(|s| s
                == "[deleted]/usn/docs/a.txt: deleted, name only without content (not acquired)"),
            "{sk:?}"
        );
    }

    #[test]
    fn host_browse_and_collect() {
        let d = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(d.path().join("x/y")).expect("mkdir");
        std::fs::write(d.path().join("x/y/f.txt"), b"hallo").expect("w");
        std::fs::write(d.path().join("top.bin"), b"12").expect("w");
        let b = Browser::open(d.path(), None, None, &Default::default()).expect("open");
        assert_eq!(b.mode, Mode::Host);
        let root = b.list("").expect("list");
        assert_eq!(root[0].name, "x");
        assert!(root[0].dir);
        let mut skipped = Vec::new();
        let files = b.collect(
            &["x".into(), "x/y/f.txt".into(), "top.bin".into()],
            &mut skipped,
        );
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["top.bin", "x/y/f.txt"]);
        assert!(skipped.is_empty());
        assert!(b.list("../etc").is_err());
    }

    #[test]
    fn name_escaping_is_reversible() {
        use std::ffi::OsStr;
        assert_eq!(
            escape_name(OsStr::new("a 100%.txt")),
            ("a 100%.txt".into(), false)
        );
        assert_eq!(
            escape_name(OsStr::new("x\\y%z")),
            ("x%5Cy%25z".into(), true)
        );
        assert_eq!(unescape_name("x%5Cy%25z"), Some("x\\y%z".into()));
        assert_eq!(unescape_name("plain"), None);
        assert_eq!(unescape_name("%+F%zz"), None);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let n = OsStr::from_bytes(b"\xff%\xc3\xa4\\.\xc3");
            let (e, esc) = escape_name(n);
            assert!(esc);
            assert_eq!(e, "%FF%25ä%5C.%C3");
            assert_eq!(unescape_name(&e).as_deref(), Some(n));
        }
        // WTF-8 with an unpaired surrogate (Windows names).
        assert_eq!(
            wtf8_to_utf16(b"a\xed\xa0\x80\xf0\x9f\x98\x80"),
            Some(vec![0x61, 0xd800, 0xd83d, 0xde00])
        );
        assert_eq!(wtf8_to_utf16(b"\xff"), None);
    }

    /// Unpacks a file system image from the test data of flown6-image.
    pub(crate) fn fixture(name: &str, dir: &Path) -> PathBuf {
        use std::io::Read;
        let gz = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../flown6-image/tests/data/fs")
            .join(format!("{name}.img.gz"));
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(&gz).expect("fixture"))
            .read_to_end(&mut data)
            .expect("gunzip");
        let p = dir.join(format!("{name}.img"));
        std::fs::write(&p, data).expect("write");
        p
    }

    #[test]
    fn raw_browse_of_ext4_image() {
        let d = tempfile::tempdir().expect("tmp");
        let p = fixture("ext4", d.path());
        let b = Browser::open(&p, None, None, &Default::default()).expect("open");
        assert_eq!(b.mode, Mode::Raw);
        assert!(b.kind.contains("ext4"), "{}", b.kind);
        let root = b.list("").expect("list");
        assert!(!root.is_empty());
        let mut skipped = Vec::new();
        let all = b.collect(&[String::new()], &mut skipped);
        assert!(!all.is_empty());
        let first = &all[0];
        let mut r = b.open_file(&first.path).expect("open file");
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut r, &mut v).expect("read");
        assert_eq!(v.len() as u64, first.size);
    }

    #[test]
    fn deleted_files_with_versions_by_default() {
        let d = tempfile::tempdir().expect("tmp");
        let p = fixture("deleted-fat16", d.path());
        let b = Browser::open(&p, None, None, &Default::default()).expect("open");
        let mut sk = Vec::new();
        let all = b.collect(&[String::new()], &mut sk);
        let cur = b.collect_with(&[String::new()], &mut sk, false);
        assert!(
            all.iter().any(|f| f.deleted.is_some()),
            "fixture without deleted files"
        );
        assert!(cur.iter().all(|f| f.deleted.is_none()));
        assert!(all.len() > cur.len());
        // No folder `[deleted]` in the view.
        assert!(
            b.list("")
                .expect("list")
                .iter()
                .all(|n| n.name != flown6_image::DELETED_DIR)
        );
    }

    /// Shadow copies of a device: the current state at once, the versions after loading
    /// (ADR 0061, 0064).
    #[test]
    fn snapshot_versions_of_a_device_load_later() {
        use std::io::Read;
        let d = tempfile::tempdir().expect("tmp");
        let img = std::fs::read(fixture("ntfs-vss2", d.path())).expect("read");
        let opts = flown6_image::OpenOptions {
            skip_snapshots: true,
            ..Default::default()
        };
        let b = Browser::on_device(
            Path::new("/dev/test"),
            Arc::new(flown6_image::MemDevice(img)),
            &opts,
        )
        .expect("open");
        assert_eq!(b.snapshots().len(), 2);
        let st = b.snapshot_status();
        assert_eq!((st.total, st.done, st.loaded), (2, 0, false));
        assert!(b.list("").expect("list").iter().all(|n| n.name != "old"));
        let snaps = b.snaps.as_ref().expect("snaps");
        assert!(snaps.open.iter().all(|o| o.get().is_none()));

        b.load_snapshots();
        let st = b.snapshot_status();
        assert!(
            st.loaded && !st.loading && st.done == 2 && st.versions > 0,
            "{st:?}"
        );
        let root = b.list("").expect("list");
        let old = root.iter().find(|n| n.name == "old").expect("old");
        assert!(old.dir && old.deleted);
        let changing = root
            .iter()
            .find(|n| n.name == "changing.txt")
            .expect("changing");
        assert_eq!(changing.versions, Some(1));
        let v = b.versions("changing.txt");
        assert_eq!(v[1].path, "[deleted]/vss-2/changing.txt");
        assert_eq!((v[1].snapshot, v[1].compare), (Some(2), "differs"));

        let mut sk = Vec::new();
        let files = b.collect(&["old".into()], &mut sk);
        let early = files
            .iter()
            .find(|f| f.path == "[deleted]/vss-1/old/early.bin")
            .expect("early");
        assert_eq!(early.size, 60_000);
        let mut data = Vec::new();
        b.open_file(&early.path)
            .expect("open")
            .read_to_end(&mut data)
            .expect("read");
        assert_eq!(data.len(), 60_000);
        let mut old_text = Vec::new();
        b.open_file("[deleted]/vss-2/changing.txt")
            .expect("open")
            .read_to_end(&mut old_text)
            .expect("read");
        assert_ne!(old_text, b"version three\n");
        assert!(b.collect_with(&["old".into()], &mut sk, false).is_empty());
        assert!(sk.is_empty());
        // Second call: nothing left to do.
        b.load_snapshots();
        assert_eq!(b.snapshot_status().done, 2);
    }
}
