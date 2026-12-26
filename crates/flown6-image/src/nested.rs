//! Images in the image (ADR 0038), mail containers (PST/OST/MSG, ADR 0085, files under
//! `[mail]/…`, see [`crate::mailbox`]) and OneNote sections (ADR 0092, files under
//! `[onenote]/…`, see [`crate::onenote`]): VM disks (VDI, VMDK, VHDX, VHD, QCOW2) and raw disk images
//! (`.img`, `.raw`, `.dd`, `.001`, `.iso`) that lie as a file in an image are opened;
//! their files appear under `[image]/<path of the container file>/<path in the inner image>`.
//!
//! Detection uses the extension (candidates) and the content (format). The container file is
//! read through the outer image in pieces of 1 MiB with a small cache (mail containers: 64 KiB
//! pieces, larger cache while listing); nothing is extracted or cached on disk. Extent files of a VMDK descriptor are looked for next to
//! the descriptor in the same image; single extents (`-s001.vmdk`, `-flat.vmdk`) are
//! not opened on their own. Up to [`MAX_DEPTH`] levels (image in image in image).
//!
//! Not opened: E01/AFF4 in the image, differencing disks (snapshots), files under 64 KiB (except
//! VMDK descriptors).
//! Raw images without a partition table or file system at its known place are skipped silently
//! (no search for lost partitions in them: that would read every candidate completely); VM disks that cannot
//! be opened appear as a note in the run report.

use crate::container::util::{Backing, CHUNK_CACHE_SLOTS, read_chunked};
use crate::mailbox::{MAIL_DIR, MAIL_EXT, MailboxSource};
use crate::onenote::{ONENOTE_DIR, ONENOTE_EXT, OneNoteSource};
use crate::{
    BlockDevice, CarveSummary, Entry, ImageError, ImageSource, OpenOptions, ReadSeek, Result,
    VolumeSource, crypt, normalize_path,
};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

/// Root for files from images in the image.
pub const NESTED_DIR: &str = "[image]";
/// At most this many levels are opened.
pub const MAX_DEPTH: usize = 3;
/// Smaller files are not disk images.
const MIN_SIZE: u64 = 64 << 10;
/// Extensions of VM disks: errors on opening are worth a note.
const VM_EXT: &[&str] = &[
    "vdi", "vmdk", "vhd", "vhdx", "qcow2", "qcow", "avhd", "avhdx",
];
/// Extensions of raw images: only opened if a file system lies inside.
const RAW_EXT: &[&str] = &["img", "raw", "dd", "001", "iso", "bin"];
const CHUNK: u64 = 1 << 20;

/// Path of a file from an inner image.
pub fn nested_path(container: &str, inner: &str) -> String {
    format!("{NESTED_DIR}/{container}/{inner}")
}

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Part of a split VMDK (`disk-s001.vmdk`, `disk-f001.vmdk`, `disk-flat.vmdk`): read through
/// the descriptor.
fn vmdk_extent(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let Some(stem) = name.strip_suffix(".vmdk") else {
        return false;
    };
    if stem.ends_with("-flat") {
        return true;
    }
    stem.rsplit_once('-').is_some_and(|(_, t)| {
        t.len() == 4
            && (t.starts_with('s') || t.starts_with('f'))
            && t[1..].bytes().all(|b| b.is_ascii_digit())
    })
}

/// Chunk size and cache of mail containers while they are listed (ADR 0085): the PST
/// reader jumps between small node and block pages (512 B – 8 KiB) all over the file, so
/// 1 MiB chunks meant loading (and with E01 decompressing) a whole MiB per page read, and a
/// cache of a few dozen chunks was thrashed – about 18x the file size was read.
const MAIL_CHUNK: u64 = 16 << 10;
/// 64 MiB while the store is walked …
const MAIL_SLOTS: usize = 4096;
/// … and 4 MiB afterwards (attachments are read one at a time; many stores in one image
/// must not keep their walk cache).
const MAIL_SLOTS_IDLE: usize = 256;

/// Least-recently-used chunk cache of an [`ImageFileDevice`].
struct Lru {
    inner: std::sync::Mutex<LruInner>,
}

#[derive(Default)]
struct LruInner {
    cap: usize,
    tick: u64,
    /// Chunk → (data, last use).
    slots: std::collections::HashMap<u64, (Arc<Vec<u8>>, u64)>,
    /// Last use → chunk, oldest first.
    order: std::collections::BTreeMap<u64, u64>,
}

impl Lru {
    fn new(cap: usize) -> Lru {
        Lru {
            inner: std::sync::Mutex::new(LruInner {
                cap: cap.max(1),
                ..LruInner::default()
            }),
        }
    }

    fn get_or(
        &self,
        key: u64,
        load: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> io::Result<Arc<Vec<u8>>> {
        if let Ok(mut c) = self.inner.lock()
            && let Some(v) = c.touch(key)
        {
            return Ok(v);
        }
        let v = Arc::new(load()?);
        if let Ok(mut c) = self.inner.lock() {
            c.insert(key, v.clone());
        }
        Ok(v)
    }

    fn set_capacity(&self, cap: usize) {
        if let Ok(mut c) = self.inner.lock() {
            c.cap = cap.max(1);
            c.shrink();
        }
    }
}

impl LruInner {
    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn touch(&mut self, key: u64) -> Option<Arc<Vec<u8>>> {
        let t = self.next_tick();
        let (v, used) = self.slots.get_mut(&key)?;
        let (v, old) = (v.clone(), std::mem::replace(used, t));
        self.order.remove(&old);
        self.order.insert(t, key);
        Some(v)
    }

    fn insert(&mut self, key: u64, v: Arc<Vec<u8>>) {
        let t = self.next_tick();
        if let Some((_, old)) = self.slots.insert(key, (v, t)) {
            self.order.remove(&old);
        }
        self.order.insert(t, key);
        self.shrink();
    }

    fn shrink(&mut self) {
        while self.slots.len() > self.cap {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            self.slots.remove(&oldest);
        }
    }
}

/// A file of an image as a block device.
struct ImageFileDevice {
    src: Arc<dyn ImageSource>,
    path: String,
    size: u64,
    chunk: u64,
    cache: Lru,
}

impl ImageFileDevice {
    fn new(src: Arc<dyn ImageSource>, path: &str, size: u64) -> ImageFileDevice {
        ImageFileDevice::with_chunks(src, path, size, CHUNK, CHUNK_CACHE_SLOTS / 2)
    }

    /// For mail containers: small chunks, large cache (see [`MAIL_CHUNK`]).
    fn mail(src: Arc<dyn ImageSource>, path: &str, size: u64) -> ImageFileDevice {
        ImageFileDevice::with_chunks(src, path, size, MAIL_CHUNK, MAIL_SLOTS)
    }

    fn with_chunks(
        src: Arc<dyn ImageSource>,
        path: &str,
        size: u64,
        chunk: u64,
        slots: usize,
    ) -> ImageFileDevice {
        ImageFileDevice {
            src,
            path: path.to_string(),
            size,
            chunk,
            cache: Lru::new(slots),
        }
    }

    fn load(&self, idx: u64) -> io::Result<Vec<u8>> {
        let mut r = self.src.open(&self.path).map_err(io::Error::other)?;
        let at = idx.saturating_mul(self.chunk);
        r.seek(SeekFrom::Start(at))?;
        let want = self.chunk.min(self.size.saturating_sub(at));
        let mut v = Vec::with_capacity(want as usize);
        r.take(want).read_to_end(&mut v)?;
        if (v.len() as u64) < want {
            // Otherwise the missing rest would be padded with zeros unnoticed.
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{}: {} of {want} bytes at {at}", self.path, v.len()),
            ));
        }
        Ok(v)
    }
}

impl BlockDevice for ImageFileDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        // Pass errors on: the container above (VM disk) or the file system handles
        // them itself.
        read_chunked(self.size, self.chunk, offset, buf, None, |i| {
            self.cache.get_or(i, || self.load(i))
        })
    }
}

/// An image with the files of its inner images.
pub struct NestedSource {
    base: Arc<dyn ImageSource>,
    /// (prefix `[image]/<path>/`, inner image), descending by length of the prefix.
    inner: Vec<(String, Box<dyn ImageSource>)>,
    /// All entries; `None` = only those of the outer image.
    entries: Option<Vec<Entry>>,
    warnings: Vec<String>,
}

/// Opens the inner images of `src`; without any, `src` stays unchanged.
pub fn open_nested(
    src: Box<dyn ImageSource>,
    opts: &OpenOptions,
    progress: &mut dyn FnMut(&str),
) -> Box<dyn ImageSource> {
    open_depth(src, opts, progress, 1)
}

fn open_depth(
    src: Box<dyn ImageSource>,
    opts: &OpenOptions,
    progress: &mut dyn FnMut(&str),
    depth: usize,
) -> Box<dyn ImageSource> {
    let candidates: Vec<(String, u64, bool)> = src
        .entries()
        .iter()
        // Named data streams too (NTFS ADS): an image in `desktop.ini:vault.vhdx` is a
        // known hiding trick. Extension and minimum size keep `Zone.Identifier` & co. away.
        .filter_map(|e| {
            let ext = extension(&e.path);
            // Mail containers (ADR 0085): small ones too, a message can be a few KiB.
            if MAIL_EXT.contains(&ext.as_str()) {
                return (e.size >= 512).then(|| (e.path.clone(), e.size, e.deleted.is_none()));
            }
            // OneNote sections (ADR 0092): the header alone is 1 KiB.
            if ONENOTE_EXT.contains(&ext.as_str()) {
                return (e.size >= 1024).then(|| (e.path.clone(), e.size, e.deleted.is_none()));
            }
            // VMDK descriptors are small text files.
            if e.size < if ext == "vmdk" { 512 } else { MIN_SIZE } {
                return None;
            }
            let vm = VM_EXT.contains(&ext.as_str());
            (vm && !vmdk_extent(&e.path) || RAW_EXT.contains(&ext.as_str()))
                .then(|| (e.path.clone(), e.size, vm && e.deleted.is_none()))
        })
        .collect();
    if candidates.is_empty() || depth > MAX_DEPTH {
        return src;
    }
    let base: Arc<dyn ImageSource> = Arc::from(src);
    let inner_opts = OpenOptions {
        keys: opts.keys.clone(),
        carve: None,
        cancel: opts.cancel.clone(),
        skip_nested: true,
        volumes_file: opts.volumes_file,
        skip_snapshots: opts.skip_snapshots,
        allow_empty: false,
        abort: opts.abort.clone(),
        no_volume_search: false,
    };
    let mut inner = Vec::new();
    let mut warnings = Vec::new();
    let cancelled = || {
        opts.cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    };
    for (path, size, report) in candidates {
        // Cancelled: the run stops right after opening; the rest need not be read.
        if cancelled() {
            break;
        }
        if MAIL_EXT.contains(&extension(&path).as_str()) {
            let file = Arc::new(ImageFileDevice::mail(base.clone(), &path, size));
            let dev: Backing = file.clone();
            let opened = MailboxSource::open_with(dev, opts.cancel.as_deref(), &mut |n| {
                progress(&format!("Mail container {path}: {n} item(s) read …"))
            });
            file.cache.set_capacity(MAIL_SLOTS_IDLE);
            match opened {
                Err(_) if cancelled() => break,
                Ok(Some(mb)) => {
                    if !mb.entries().is_empty() {
                        progress(&format!(
                            "Mail container: {path} ({}, {} attachment(s))",
                            mb.kind(),
                            mb.entries().len()
                        ));
                    }
                    let mb = open_depth(Box::new(mb), opts, progress, depth + 1);
                    inner.push((format!("{MAIL_DIR}/{path}/"), mb));
                }
                Ok(None) => {}
                Err(e) if report => {
                    warnings.push(format!("Mail container {path} not readable: {e}"))
                }
                Err(_) => {}
            }
            continue;
        }
        if ONENOTE_EXT.contains(&extension(&path).as_str()) {
            let dev: Backing = Arc::new(ImageFileDevice::new(base.clone(), &path, size));
            match OneNoteSource::open(dev) {
                // Sections without embedded files add nothing to the tree.
                Ok(Some(one)) if !one.entries().is_empty() => {
                    progress(&format!(
                        "OneNote section: {path} ({} embedded file(s))",
                        one.entries().len()
                    ));
                    let one = open_depth(Box::new(one), opts, progress, depth + 1);
                    inner.push((format!("{ONENOTE_DIR}/{path}/"), one));
                }
                Ok(_) => {}
                Err(e) if report => {
                    warnings.push(format!("OneNote section {path} not readable: {e}"))
                }
                Err(_) => {}
            }
            continue;
        }
        match open_one(&base, &path, size, &inner_opts) {
            Ok(Some(img)) => {
                progress(&format!("Image in image: {path} ({})", img.kind()));
                let img = open_depth(img, opts, progress, depth + 1);
                inner.push((format!("{NESTED_DIR}/{path}/"), img));
            }
            Ok(None) => {}
            Err(e) if report => warnings.push(format!("Image in image {path} not readable: {e}")),
            Err(_) => {}
        }
    }
    if inner.is_empty() {
        // No inner images: the entries stay those of the outer one (no copy).
        return Box::new(NestedSource {
            base,
            inner,
            entries: None,
            warnings,
        });
    }
    let mut entries = base.entries().to_vec();
    for (prefix, img) in &inner {
        entries.extend(img.entries().iter().map(|e| {
            let mut e = e.clone();
            e.path = format!("{prefix}{}", e.path);
            e
        }));
    }
    inner.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    Box::new(NestedSource {
        base,
        inner,
        entries: Some(crate::finalize_entries(entries)),
        warnings,
    })
}

/// Opens a file as an image; `None` if it is not one.
fn open_one(
    base: &Arc<dyn ImageSource>,
    path: &str,
    size: u64,
    opts: &OpenOptions,
) -> Result<Option<Box<dyn ImageSource>>> {
    let file: Backing = Arc::new(ImageFileDevice::new(base.clone(), path, size));
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    let siblings = |name: &str| -> Result<(Backing, Option<PathBuf>)> {
        let rel = normalize_path(name)
            .filter(|_| !name.contains(':'))
            .ok_or_else(|| ImageError::corrupt("vmdk", format!("invalid reference {name:?}")))?;
        let full = if dir.is_empty() {
            rel
        } else {
            format!("{dir}/{rel}")
        };
        let e = base
            .entry(&full)
            .ok_or_else(|| ImageError::NotFound(full.clone()))?;
        let dev: Backing = Arc::new(ImageFileDevice::new(base.clone(), &full, e.size));
        Ok((dev, None))
    };
    let mut quiet = |_: &str| {};
    if let Some((disk, kind)) = crate::detect::open_vm_disk(file.clone(), &siblings)? {
        return Ok(Some(Box::new(VolumeSource::open_opts(
            disk,
            kind,
            Vec::new(),
            opts,
            &mut quiet,
        )?)));
    }
    if !RAW_EXT.contains(&extension(path).as_str()) {
        return Ok(None);
    }
    // Raw image: only with a recognisable partition table or file system at its known place;
    // no search for lost partitions (that would read the whole candidate, see
    // `OpenOptions::no_volume_search`).
    let opts = OpenOptions {
        no_volume_search: true,
        ..opts.clone()
    };
    Ok(
        VolumeSource::open_opts(file, "raw", Vec::new(), &opts, &mut quiet)
            .ok()
            .map(|v| Box::new(v) as Box<dyn ImageSource>),
    )
}

impl NestedSource {
    fn route(&self, path: &str) -> Option<(&dyn ImageSource, usize)> {
        if !path.starts_with(NESTED_DIR)
            && !path.starts_with(MAIL_DIR)
            && !path.starts_with(ONENOTE_DIR)
        {
            return None;
        }
        self.inner
            .iter()
            .find(|(p, _)| path.starts_with(p.as_str()))
            .map(|(p, img)| (img.as_ref(), p.len()))
    }
}

impl ImageSource for NestedSource {
    fn kind(&self) -> String {
        self.base.kind()
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = self.base.warnings();
        w.extend(self.warnings.iter().cloned());
        for (p, img) in &self.inner {
            w.extend(img.warnings().into_iter().map(|x| format!("{p}: {x}")));
        }
        w
    }

    fn encrypted(&self) -> Vec<crypt::EncryptedVolume> {
        let mut v = self.base.encrypted();
        for (p, img) in &self.inner {
            v.extend(img.encrypted().into_iter().map(|mut e| {
                e.location = format!("{p}{}", e.location);
                e
            }));
        }
        v
    }

    fn carving(&self) -> Option<CarveSummary> {
        self.base.carving()
    }

    fn volumes(&self) -> Vec<crate::Volume> {
        let mut v = self.base.volumes();
        for (p, img) in &self.inner {
            // `p` ends in `/`: prefix of the inner volumes.
            v.extend(img.volumes().into_iter().map(|mut x| {
                x.location = if x.location.is_empty() {
                    p.trim_end_matches('/').to_string()
                } else {
                    format!("{p}{}", x.location)
                };
                x
            }));
        }
        v
    }

    fn entries(&self) -> &[Entry] {
        self.entries
            .as_deref()
            .unwrap_or_else(|| self.base.entries())
    }

    fn empty_folders(&self) -> &[Entry] {
        self.base.empty_folders()
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match self.route(path) {
            Some((img, n)) => img.open(&path[n..]),
            None => self.base.open(path),
        }
    }

    fn image_hash(&self) -> Result<String> {
        self.base.image_hash()
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        match self.route(path) {
            Some((img, n)) => img.allocated(&path[n..]),
            None => self.base.allocated(path),
        }
    }

    fn host_path(&self, path: &str) -> Option<std::path::PathBuf> {
        match self.route(path) {
            Some(_) => None,
            None => self.base.host_path(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cache keeps the most recently used chunks (a FIFO evicted hot NBT/BBT pages of a PST
    /// walk) and shrinks on request.
    #[test]
    fn lru_keeps_recently_used_chunks() {
        let c = Lru::new(2);
        let loads = std::cell::Cell::new(0);
        let get = |k: u64| {
            c.get_or(k, || {
                loads.set(loads.get() + 1);
                Ok(vec![k as u8])
            })
            .map(|v| v[0])
            .expect("load")
        };
        assert_eq!((get(1), get(2), get(1)), (1, 2, 1));
        assert_eq!(get(3), 3); // evicts 2, not the just used 1
        assert_eq!(loads.get(), 3);
        assert_eq!(get(1), 1);
        assert_eq!(loads.get(), 3);
        assert_eq!(get(2), 2);
        assert_eq!(loads.get(), 4);
        c.set_capacity(1);
        assert_eq!(get(2), 2);
        assert_eq!(loads.get(), 4);
    }

    #[test]
    fn vmdk_extents_are_skipped() {
        assert!(vmdk_extent("vm/disk-s001.vmdk"));
        assert!(vmdk_extent("vm/Disk-F012.vmdk"));
        assert!(vmdk_extent("vm/disk-flat.vmdk"));
        assert!(!vmdk_extent("vm/disk.vmdk"));
        assert!(!vmdk_extent("vm/my-disk.vmdk"));
    }

    #[test]
    fn paths() {
        assert_eq!(
            nested_path("Users/a/VMs/k.vdi", "p1/etc/passwd"),
            "[image]/Users/a/VMs/k.vdi/p1/etc/passwd"
        );
        assert_eq!(extension("a/b.VDI"), "vdi");
        assert_eq!(extension("a/noext"), "");
    }
}
