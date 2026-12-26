//! Turns a block stream into an [`ImageSource`]: recursively (ADR 0026) unlock encryption
//! → assemble volume managers (LDM, LVM2, MD-RAID) → read the partition table (GPT,
//! MBR, APM, BSD disklabel) → `fs::probe` per leaf. Hybrid ISOs (ISO 9660/UDF with
//! MBR/GPT) are read as optical media.
//!
//! Paths: with a partition table every partition gets a prefix – the GPT name if it is
//! unique and usable as a path (`userdata/…`), otherwise `p<N>/` (N = partition number).
//! Logical volumes get their name as prefix (`vg0-root/…`, `md0/…`), nested
//! levels are chained (`p2/vg0-root/…`).
//! Without a table there is no prefix. `kind()` is the chain, e.g. `e01+gpt+ext4` or, with
//! several file systems, `raw+gpt+fat16,ext4`.
//!
//! Carving (ADR 0028, [`OpenOptions::carve`]): after assembly, the unallocated space of every
//! file system ([`FileSystem::unallocated`]) and every leaf without a readable file system is
//! searched in full for file headers ([`crate::carve`]). The finds appear under the same prefix
//! as `[deleted]/carved/…` or `[deleted]/carved-fragment/…`. Their path names offset and
//! length; `open` therefore resolves it even when the image was opened without carving.

use crate::carve::{self, CarveOptions, CarveSummary};
use crate::container::util::hash_files;
use crate::crypt::{EncryptedVolume, Keys};
use crate::fs::FileSystem;
use crate::partition::{self, Partition};
use crate::{
    BlockDevice, BlockReader, Entry, ImageError, ImageSource, ReadSeek, Result, SliceDevice,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Settings for opening an image.
#[derive(Default, Clone)]
pub struct OpenOptions {
    /// Keys for encrypted volumes (ADR 0023).
    pub keys: Keys,
    /// Carving in unallocated space (ADR 0028); `None` = off.
    pub carve: Option<CarveOptions>,
    /// Cancel signal for carving.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Do not open VM disks and disk images inside the image (ADR 0038; default: open).
    pub skip_nested: bool,
    /// Offer an overview of the volumes as the generated file [`VOLUMES_FILE`] (ADR 0057; for
    /// catalog runs). Default: off – file lists stay exactly those of the image.
    pub volumes_file: bool,
    /// Do not read shadow copies (VSS), only the current state (ADR 0061: browsing
    /// a running system, where reading all shadow copies can take minutes).
    pub skip_snapshots: bool,
    /// Open even without a readable file system (empty file list, reason in `warnings()`):
    /// for runs that must always produce a result (ADR 0065). Default: error.
    pub allow_empty: bool,
    /// Abandon opening: once set, every further read of the image fails, so enumerating its file
    /// systems stops quickly (e.g. the user chose another image while this one was being
    /// detected). Unlike `cancel` (which ends carving gracefully) the result is an error.
    pub abort: Option<Arc<AtomicBool>>,
    /// Only a guess that this is a disk image (a `.bin`/`.img`/… file inside an image, ADR
    /// 0038): accept a partition table or file system at its known places only – no search for
    /// lost partitions, file systems in unpartitioned space or copies of destroyed boot sectors
    /// and superblocks. Those searches read a few KiB at every MiB of up to 64 GiB – for a file
    /// inside an image (each read loading a whole chunk through the outer file system) that
    /// meant reading every candidate completely.
    pub no_volume_search: bool,
}

/// Device whose reads fail once `abort` is set (see [`OpenOptions::abort`]).
struct AbortableDevice {
    inner: Arc<dyn BlockDevice>,
    abort: Arc<AtomicBool>,
}

impl BlockDevice for AbortableDevice {
    fn size(&self) -> u64 {
        self.inner.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.abort.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "opening the image was abandoned",
            ));
        }
        self.inner.read_at(offset, buf)
    }
    fn session_starts(&self) -> Vec<u64> {
        self.inner.session_starts()
    }
    fn warnings(&self) -> Vec<String> {
        self.inner.warnings()
    }
    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.inner.damaged_ranges()
    }
    fn damage_in(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        self.inner.damage_in(offset, len, out)
    }
}

/// Function that recognises a file system on a device (normally [`crate::fs::probe`]).
pub type Probe<'a> = &'a dyn Fn(Arc<dyn BlockDevice>) -> Result<Option<Box<dyn FileSystem>>>;

pub struct VolumeSource {
    kind: String,
    filesystems: Vec<Box<dyn FileSystem>>,
    entries: Vec<Entry>,
    /// Parallel to `entries`: (index in `filesystems`, bytes of the `prefix/` in front of the
    /// path in the file system) – the inner path is the rest of the entry path, not a copy.
    targets: Vec<(usize, usize)>,
    files: Vec<PathBuf>,
    device: Arc<dyn BlockDevice>,
    skipped: Vec<String>,
    encrypted: Vec<EncryptedVolume>,
    /// All leaves (prefix, device): for opening carved files by their path.
    volumes: Vec<(Option<String>, Arc<dyn BlockDevice>)>,
    carving: Option<CarveSummary>,
    /// Mounted volumes with identifiers (ADR 0057).
    volume_list: Vec<crate::Volume>,
    /// Content of [`VOLUMES_FILE`].
    volumes_json: Option<Vec<u8>>,
}

/// Generated overview of the volumes of an image (ADR 0057), visible as a file in the image.
pub const VOLUMES_FILE: &str = "$FLOW/volumes.json";

/// Carved files of a leaf as a file system: the path names offset and length.
struct CarvedFs {
    dev: Arc<dyn BlockDevice>,
    entries: Vec<Entry>,
}

fn open_carved(dev: &Arc<dyn BlockDevice>, path: &str) -> Option<Box<dyn ReadSeek + 'static>> {
    let (off, len) = carve::parse_path(path)?;
    if off.checked_add(len)? > dev.size() {
        return None;
    }
    Some(Box::new(BlockReader::new(Arc::new(SliceDevice::new(
        dev.clone(),
        off,
        len,
    )))))
}

impl FileSystem for CarvedFs {
    fn kind(&self) -> &'static str {
        "carved"
    }
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        open_carved(&self.dev, path).ok_or_else(|| ImageError::NoSuchFile(path.to_string()))
    }
    fn allocated(&self, path: &str) -> Option<u64> {
        carve::parse_path(path).map(|(_, len)| len)
    }
    fn data_offset(&self, path: &str) -> Option<u64> {
        carve::parse_path(path).map(|(off, _)| off)
    }
}

impl VolumeSource {
    /// `container` is the start of the chain (`raw`, `e01`, …), `files` are the container files
    /// in reading order (for `image_hash`).
    pub fn open(
        dev: Arc<dyn BlockDevice>,
        container: &str,
        files: Vec<PathBuf>,
    ) -> Result<VolumeSource> {
        VolumeSource::open_with(dev, container, files, &crate::fs::probe)
    }

    /// Like [`VolumeSource::open`]; encrypted volumes are unlocked with `keys`.
    pub fn open_keys(
        dev: Arc<dyn BlockDevice>,
        container: &str,
        files: Vec<PathBuf>,
        keys: &Keys,
    ) -> Result<VolumeSource> {
        let opts = OpenOptions {
            keys: keys.clone(),
            ..Default::default()
        };
        VolumeSource::open_opts(dev, container, files, &opts, &mut |_| {})
    }

    /// Like [`VolumeSource::open`] with all settings; `progress` receives carving
    /// messages (at most one every few seconds).
    pub fn open_opts(
        dev: Arc<dyn BlockDevice>,
        container: &str,
        files: Vec<PathBuf>,
        opts: &OpenOptions,
        progress: &mut dyn FnMut(&str),
    ) -> Result<VolumeSource> {
        let in_place_current = |d: Arc<dyn BlockDevice>| crate::fs::probe_in_place(d, false);
        let in_place = |d: Arc<dyn BlockDevice>| crate::fs::probe_in_place(d, true);
        let probe: Probe<'_> = match (opts.no_volume_search, opts.skip_snapshots) {
            (true, true) => &in_place_current,
            (true, false) => &in_place,
            (false, true) => &crate::fs::probe_current,
            (false, false) => &crate::fs::probe,
        };
        VolumeSource::open_full(dev, container, files, probe, opts, progress)
    }

    pub fn open_with(
        dev: Arc<dyn BlockDevice>,
        container: &str,
        files: Vec<PathBuf>,
        probe: Probe<'_>,
    ) -> Result<VolumeSource> {
        VolumeSource::open_full(
            dev,
            container,
            files,
            probe,
            &OpenOptions::default(),
            &mut |_| {},
        )
    }

    pub(crate) fn open_full(
        dev: Arc<dyn BlockDevice>,
        container: &str,
        files: Vec<PathBuf>,
        probe: Probe<'_>,
        opts: &OpenOptions,
        progress: &mut dyn FnMut(&str),
    ) -> Result<VolumeSource> {
        // Damage per file (ADR 0065 addendum 2026-11-27): reads of the container report the
        // damaged ranges they touch to the file being hashed.
        let dev: Arc<dyn BlockDevice> =
            Arc::new(crate::damage::DamageTracking::new(dev, container));
        let dev: Arc<dyn BlockDevice> = match &opts.abort {
            Some(abort) => Arc::new(AbortableDevice {
                inner: dev,
                abort: abort.clone(),
            }),
            None => dev,
        };
        let mut w = Walk {
            probe,
            keys: &opts.keys,
            mounted: Vec::new(),
            meta: Vec::new(),
            devices: Vec::new(),
            raw: Vec::new(),
            journals: HashMap::new(),
            wants_journal: Vec::new(),
            layers: Vec::new(),
            encrypted: Vec::new(),
            skipped: Vec::new(),
            first_err: None,
            no_volume_search: opts.no_volume_search,
        };
        let top = Node {
            prefix: None,
            location: "whole".into(),
            what: "the image".into(),
            part: None,
            start: 0,
            depth: 0,
        };
        w.expand(dev.clone(), &top)?;
        let mut chain = container.to_string();
        for l in &w.layers {
            chain.push('+');
            chain.push_str(l);
        }
        // Assign external journals: the file system is reopened with its journal
        // so that deleted files from the journal appear.
        for (i, uuid, what) in std::mem::take(&mut w.wants_journal) {
            let hex: String = uuid.iter().map(|b| format!("{b:02x}")).collect();
            match w.journals.get(&uuid) {
                Some(j) => match crate::fs::open_ext_with_journal(w.devices[i].clone(), j.clone()) {
                    Ok(fs) => w.mounted[i].1 = fs,
                    Err(e) => w.skipped.push(format!(
                        "{}: external journal {hex} not readable: {e}",
                        capitalize(&what)
                    )),
                },
                None => w.skipped.push(format!(
                    "{}: external journal {hex} is not in the image; deleted files from the journal are missing",
                    capitalize(&what)
                )),
            }
        }
        let mut volumes: Vec<(Option<String>, Arc<dyn BlockDevice>)> = w
            .mounted
            .iter()
            .map(|(p, _)| p.clone())
            .zip(w.devices.iter().cloned())
            .collect();
        volumes.extend(w.raw.iter().map(|(p, d, _)| (p.clone(), d.clone())));
        let mut carving = None;
        let mut only_carved = false;
        if let Some(c) = &opts.carve {
            let had_fs = !w.mounted.is_empty();
            carving = Some(run_carving(&mut w, c, opts.cancel.as_deref(), progress));
            only_carved = !had_fs && !w.mounted.is_empty();
        }
        if w.mounted.is_empty() {
            // Damaged container: the reason belongs in the message, otherwise only
            // "no file system" remains, without a hint at missing segments or unreadable chunks.
            let dw = dev.warnings();
            let err = if !dw.is_empty() {
                let why = w
                    .first_err
                    .take()
                    .map(|e| format!("; {e}"))
                    .unwrap_or_default();
                ImageError::corrupt(
                    "container",
                    format!(
                        "no readable file system ({chain}){why}; container: {}",
                        dw.iter().take(4).cloned().collect::<Vec<_>>().join("; ")
                    ),
                )
            } else if let Some(e) = w.first_err.take() {
                e
            } else {
                ImageError::Unsupported(format!(
                    "no supported file system found ({chain}); supported: {SUPPORTED}"
                ))
            };
            if !opts.allow_empty {
                return Err(err);
            }
            w.skipped.push(format!(
                "{err} – run without files; carving (--carve) can search the raw content"
            ));
        }
        let mut kinds: Vec<&str> = Vec::new();
        for (_, fs) in &w.mounted {
            // Carved files do not change the format chain – unless there is nothing else.
            if fs.kind() == "carved" && !only_carved {
                continue;
            }
            if !kinds.contains(&fs.kind()) {
                kinds.push(fs.kind());
            }
        }
        if !kinds.is_empty() {
            chain.push('+');
            chain.push_str(&kinds.join(","));
        }

        // Volumes with identifiers; carved pseudo file systems are not volumes.
        let volume_list: Vec<crate::Volume> = w
            .mounted
            .iter()
            .zip(&w.devices)
            .zip(&w.meta)
            .filter(|(((_, fs), _), _)| fs.kind() != "carved")
            .map(|(((prefix, fs), dev), (what, start, pname, ptype))| {
                let info = fs.volume_info();
                crate::Volume {
                    location: prefix.clone().unwrap_or_default(),
                    description: what.clone(),
                    filesystem: fs.kind().to_string(),
                    size: dev.size(),
                    offset: *start,
                    label: info.label,
                    serial: info.serial,
                    uuid: info.uuid,
                    partition_name: pname.clone(),
                    partition_type: ptype.clone(),
                }
            })
            .collect();
        let mut pairs: Vec<(Entry, (usize, usize))> = Vec::new();
        for (i, (prefix, fs)) in w.mounted.iter().enumerate() {
            let strip = prefix.as_ref().map_or(0, |p| p.len() + 1);
            for e in fs.entries() {
                let mut out = e.clone();
                if let Some(pre) = prefix {
                    out.path = format!("{pre}/{}", e.path);
                }
                pairs.push((out, (i, strip)));
            }
        }
        // Overview of the volumes as the generated file `$FLOW/volumes.json` (ADR 0057).
        let volumes_json = (opts.volumes_file && !volume_list.is_empty())
            .then(|| {
                serde_json::to_vec_pretty(&serde_json::json!({ "volumes": &volume_list })).ok()
            })
            .flatten();
        if let Some(j) = &volumes_json {
            pairs.push((
                Entry {
                    path: VOLUMES_FILE.to_string(),
                    size: j.len() as u64,
                    ..Entry::default()
                },
                (usize::MAX, 0),
            ));
        }
        pairs.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        pairs.dedup_by(|a, b| a.0.path == b.0.path);
        let (entries, targets) = pairs.into_iter().unzip();
        // Notes from the file systems (skipped damaged areas) go into the run report.
        for (prefix, fs) in &w.mounted {
            for warn in fs.warnings() {
                w.skipped.push(match prefix {
                    Some(p) => format!("{p}: {warn}"),
                    None => warn,
                });
            }
        }
        Ok(VolumeSource {
            kind: chain,
            filesystems: w.mounted.into_iter().map(|(_, fs)| fs).collect(),
            entries,
            targets,
            files,
            device: dev,
            skipped: w.skipped,
            encrypted: w.encrypted,
            volumes,
            carving,
            volume_list,
            volumes_json,
        })
    }

    /// The underlying block device (whole image).
    pub fn device(&self) -> Arc<dyn BlockDevice> {
        self.device.clone()
    }

    /// Partitions whose file system was recognised but could not be read (with reason).
    /// The run report is meant to list these.
    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }
}

/// Searches the unallocated space of all file systems and the leaves without a file system;
/// appends the finds as [`CarvedFs`] under the same prefix to `w.mounted`.
fn run_carving(
    w: &mut Walk<'_>,
    opts: &CarveOptions,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> CarveSummary {
    let mut summary = CarveSummary {
        fragments: opts.fragments,
        ..Default::default()
    };
    // (prefix, device, label, unallocated ranges, starts of recovered files)
    let mut jobs = Vec::new();
    for ((prefix, fs), dev) in w.mounted.iter().zip(&w.devices) {
        let what = match prefix {
            Some(p) => format!("{p} ({})", fs.kind()),
            None => fs.kind().to_string(),
        };
        match fs.unallocated() {
            Some(free) => {
                let mut skip: Vec<u64> = fs
                    .entries()
                    .iter()
                    .filter(|e| e.deleted.is_some())
                    .filter_map(|e| fs.data_offset(&e.path))
                    .collect();
                skip.sort_unstable();
                jobs.push((prefix.clone(), dev.clone(), what, free, skip));
            }
            None => summary.skipped.push(what),
        }
    }
    for (prefix, dev, what) in &w.raw {
        let free = crate::fs::FreeSpace::new(512, vec![(0, dev.size())], dev.size());
        let what = format!("{what} (without file system)");
        jobs.push((prefix.clone(), dev.clone(), what, free, Vec::new()));
    }
    for (prefix, dev, what, free, skip) in jobs {
        let bytes = free.bytes();
        if bytes == 0 {
            continue;
        }
        progress(&format!(
            "Carving {what}: searching {} of unallocated space …",
            human(bytes)
        ));
        let mut last = Instant::now();
        let run = carve::carve_full(
            dev.as_ref(),
            &free,
            opts,
            &skip,
            cancel,
            &mut |done, total| {
                if done < total && last.elapsed() >= Duration::from_secs(10) {
                    last = Instant::now();
                    let pct = done as f64 * 100.0 / total.max(1) as f64;
                    progress(&format!("Carving {what}: {pct:.0} %"));
                }
            },
        );
        let (found, small) = (run.found, run.filtered_small);
        summary.add(&found, bytes, small);
        for mut d in run.disks {
            progress(&format!(
                "Carving {what}: header of a virtual disk ({}) at byte {}{}",
                d.format,
                d.offset,
                if d.complete {
                    ", contiguous"
                } else {
                    ", rest fragmented or overwritten"
                }
            ));
            d.location = what.clone();
            summary.disk_headers.push(d);
        }
        let (whole, part) = found.iter().fold((0u64, 0u64), |(a, b), c| {
            if c.complete { (a + 1, b) } else { (a, b + 1) }
        });
        progress(&if opts.fragments {
            format!("Carving {what}: {whole} complete file(s), {part} fragment(s)")
        } else {
            format!("Carving {what}: {whole} file(s)")
        });
        if !found.is_empty() {
            let entries = found.iter().map(carve::Carved::entry).collect();
            // Keep `devices` and `meta` parallel to `mounted`.
            w.devices.push(dev.clone());
            w.meta.push((what, 0, None, None));
            w.mounted
                .push((prefix, Box::new(CarvedFs { dev, entries })));
        }
    }
    summary
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn path_safe(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Prefix per mounted file system; None without a partition table.
fn prefixes(parts: &[Option<&Partition>]) -> Vec<Option<String>> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for p in parts.iter().flatten() {
        if let Some(n) = p.name.as_deref() {
            *count.entry(n).or_default() += 1;
        }
    }
    let pnames: Vec<String> = parts
        .iter()
        .flatten()
        .map(|p| format!("p{}", p.index))
        .collect();
    parts
        .iter()
        .map(|p| {
            let p = (*p)?;
            let fallback = format!("p{}", p.index);
            Some(match p.name.as_deref() {
                // A name like `p3` must not collide with a fallback prefix.
                Some(n)
                    if path_safe(n)
                        && count.get(n) == Some(&1)
                        && !pnames.iter().any(|x| x == n) =>
                {
                    n.to_string()
                }
                _ => fallback,
            })
        })
        .collect()
}

/// Supported file systems, for the error message.
const SUPPORTED: &str = "ext2/3/4, XFS, btrfs, F2FS, APFS, HFS, HFS+, NTFS, FAT/exFAT, ISO 9660/Joliet, UDF, \
SquashFS, EROFS, YAFFS2, UFS, JFS, ReiserFS";

/// Nesting depth: image → table → volume manager → table → file system.
const MAX_DEPTH: usize = 5;

/// A node in the volume tree.
struct Node<'p> {
    /// Path prefix of all files below (None: root).
    prefix: Option<String>,
    /// Location for encryption entries (`whole`, `p2`, `p2/vg0-root`).
    location: String,
    /// Location in plain text for messages (`the image`, `Partition 2`, `Partition 2, lvm2 vg0-root`).
    what: String,
    /// Partition the device lies in (for type GUID/MBR type).
    part: Option<&'p Partition>,
    /// Absolute start offset in the image, as far as known.
    start: u64,
    depth: usize,
}

impl Node<'_> {
    fn child_prefix(&self, name: &str) -> String {
        match &self.prefix {
            Some(p) => format!("{p}/{name}"),
            None => name.to_string(),
        }
    }
    fn child_location(&self, name: &str) -> String {
        if self.depth == 0 && self.location == "whole" {
            name.to_string()
        } else {
            format!("{}/{name}", self.location)
        }
    }
    fn child_what(&self, what: &str) -> String {
        if self.depth == 0 {
            what.to_string()
        } else {
            format!("{}, {what}", self.what)
        }
    }
}

/// Recursive assembly (ADR 0026): encryption → volume manager (LDM, LVM2, MD-RAID) →
/// hybrid ISO → partition table → file system.
struct Walk<'a> {
    probe: Probe<'a>,
    keys: &'a Keys,
    mounted: Vec<(Option<String>, Box<dyn FileSystem>)>,
    /// Parallel to `mounted`: the device of the file system.
    devices: Vec<Arc<dyn BlockDevice>>,
    /// Leaves without a readable file system (prefix, device, label): candidates for carving.
    raw: Vec<(Option<String>, Arc<dyn BlockDevice>, String)>,
    /// External ext journal devices by UUID and the file systems (index in `mounted`) that
    /// require one (ADR 0028).
    journals: HashMap<[u8; 16], Arc<dyn BlockDevice>>,
    wants_journal: Vec<(usize, [u8; 16], String)>,
    /// Layers of the format chain in order of appearance (`gpt`, `luks2`, `lvm2`, …).
    layers: Vec<String>,
    encrypted: Vec<EncryptedVolume>,
    skipped: Vec<String>,
    first_err: Option<ImageError>,
    /// Parallel to `mounted`: location, start offset, partition name and type.
    meta: Vec<(String, u64, Option<String>, Option<String>)>,
    /// [`OpenOptions::no_volume_search`].
    no_volume_search: bool,
}

impl Walk<'_> {
    fn layer(&mut self, name: &str) {
        if !self.layers.iter().any(|l| l == name) {
            self.layers.push(name.to_string());
        }
    }

    fn skip(&mut self, what: &str, e: ImageError) {
        self.skipped.push(format!("{}: {e}", capitalize(what)));
        self.first_err.get_or_insert(e);
    }

    /// Errors at the root abort (as before); below it only the branch is skipped.
    fn fail(&mut self, n: &Node<'_>, e: ImageError) -> Result<()> {
        if n.depth == 0 {
            return Err(e);
        }
        self.skip(&n.what, e);
        Ok(())
    }

    fn expand(&mut self, dev: Arc<dyn BlockDevice>, n: &Node<'_>) -> Result<()> {
        // 1. Encryption: unlock; without a matching key skip only this branch.
        let known = self.encrypted.len();
        let dev = match crate::crypt::prepare_at(
            dev,
            n.part,
            n.location.clone(),
            n.what.clone(),
            n.start,
            self.keys,
            &mut self.encrypted,
        ) {
            Ok(d) => d,
            Err(e @ (ImageError::Encrypted(_) | ImageError::KeyRejected(_))) => {
                return self.fail(n, e);
            }
            // Damaged metadata of an encrypted volume: leave out only this branch.
            Err(e) if n.depth > 0 => {
                self.skip(&n.what, e);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let unlocked = self.encrypted.len() > known;
        // Caveats of the decryption (LUKS2 re-encryption in progress) belong in the run report.
        let caveats: Vec<String> = self.encrypted[known..]
            .iter()
            .filter_map(|v| v.warning.clone())
            .collect();
        for w in caveats {
            self.skipped.push(format!("{}: {w}", capitalize(&n.what)));
        }
        if unlocked {
            let schemes: Vec<String> = self.encrypted[known..]
                .iter()
                .filter(|v| v.unlocked)
                .map(|v| v.scheme.clone())
                .collect();
            for s in schemes {
                self.layer(&s);
            }
        } else if let Some(p) = n.part {
            // The partition type only decides if the volume was not already recognised and
            // unlocked by its header – otherwise a GPT partition typed as LUKS would never
            // be readable, even with a key.
            // Locked or unsupported partition types: skip only this partition.
            if let Err(e) = partition::check_partition_type(p) {
                self.skip(&n.what, e);
                return Ok(());
            }
        }
        let mut head = vec![0u8; crate::fs::HEAD_LEN.min(usize::try_from(dev.size()).unwrap_or(0))];
        if let Err(e) = dev.read_exact_at(0, &mut head) {
            return self.fail(n, e.into());
        }

        // 2. Volume manager.
        if n.depth < MAX_DEPTH {
            let whole_disk = n.depth == 0;
            match crate::volmgr::assemble(&dev, &head, n.part, whole_disk) {
                Ok(Some(a)) => {
                    self.layer(a.scheme);
                    for w in &a.warnings {
                        self.skipped.push(format!("{}: {w}", capitalize(&n.what)));
                    }
                    let names = volume_names(&a.volumes);
                    for (v, name) in a.volumes.iter().zip(names) {
                        let child = Node {
                            prefix: Some(n.child_prefix(&name)),
                            location: n.child_location(&name),
                            what: n.child_what(&format!("{} {name}", a.scheme)),
                            part: None,
                            start: n.start.saturating_add(v.start.unwrap_or(0)),
                            depth: n.depth + 1,
                        };
                        self.expand(v.dev.clone(), &child)?;
                    }
                    return Ok(());
                }
                Ok(None) => {}
                Err(e) => {
                    // An unreadable volume manager is no reason to abort: there may still be
                    // a file system or a table.
                    self.skip(&n.what, e);
                }
            }
        }

        // 3. Hybrid ISO (ISO 9660/UDF plus MBR/GPT/APM): the optical file system wins.
        let table = if crate::fs::is_optical(&head) || n.depth >= MAX_DEPTH {
            None
        } else if n.part.is_some() {
            // Inside a partition only a BSD disklabel (FreeBSD/NetBSD/OpenBSD slice).
            n.part
                .filter(|p| matches!(p.mbr_type, Some(0xA5 | 0xA6 | 0xA9)))
                .and_then(|_| partition::read_bsd(dev.as_ref()))
                .map(|p| (partition::Scheme::Bsd, p))
        } else {
            let mut warns = Vec::new();
            let t = partition::read_table_warn(dev.as_ref(), &mut warns);
            for w in warns {
                self.skipped.push(format!("{}: {w}", capitalize(&n.what)));
            }
            t
        };

        // 4. Partition table.
        if let Some((scheme, parts)) = table {
            self.layer(scheme.name());
            let names = prefixes(&parts.iter().map(Some).collect::<Vec<_>>());
            for (p, name) in parts.iter().zip(names) {
                let name = name.unwrap_or_else(|| format!("p{}", p.index));
                let slice: Arc<dyn BlockDevice> =
                    Arc::new(SliceDevice::new(dev.clone(), p.start, p.len));
                let child = Node {
                    prefix: Some(n.child_prefix(&name)),
                    location: n.child_location(&format!("p{}", p.index)),
                    what: n.child_what(&format!("Partition {}", p.index)),
                    part: Some(p),
                    start: n.start.saturating_add(p.start),
                    depth: n.depth + 1,
                };
                self.expand(slice, &child)?;
            }
            if n.part.is_none() && !self.no_volume_search {
                self.unpartitioned(&dev, n, &parts)?;
            }
            return Ok(());
        }

        // 5. File system. A broken file system in one partition does not prevent reading
        // the others; it is reported in `skipped()`.
        // An external ext journal is not a file system: remember it, the assignment follows at the end.
        if let Some(uuid) = crate::fs::ext_journal_device(&head) {
            self.journals.insert(uuid, dev);
            return Ok(());
        }
        let raw = (n.prefix.clone(), dev.clone(), n.what.clone());
        // Recognising and reading the file system as an activity (ADR 0065): a panic becomes an
        // error of this volume; if it crashes or hangs the process, the next attempt skips
        // the volume and reads it only raw (carving).
        let key = format!("volume:{}@{}", n.what, n.start);
        if let Some(c) = flown6_guard::skipped(&key) {
            self.raw.push(raw);
            self.skipped
                .push(format!("{}: file system {}", n.what, c.message()));
            return Ok(());
        }
        let act = flown6_guard::enter(&key, flown6_guard::Budget::for_bytes(dev.size()));
        let probed =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.probe)(dev.clone())))
                .unwrap_or_else(|p| {
                    let msg = flown6_guard::take_panic()
                        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                        .or_else(|| p.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown".into());
                    Err(crate::ImageError::Unsupported(format!(
                        "internal error while reading the file system: {msg}"
                    )))
                });
        drop(act);
        match probed {
            Ok(Some(fs)) => {
                // A truncated image (acquisition aborted, copy incomplete): the file systems
                // only see a device that ends early and would lose files or read missing blocks
                // silently. Say so once per volume.
                if let Some(len) = declared_fs_len(&head)
                    && len > dev.size()
                {
                    self.skipped.push(format!(
                        "{}: {} {} MiB according to its header, but only {} MiB in the image – truncated image; files and file parts beyond the end are missing or unreadable",
                        capitalize(&n.what),
                        fs.kind(),
                        len >> 20,
                        dev.size() >> 20
                    ));
                }
                if let Some(uuid) = crate::fs::ext_wants_journal(&head) {
                    self.wants_journal
                        .push((self.mounted.len(), uuid, n.what.clone()));
                }
                self.mounted.push((n.prefix.clone(), fs));
                self.meta.push((
                    n.what.clone(),
                    n.start,
                    n.part.and_then(|p| p.name.clone()),
                    n.part.and_then(|p| {
                        p.type_guid
                            .clone()
                            .or_else(|| p.mbr_type.map(|t| format!("0x{t:02X}")))
                            .or_else(|| p.type_name.clone())
                    }),
                ));
                self.devices.push(dev);
            }
            Ok(None) => {
                // Neither table nor file system at the start of the image: search for lost partitions
                // (ADR 0065), e.g. with a zeroed partition table.
                if !(n.depth == 0 && !self.no_volume_search && self.lost_partitions(&dev, n)?) {
                    self.raw.push(raw);
                }
            }
            Err(e)
                if n.depth == 0
                    && !self.no_volume_search
                    && !matches!(
                        e,
                        ImageError::Unsupported(_)
                            | ImageError::Encrypted(_)
                            | ImageError::KeyRejected(_)
                    )
                    && self.lost_partitions(&dev, n)? =>
            {
                self.skipped.push(format!("{}: {e}", capitalize(&n.what)));
            }
            // A damaged file system is exactly a case for carving. At the root
            // the error remains if carving finds nothing either.
            Err(e) => {
                self.raw.push(raw);
                if n.depth == 0 {
                    self.first_err = Some(e);
                    return Ok(());
                }
                return self.fail(n, e);
            }
        }
        Ok(())
    }
}

/// Smaller gaps between partitions are not examined (alignment, GPT copies).
const MIN_GAP: u64 = 1 << 20;
/// Grid on which unpartitioned space is searched for file systems.
const GAP_STEP: u64 = 1 << 20;
/// At most this many hits per gap (protection against repeating patterns).
const MAX_GAP_HITS: usize = 64;

impl Walk<'_> {
    /// Unpartitioned space (ADR 0028): gaps between the partitions of at least [`MIN_GAP`]
    /// are first searched for file systems – a deleted or lost partition
    /// yields its files with names. The start of the gap and every
    /// [`GAP_STEP`] boundary are checked for the signature of a file system or encrypted volume;
    /// a hit is read like a partition (prefix `unpartitioned-<sector>`).
    /// The rest counts as a leaf without a file system and is searched in full when carving.
    fn unpartitioned(
        &mut self,
        dev: &Arc<dyn BlockDevice>,
        n: &Node<'_>,
        parts: &[Partition],
    ) -> Result<()> {
        let mut used: Vec<(u64, u64)> = parts
            .iter()
            .map(|p| (p.start, p.start.saturating_add(p.len)))
            .collect();
        used.sort_unstable();
        let mut gaps = Vec::new();
        let mut at = 0u64;
        for (start, end) in used.into_iter().chain([(dev.size(), dev.size())]) {
            if start > at && start - at >= MIN_GAP {
                gaps.push((at, start));
            }
            at = at.max(end);
        }
        for (start, end) in gaps {
            let mut bounds = vec![start];
            let mut hits = Vec::new();
            let mut head = [0u8; 4096];
            let mut pos = start;
            // As with `lost_partitions`, only search the first `LOST_LIMIT` bytes of a gap: a
            // gap of several TB would otherwise mean millions of reads (with E01 one chunk each).
            let scan_end = end.min(start.saturating_add(LOST_LIMIT));
            while pos + 4096 <= scan_end && hits.len() < MAX_GAP_HITS {
                // Sector 0 of the device holds the partition table itself.
                if pos > 0 && dev.read_exact_at(pos, &mut head).is_ok() && looks_like_volume(&head)
                {
                    hits.push(pos);
                    if pos != start {
                        bounds.push(pos);
                    }
                }
                pos = (pos / GAP_STEP + 1) * GAP_STEP;
            }
            bounds.push(end);
            for w in bounds.windows(2) {
                let (a, b) = (w[0], w[1]);
                let name = format!("unpartitioned-{}", a / 512);
                let slice: Arc<dyn BlockDevice> = Arc::new(SliceDevice::new(dev.clone(), a, b - a));
                let child = Node {
                    prefix: Some(n.child_prefix(&name)),
                    location: n.child_location(&name),
                    what: n.child_what(&format!("unpartitioned space from sector {}", a / 512)),
                    part: None,
                    start: n.start.saturating_add(a),
                    depth: n.depth + 1,
                };
                if !hits.contains(&a) {
                    self.raw
                        .push((child.prefix.clone(), slice, child.what.clone()));
                    continue;
                }
                // A signature is not yet a readable file system: errors of this attempt
                // are not notes for the run report.
                let (skipped, first_err) = (self.skipped.len(), self.first_err.take());
                let before = self.mounted.len();
                let r = self.expand(slice, &child);
                self.skipped.truncate(skipped);
                self.first_err = first_err;
                r?;
                if self.mounted.len() > before {
                    self.layer("unpartitioned");
                }
            }
        }
        Ok(())
    }
}

/// Search for lost partitions: grid, range, time and number of hits.
const LOST_STEP: u64 = 1 << 20;
const LOST_LIMIT: u64 = 64 << 30;
const LOST_TIME: std::time::Duration = std::time::Duration::from_secs(20);
const LOST_MAX_HITS: usize = 32;

impl Walk<'_> {
    /// Device without a readable partition table and without a file system at the start (ADR 0065):
    /// searches for file systems at common partition starts (sector 63, every MiB) – by signature
    /// (like [`Walk::unpartitioned`]) or by an ext superblock copy whose group number
    /// gives the partition start (primary superblock destroyed as well). Limited to the first
    /// [`LOST_LIMIT`] bytes and [`LOST_TIME`]; no further search beyond a found file system of
    /// known size. Hits that can be read are mounted like gaps
    /// (`unpartitioned-<sector>`); `true` if at least one file system was read.
    fn lost_partitions(&mut self, dev: &Arc<dyn BlockDevice>, n: &Node<'_>) -> Result<bool> {
        let size = dev.size();
        let t0 = std::time::Instant::now();
        let mut hits: Vec<(u64, Option<u64>, Option<u64>)> = Vec::new();
        let mut head = [0u8; 4096];
        let mut skip_to = 0u64;
        let mut pos = 63 * 512;
        while pos + 4096 <= size.min(LOST_LIMIT)
            && hits.len() < LOST_MAX_HITS
            && t0.elapsed() < LOST_TIME
        {
            let next = (pos / LOST_STEP + 1) * LOST_STEP;
            if pos < skip_to || dev.read_exact_at(pos, &mut head).is_err() {
                pos = next;
                continue;
            }
            let hit = if looks_like_volume(&head) {
                Some((pos, volume_len(&head), None))
            } else {
                // Copy at the grid position (block size ≥ 2 KiB) or 1024 behind it (1 KiB).
                [0usize, 1024].into_iter().find_map(|o| {
                    crate::fs::ext_backup_origin(&head[o..o + 1024], pos + o as u64)
                        .filter(|&(start, _, _)| start >= skip_to && start % 512 == 0)
                        .map(|(start, g, len)| (start, Some(len), Some(g)))
                })
            };
            if let Some((start, len, g)) = hit
                && !hits.iter().any(|h| h.0 == start)
            {
                hits.push((start, len, g));
                if let Some(l) = len {
                    skip_to = skip_to.max(start.saturating_add(l));
                }
            }
            pos = next;
        }
        hits.sort_by_key(|h| h.0);
        let mut found = Vec::new();
        for (i, &(start, len, g)) in hits.iter().enumerate() {
            let end = hits.get(i + 1).map_or(size, |h| h.0);
            let end = len.map_or(end, |l| start.saturating_add(l).min(size));
            if end <= start {
                continue;
            }
            let name = format!("unpartitioned-{}", start / 512);
            let slice: Arc<dyn BlockDevice> =
                Arc::new(SliceDevice::new(dev.clone(), start, end - start));
            let child = Node {
                prefix: Some(n.child_prefix(&name)),
                location: n.child_location(&name),
                what: n.child_what(&format!("lost partition from sector {}", start / 512)),
                part: None,
                start: n.start.saturating_add(start),
                depth: n.depth + 1,
            };
            let (skipped, first_err) = (self.skipped.len(), self.first_err.take());
            let (before, raw_before) = (self.mounted.len(), self.raw.len());
            let r = self.expand(slice, &child);
            self.first_err = first_err;
            r?;
            if self.mounted.len() > before {
                let how = g.map_or(String::new(), |g| {
                    format!(" (found via the superblock copy in group {g})")
                });
                self.skipped.insert(
                    skipped,
                    format!(
                        "{}: no partition table readable; file system found from sector {}{how}",
                        capitalize(&n.what),
                        start / 512
                    ),
                );
                found.push((start, end));
            } else {
                // A signature is not yet a readable file system.
                self.skipped.truncate(skipped);
                self.raw.truncate(raw_before);
            }
        }
        if found.is_empty() {
            return Ok(false);
        }
        self.layer("unpartitioned");
        // The rest is left for carving.
        let mut at = 0u64;
        for (a, b) in found.into_iter().chain([(size, size)]) {
            if a > at && a - at >= MIN_GAP {
                let name = format!("unpartitioned-{}", at / 512);
                self.raw.push((
                    Some(n.child_prefix(&name)),
                    Arc::new(SliceDevice::new(dev.clone(), at, a - at)),
                    n.child_what(&format!("unpartitioned space from sector {}", at / 512)),
                ));
            }
            at = at.max(b);
        }
        Ok(true)
    }
}

/// Size of a volume according to its header (ext, NTFS, FAT, XFS); `None` if unknown.
fn volume_len(h: &[u8; 4096]) -> Option<u64> {
    let le16 = |o: usize| u16::from_le_bytes([h[o], h[o + 1]]) as u64;
    let le32 = |o: usize| u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]) as u64;
    let len = if h[1080..1082] == [0x53, 0xEF] {
        let mut blocks = le32(1024 + 4);
        if le32(1024 + 96) & 0x80 != 0 {
            blocks |= le32(1024 + 0x150) << 32;
        }
        blocks.checked_mul(1024u64 << le32(1024 + 24).min(6))
    } else if h[3..11] == *b"NTFS    " {
        u64::from_le_bytes(h[0x28..0x30].try_into().ok()?)
            .checked_add(1)?
            .checked_mul(le16(11))
    } else if h[0..4] == *b"XFSB" {
        let bs = u32::from_be_bytes(h[4..8].try_into().ok()?) as u64;
        u64::from_be_bytes(h[8..16].try_into().ok()?).checked_mul(bs)
    } else if h[54..58] == *b"FAT1" || h[82..87] == *b"FAT32" {
        let n = if le16(19) != 0 { le16(19) } else { le32(32) };
        n.checked_mul(le16(11))
    } else {
        None
    };
    len.filter(|&l| l > 0)
}

/// Size of the file system at the start of `head` (at least the first 4 KiB; with 128 KiB
/// Btrfs too) according to its header: [`volume_len`] plus exFAT, F2FS, HFS+/HFSX, APFS and
/// Btrfs. `None` if unknown.
fn declared_fs_len(head: &[u8]) -> Option<u64> {
    let first: &[u8; 4096] = head.get(..4096)?.try_into().ok()?;
    if let Some(l) = volume_len(first) {
        return Some(l);
    }
    let at = |o: usize, m: &[u8]| head.get(o..o + m.len()) == Some(m);
    let le = |o: usize, n: usize| -> Option<u64> {
        let b = head.get(o..o + n)?;
        Some(b.iter().rev().fold(0u64, |a, &x| (a << 8) | u64::from(x)))
    };
    let be32 = |o: usize| -> Option<u64> {
        Some(u32::from_be_bytes(head.get(o..o + 4)?.try_into().ok()?) as u64)
    };
    let len = if at(3, b"EXFAT   ") {
        // VolumeLength in sectors, BytesPerSectorShift.
        let shift = le(108, 1)?;
        (9..=12)
            .contains(&shift)
            .then(|| le(72, 8))
            .flatten()?
            .checked_mul(1 << shift)
    } else if at(1024, &[0x10, 0x20, 0xF5, 0xF2]) {
        // F2FS: log block size, block count.
        let log = le(1024 + 16, 4)?;
        (log == 12)
            .then(|| le(1024 + 36, 8))
            .flatten()?
            .checked_mul(1 << log)
    } else if at(1024, b"H+\0\x04") || at(1024, b"HX\0\x05") {
        // HFS+ volume header: block size, total blocks.
        be32(1024 + 40)?.checked_mul(be32(1024 + 44)?)
    } else if at(32, b"NXSB") {
        // APFS container superblock: block size, block count.
        le(36, 4)?.checked_mul(le(40, 8)?)
    } else if at(0x10040, b"_BHRfS_M") {
        // Btrfs: total_bytes (all devices; a single device is the common case).
        let devs = le(0x10088, 8)?;
        (devs == 1).then(|| le(0x10070, 8)).flatten()
    } else {
        None
    };
    len.filter(|&l| l > 0)
}

/// Does the start of a range carry the signature of a file system or encrypted volume?
/// Only formats whose identifier lies in the first 4096 bytes.
pub(crate) fn looks_like_volume(h: &[u8; 4096]) -> bool {
    let at = |o: usize, m: &[u8]| h.get(o..o + m.len()) == Some(m);
    let boot = at(510, &[0x55, 0xAA]);
    (boot && (at(3, b"NTFS    ") || at(3, b"EXFAT   ") || at(3, b"-FVE-FS-")))
        || (boot && (at(54, b"FAT1") || at(82, b"FAT32")) && h[11] == 0 && h[12].is_power_of_two())
        || at(1080, &[0x53, 0xEF])
            && h[1024..1028] != [0; 4]
            && u32::from_le_bytes([h[1048], h[1049], h[1050], h[1051]]) <= 6
        || at(0, b"XFSB")
        || at(32, b"NXSB")
        || at(1024, b"H+\0\x04")
        || at(1024, b"HX\0\x05")
        || at(1024, &[0x10, 0x20, 0xF5, 0xF2])
        || at(0, b"LUKS\xba\xbe")
        || at(512, b"LABELONE")
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Unique names usable as paths for logical volumes (`v<N>` as fallback).
fn volume_names(vols: &[crate::volmgr::Volume]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    vols.iter()
        .enumerate()
        .map(|(i, v)| {
            let base = if path_safe(&v.name) {
                v.name.clone()
            } else {
                format!("v{}", i + 1)
            };
            let k = seen.entry(base.clone()).or_default();
            *k += 1;
            if *k == 1 { base } else { format!("{base}-{k}") }
        })
        .collect()
}

impl ImageSource for VolumeSource {
    fn kind(&self) -> String {
        self.kind.clone()
    }

    fn warnings(&self) -> Vec<String> {
        // Notes from the container (missing segments, unreadable ranges) first; they grow
        // while reading and are therefore queried anew each time.
        let mut w = self.device.warnings();
        w.extend(self.skipped.iter().cloned());
        w
    }

    fn encrypted(&self) -> Vec<EncryptedVolume> {
        self.encrypted.clone()
    }

    fn volumes(&self) -> Vec<crate::Volume> {
        self.volume_list.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let Ok(i) = self.entries.binary_search_by(|x| x.path.as_str().cmp(path)) else {
            // Carved file of an earlier run: the path names offset and length.
            return self
                .volumes
                .iter()
                .find_map(|(prefix, dev)| {
                    let inner = match prefix {
                        Some(p) => path.strip_prefix(p.as_str())?.strip_prefix('/')?,
                        None => path,
                    };
                    open_carved(dev, inner)
                })
                .ok_or_else(|| ImageError::NoSuchFile(path.to_string()));
        };
        let (fs, strip) = self.targets[i];
        if fs == usize::MAX {
            let j = self.volumes_json.clone().unwrap_or_default();
            return Ok(Box::new(std::io::Cursor::new(j)));
        }
        let inner = self.entries[i].path.get(strip..).unwrap_or_default();
        self.filesystems[fs].open(inner)
    }

    fn carving(&self) -> Option<CarveSummary> {
        self.carving.clone()
    }

    fn image_hash(&self) -> Result<String> {
        hash_files(&self.files)
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let i = self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .ok()?;
        let (fs, strip) = self.targets[i];
        self.filesystems
            .get(fs)?
            .allocated(self.entries[i].path.get(strip..)?)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::{BlockReader, MemDevice};

    /// Test file system: block 0 starts with `TESTFS`, followed by lines `name=length`; the
    /// file contents follow one after another from byte 512.
    pub(crate) struct TestFs {
        dev: Arc<dyn BlockDevice>,
        entries: Vec<(Entry, u64)>,
        plain: Vec<Entry>,
    }

    impl FileSystem for TestFs {
        fn kind(&self) -> &'static str {
            "testfs"
        }
        fn entries(&self) -> &[Entry] {
            &self.plain
        }
        fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
            let (e, off) = self
                .entries
                .iter()
                .find(|(e, _)| e.path == path)
                .ok_or_else(|| ImageError::NoSuchFile(path.into()))?;
            Ok(Box::new(BlockReader::new(Arc::new(SliceDevice::new(
                self.dev.clone(),
                *off,
                e.size,
            )))))
        }
    }

    pub(crate) fn test_probe(dev: Arc<dyn BlockDevice>) -> Result<Option<Box<dyn FileSystem>>> {
        let mut head = vec![0u8; 512];
        if dev.read_exact_at(0, &mut head).is_err() || !head.starts_with(b"TESTFS\n") {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&head[7..]);
        let mut off = 512;
        let mut entries = Vec::new();
        for line in text.split('\n').take_while(|l| l.contains('=')) {
            let (n, l) = line.split_once('=').unwrap_or_default();
            let len: u64 = l.trim_end_matches('\0').parse().unwrap_or(0);
            entries.push((Entry::new(n, len), off));
            off += len;
        }
        let plain = entries.iter().map(|(e, _)| e.clone()).collect();
        Ok(Some(Box::new(TestFs {
            dev,
            entries,
            plain,
        })))
    }

    pub(crate) fn test_fs_bytes(files: &[(&str, &[u8])], total: usize) -> Vec<u8> {
        let mut v = b"TESTFS\n".to_vec();
        for (n, d) in files {
            v.extend_from_slice(format!("{n}={}\n", d.len()).as_bytes());
        }
        v.resize(512, 0);
        for (_, d) in files {
            v.extend_from_slice(d);
        }
        v.resize(total.max(v.len()), 0);
        v
    }

    fn read_all(src: &dyn ImageSource, p: &str) -> Vec<u8> {
        let mut r = src.open(p).unwrap();
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut r, &mut v).unwrap();
        v
    }

    #[test]
    fn whole_device_without_prefix() {
        let img = test_fs_bytes(&[("a/b.txt", b"hallo"), ("c", b"xyz")], 4096);
        let src =
            VolumeSource::open_with(Arc::new(MemDevice(img)), "raw", vec![], &test_probe).unwrap();
        assert_eq!(src.kind(), "raw+testfs");
        let paths: Vec<_> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["a/b.txt", "c"]);
        assert_eq!(read_all(&src, "a/b.txt"), b"hallo");
    }

    fn gpt_image(names: &[&str]) -> Vec<u8> {
        // 512-byte sectors: protective MBR, header LBA1, entries LBA2..33, partitions from LBA 64, 16 sectors each.
        let total = 64 + 16 * names.len() + 34;
        let mut img = vec![0u8; total * 512];
        img[446 + 4] = 0xEE;
        img[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        img[446 + 12..446 + 16].copy_from_slice(&(total as u32 - 1).to_le_bytes());
        img[510] = 0x55;
        img[511] = 0xAA;
        let mut entries = vec![0u8; 128 * 128];
        for (i, n) in names.iter().enumerate() {
            let e = &mut entries[i * 128..(i + 1) * 128];
            e[0] = 0xAF; // any type
            let first = 64 + 16 * i as u64;
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&(first + 15).to_le_bytes());
            for (k, u) in n.encode_utf16().enumerate() {
                e[56 + 2 * k..58 + 2 * k].copy_from_slice(&u.to_le_bytes());
            }
            let fs = test_fs_bytes(&[("f.txt", n.as_bytes())], 16 * 512);
            img[first as usize * 512..(first as usize + 16) * 512].copy_from_slice(&fs);
        }
        img[1024..1024 + entries.len()].copy_from_slice(&entries);
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        img[512..604].copy_from_slice(&h);
        gpt_recrc(&mut img);
        img
    }

    /// Recompute the checksums of GPT entries and header (after changes to the entries).
    pub(crate) fn gpt_recrc(img: &mut [u8]) {
        let mut c = flate2::Crc::new();
        c.update(&img[1024..1024 + 128 * 128]);
        let sum = c.sum();
        img[512 + 88..512 + 92].copy_from_slice(&sum.to_le_bytes());
        img[512 + 16..512 + 20].fill(0);
        let mut c = flate2::Crc::new();
        c.update(&img[512..604]);
        let sum = c.sum();
        img[512 + 16..512 + 20].copy_from_slice(&sum.to_le_bytes());
    }

    #[test]
    fn gpt_prefixes() {
        let img = gpt_image(&["userdata", "sys tem", "dup", "dup", "p1"]);
        let src =
            VolumeSource::open_with(Arc::new(MemDevice(img)), "raw", vec![], &test_probe).unwrap();
        assert_eq!(src.kind(), "raw+gpt+testfs");
        let paths: Vec<_> = src.entries().iter().map(|e| e.path.as_str()).collect();
        // userdata is unique and usable as a path; "sys tem" contains a space; "dup" is
        // duplicated; "p1" collides with a fallback prefix.
        assert_eq!(
            paths,
            vec![
                "p2/f.txt",
                "p3/f.txt",
                "p4/f.txt",
                "p5/f.txt",
                "userdata/f.txt"
            ]
        );
        assert_eq!(read_all(&src, "userdata/f.txt"), b"userdata");
        assert_eq!(read_all(&src, "p4/f.txt"), b"dup");
    }

    /// Type GUID "Linux LUKS" (CA7D7CCB-63ED-4C53-861C-1742536059CC) in GPT byte order.
    const LUKS_TYPE: [u8; 16] = [
        0xCB, 0x7C, 0x7D, 0xCA, 0xED, 0x63, 0x53, 0x4C, 0x86, 0x1C, 0x17, 0x42, 0x53, 0x60, 0x59,
        0xCC,
    ];

    /// A partition recognised as encrypted only by its partition type (here without a LUKS header)
    /// is skipped and reported; previously the whole image aborted with `Encrypted`.
    #[test]
    fn locked_partition_type_skips_only_that_partition() {
        let mut img = gpt_image(&["a", "b"]);
        img[1024..1040].copy_from_slice(&LUKS_TYPE);
        gpt_recrc(&mut img);
        let src = VolumeSource::open_with(Arc::new(MemDevice(img.clone())), "raw", vec![], &|_| {
            Ok(None)
        });
        assert!(matches!(src, Err(ImageError::Encrypted(_))));
        let src =
            VolumeSource::open_with(Arc::new(MemDevice(img)), "raw", vec![], &test_probe).unwrap();
        let paths: Vec<_> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["b/f.txt"]);
        let w = src.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].starts_with("Partition 1:") && w[0].contains("LUKS"),
            "{w:?}"
        );
    }

    #[test]
    fn no_filesystem_is_error() {
        let src = VolumeSource::open_with(
            Arc::new(MemDevice(vec![0u8; 4096])),
            "raw",
            vec![],
            &test_probe,
        );
        assert!(matches!(src, Err(ImageError::Unsupported(_))));
    }

    #[test]
    fn corrupt_gpt_never_panics() {
        let img = gpt_image(&["a", "b"]);
        for cut in (0..img.len()).step_by(509) {
            let _ = VolumeSource::open_with(
                Arc::new(MemDevice(img[..cut].to_vec())),
                "raw",
                vec![],
                &test_probe,
            );
        }
        let mut img2 = img.clone();
        for i in (1024..1024 + 256).step_by(7) {
            img2[i] ^= 0xFF;
        }
        let _ = VolumeSource::open_with(Arc::new(MemDevice(img2)), "raw", vec![], &test_probe);
    }
}
