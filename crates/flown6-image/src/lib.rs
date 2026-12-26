//! Image access: a trait [`ImageSource`] with `entries()`, `open()` and `hash()`.
//!
//! Two layers: *containers* yield either files directly (directory, tar/zip,
//! backups) or a block stream ([`BlockDevice`]: raw, E01, AFF4, VMDK, …); the
//! *file system* layer turns blocks into files (ext4, F2FS, APFS, HFS+, NTFS, FAT/exFAT).
//! [`open_image`] detects the format by content, not by extension.
//!
//! Rules: read only; no paths outside the image (symlinks are not followed);
//! no panic on broken input; encrypted volumes are detected and, with a known
//! key, decrypted while reading ([`crypt`], ADR 0023).

pub mod block;
mod bytes;
pub mod carve;
pub mod container;
pub mod crypt;
pub mod damage;
pub mod detect;
pub mod diag;
pub mod directory;
pub mod fs;
pub mod hash;
mod hostfile;
pub mod mailbox;
pub mod nested;
pub mod onenote;
pub mod partition;
pub mod prefetch;
pub mod prefixed;
mod realnames;
pub use realnames::wrap as with_real_names;
pub mod versions;
pub mod volmgr;

use std::io::{Read, Seek};

pub use block::{BlockDevice, BlockReader, FileDevice, MemDevice, SliceDevice};
pub use carve::{CarveOptions, CarveSummary};
pub use container::ewf::StoredHashes;
pub use container::volume::{OpenOptions, VOLUMES_FILE, VolumeSource};
pub use detect::{
    Container, open_container, open_image, open_image_opts, open_image_with, stored_file_hashes,
    stored_file_names, stored_hashes,
};
pub use hostfile::open_container_uncached;
/// From this size on, parallel read-ahead pays off when hashing.
pub const PREFETCH_FROM: u64 = 64 << 20;

pub use hash::{HashAlgos, Hashes, hash_reader, hash_reader_with};

/// A file in the image. Paths are relative, separated by `/`, without a leading `/`,
/// without `.`/`..` segments; with several partitions, prefixed (e.g. `p3/` or the volume name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    /// Timestamp in Unix seconds from the file system (None if unknown).
    pub mtime: Option<i64>,
    pub ctime: Option<i64>,
    pub atime: Option<i64>,
    pub btime: Option<i64>,
    /// Inode, MFT entry, catalog ID or index in the container, as text.
    pub inode: Option<String>,
    /// Deleted, or only present in an earlier state (ADR 0026): name of the state,
    /// e.g. `session-1`, `gen-4711`, `unalloc`. No colon. The path then lies under
    /// [`DELETED_DIR`]`/<state>/…` (see [`deleted_path`]). `None` for allocated files.
    pub deleted: Option<String>,
    /// File attributes as in Windows (`FILE_ATTRIBUTE_*`: 0x1 read-only, 0x2 hidden,
    /// 0x4 system, 0x20 archive …) from NTFS `$STANDARD_INFORMATION` or the FAT/exFAT entry.
    /// `None` for file systems without such attributes.
    pub attributes: Option<u32>,
    /// Name of the alternate data stream (NTFS) if the entry is a named data stream;
    /// the path then ends in `:<stream>`. `None` for the main stream and other file systems.
    pub stream: Option<String>,
    /// Size recorded in the file system metadata when it differs from `size` because the
    /// content is not recoverable: a deleted NTFS file whose clusters were reused is listed with
    /// size 0 (name and metadata only), the size from its MFT record is kept here. `None` otherwise.
    pub recorded_size: Option<u64>,
    /// Which of the times above are local wall-clock time of the writing computer with an unknown
    /// zone, stored as if they were UTC (bits [`LOCAL_MTIME`], [`LOCAL_CTIME`], [`LOCAL_ATIME`],
    /// [`LOCAL_BTIME`]): FAT, exFAT entries without the UTC-offset flag, classic HFS. 0 = all
    /// times are UTC (or absent).
    pub local_times: u8,
    /// Sub-second part of `mtime`, `ctime`, `atime`, `btime` (index [`T_M`], [`T_C`], [`T_A`],
    /// [`T_B`]) in milliseconds, stored as `ms + 1`; 0 = the file system gives no sub-second
    /// precision for that time (or the time is absent). Use [`Entry::ms`] / [`Entry::set_ms`]
    /// (schema 12, ADR 0088 addendum).
    pub millis: [u16; 4],
    /// NTFS `$FILE_NAME` times (mtime, ctime, atime, btime, same index as [`Entry::millis`]) in
    /// Unix milliseconds, next to the `$STANDARD_INFORMATION` times above (timestomping
    /// detection); [`FN_NONE`] for an absent one. `None` for other file systems and when the
    /// record has no `$FILE_NAME`. Use [`Entry::fn_time`] / [`Entry::set_fn_times`].
    pub fn_times: Option<Box<[i64; 4]>>,
}

/// An absent time in [`Entry::fn_times`] (keeps the entry small: no `Option` per time).
pub const FN_NONE: i64 = i64::MIN;

/// Index of `mtime` in [`Entry::millis`] and [`Entry::fn_times`].
pub const T_M: usize = 0;
/// Index of `ctime` in [`Entry::millis`] and [`Entry::fn_times`].
pub const T_C: usize = 1;
/// Index of `atime` in [`Entry::millis`] and [`Entry::fn_times`].
pub const T_A: usize = 2;
/// Index of `btime` in [`Entry::millis`] and [`Entry::fn_times`].
pub const T_B: usize = 3;

/// [`Entry::local_times`]: `mtime` is local time, zone unknown.
pub const LOCAL_MTIME: u8 = 1;
/// [`Entry::local_times`]: `ctime` is local time, zone unknown.
pub const LOCAL_CTIME: u8 = 2;
/// [`Entry::local_times`]: `atime` is local time, zone unknown.
pub const LOCAL_ATIME: u8 = 4;
/// [`Entry::local_times`]: `btime` is local time, zone unknown.
pub const LOCAL_BTIME: u8 = 8;

/// Names of the times flagged in [`Entry::local_times`], in the fixed order `mtime`, `ctime`,
/// `atime`, `btime`, comma-separated (`source_files.local_times` in the case file); `None` if none.
pub fn local_time_names(mask: u8) -> Option<String> {
    const NAMES: [(u8, &str); 4] = [
        (LOCAL_MTIME, "mtime"),
        (LOCAL_CTIME, "ctime"),
        (LOCAL_ATIME, "atime"),
        (LOCAL_BTIME, "btime"),
    ];
    let names: Vec<&str> = NAMES
        .iter()
        .filter(|(bit, _)| mask & bit != 0)
        .map(|(_, n)| *n)
        .collect();
    (!names.is_empty()).then(|| names.join(","))
}

/// Readable names of the set Windows attributes, in fixed order.
pub fn attribute_names(attrs: u32) -> Vec<&'static str> {
    const NAMES: [(u32, &str); 12] = [
        (0x1, "readonly"),
        (0x2, "hidden"),
        (0x4, "system"),
        (0x20, "archive"),
        (0x100, "temporary"),
        (0x200, "sparse"),
        (0x400, "reparse_point"),
        (0x800, "compressed"),
        (0x1000, "offline"),
        (0x2000, "not_indexed"),
        (0x4000, "encrypted"),
        (0x8_0000, "pinned"),
    ];
    NAMES
        .iter()
        .filter(|(bit, _)| attrs & bit != 0)
        .map(|(_, n)| *n)
        .collect()
}

/// Root for deleted or recovered files of a file system (ADR 0026). A real file or folder of
/// this name is written `[[deleted]]` ([`versions::real_name`]).
pub const DELETED_DIR: &str = "[deleted]";

/// Path of a deleted file: `[deleted]/<state>/<original path>`.
pub fn deleted_path(state: &str, path: &str) -> String {
    format!("{DELETED_DIR}/{state}/{path}")
}

/// Separator between a state and the discriminator of a further deleted file with the same
/// path (`[deleted]/mft#81/a.txt`): the original path stays true, so the versions stack
/// (ADR 0064 addendum 2026-11-27). Earlier runs appended the discriminator to the name
/// (`a.txt.81`); see [`versions::legacy_dup_path`].
pub const STATE_DISC: char = '#';
/// Root for archive entries that cannot lie at their own path (ADR 0065 addendum 2026-11-27):
/// names that climb out of the archive (`../x`), symbolic links whose target leaves the
/// archive and hard links whose target is not in the archive. Name and content are evidence,
/// so they are kept here instead of being dropped.
pub const UNSAFE_DIR: &str = "[unsafe]";

/// Path under [`UNSAFE_DIR`] for the archive entry name `name`: the segments of the name with
/// `..` written as `[..]` (so the path never climbs out of a folder it is exported to), empty
/// and `.` segments dropped. `[unsafe]/[..]/evil.txt` for `../evil.txt`.
pub fn unsafe_path(name: &str) -> String {
    let mut out = String::from(UNSAFE_DIR);
    for seg in name.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => out.push_str("/[..]"),
            s => {
                out.push('/');
                out.push_str(s);
            }
        }
    }
    if out.len() == UNSAFE_DIR.len() {
        out.push_str("/[unnamed]");
    }
    out
}

impl Entry {
    pub fn new(path: impl Into<String>, size: u64) -> Entry {
        Entry {
            path: path.into(),
            size,
            mtime: None,
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            deleted: None,
            attributes: None,
            stream: None,
            recorded_size: None,
            local_times: 0,
            millis: [0; 4],
            fn_times: None,
        }
    }

    /// The time `i` ([`T_M`] …) in Unix seconds.
    pub fn time(&self, i: usize) -> Option<i64> {
        match i {
            T_M => self.mtime,
            T_C => self.ctime,
            T_A => self.atime,
            T_B => self.btime,
            _ => None,
        }
    }

    fn time_mut(&mut self, i: usize) -> Option<&mut Option<i64>> {
        match i {
            T_M => Some(&mut self.mtime),
            T_C => Some(&mut self.ctime),
            T_A => Some(&mut self.atime),
            T_B => Some(&mut self.btime),
            _ => None,
        }
    }

    /// Sub-second part of time `i` in milliseconds (0–999); `None` if the file system gives
    /// only whole seconds for it.
    pub fn ms(&self, i: usize) -> Option<u16> {
        match self.millis.get(i) {
            Some(&v) if v > 0 => Some(v - 1),
            _ => None,
        }
    }

    /// Sets the sub-second part of time `i` (milliseconds 0–999; larger values and `None` clear it).
    pub fn set_ms(&mut self, i: usize, ms: Option<u16>) {
        if let Some(slot) = self.millis.get_mut(i) {
            *slot = ms.filter(|m| *m < 1000).map_or(0, |m| m + 1);
        }
    }

    /// NTFS `$FILE_NAME` time `i` ([`T_M`] …) in Unix milliseconds.
    pub fn fn_time(&self, i: usize) -> Option<i64> {
        self.fn_times
            .as_deref()
            .and_then(|f| f.get(i).copied())
            .filter(|t| *t != FN_NONE)
    }

    /// Sets the NTFS `$FILE_NAME` times (mtime, ctime, atime, btime); `None` or all absent
    /// clears them.
    pub fn set_fn_times(&mut self, t: Option<[Option<i64>; 4]>) {
        self.fn_times = t
            .filter(|t| t.iter().any(Option::is_some))
            .map(|t| Box::new(t.map(|x| x.filter(|v| *v != FN_NONE).unwrap_or(FN_NONE))));
    }

    /// Time `i` in Unix milliseconds, only if the file system gives sub-second precision for
    /// it (`source_files.<time>_ms`); `None` otherwise.
    pub fn time_ms(&self, i: usize) -> Option<i64> {
        let s = self.time(i)?;
        let ms = self.ms(i)?;
        s.checked_mul(1000)?.checked_add(i64::from(ms))
    }

    /// Sets time `i` from Unix milliseconds: whole seconds (rounded down) plus the
    /// sub-second part.
    pub fn set_unix_ms(&mut self, i: usize, ms: Option<i64>) {
        if let Some(t) = self.time_mut(i) {
            *t = ms.map(|m| m.div_euclid(1000));
        }
        self.set_ms(i, ms.map(|m| m.rem_euclid(1000) as u16));
    }

    /// Sets time `i` from seconds and nanoseconds (as in a `timespec`); a nanosecond part
    /// outside 0–999,999,999 keeps only the seconds.
    pub fn set_unix_ns(&mut self, i: usize, secs: Option<i64>, nanos: u32) {
        if let Some(t) = self.time_mut(i) {
            *t = secs;
        }
        self.set_ms(
            i,
            secs.and((nanos < 1_000_000_000).then_some((nanos / 1_000_000) as u16)),
        );
    }

    /// Bits ([`LOCAL_MTIME`] …) of the times that are present; for [`Entry::local_times`]:
    /// only a time that exists can be flagged.
    pub fn present_times(&self) -> u8 {
        [
            (self.mtime, LOCAL_MTIME),
            (self.ctime, LOCAL_CTIME),
            (self.atime, LOCAL_ATIME),
            (self.btime, LOCAL_BTIME),
        ]
        .iter()
        .filter(|(t, _)| t.is_some())
        .fold(0, |m, (_, bit)| m | bit)
    }

    /// Deleted file from state `state` (without `:`); the path is built by [`deleted_path`].
    pub fn deleted(state: &str, path: &str, size: u64) -> Entry {
        Entry::deleted_in(state, None, path, size)
    }

    /// Like [`Entry::deleted`]; `disc` tells apart a further deleted file with the same path
    /// (MFT record, inode, start cluster): `[deleted]/<state>#<disc>/<path>`. The state of the
    /// entry stays `<state>`.
    pub fn deleted_in(state: &str, disc: Option<&str>, path: &str, size: u64) -> Entry {
        let state = state.replace(':', "-");
        let segment = match disc {
            Some(d) => format!("{state}{STATE_DISC}{}", d.replace([':', '/', '\\'], "-")),
            None => state.clone(),
        };
        let mut e = Entry::new(deleted_path(&segment, path), size);
        e.deleted = Some(state);
        e
    }
}

/// Readable, seekable stream.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// Hint for schemes that `--unlock` unlocks.
pub const UNLOCK_HINT: &str =
    " – to decrypt, provide the password, recovery key or key (CLI `--unlock`)";

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("Image not found: {0}")]
    NotFound(String),
    #[error("File not in the image: {0}")]
    NoSuchFile(String),
    #[error("Format not supported: {0}")]
    Unsupported(String),
    /// For schemes that `--unlock` opens (BitLocker, LUKS), the message itself carries the hint
    /// [`UNLOCK_HINT`].
    #[error("encrypted: {0}")]
    Encrypted(String),
    #[error("encrypted: {0} – the key provided does not match")]
    KeyRejected(String),
    #[error("damaged or incomplete image ({format}): {detail}")]
    Corrupt {
        format: &'static str,
        detail: String,
    },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl ImageError {
    pub fn corrupt(format: &'static str, detail: impl Into<String>) -> ImageError {
        ImageError::Corrupt {
            format,
            detail: detail.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, ImageError>;

/// A mounted volume (ADR 0057): where it lies, which file system, identifiers.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Volume {
    /// Path prefix of its files (`p2`, `[image]/…/p1`); empty for a file system without a partition.
    pub location: String,
    /// Location in plain text (`Partition 2`, `the image`).
    pub description: String,
    pub filesystem: String,
    /// Size of the volume in bytes.
    pub size: u64,
    /// Start offset in the (respective) image in bytes, if known.
    pub offset: u64,
    pub label: Option<String>,
    pub serial: Option<String>,
    pub uuid: Option<String>,
    /// GPT partition name, GPT type GUID or MBR type (hex).
    pub partition_name: Option<String>,
    pub partition_type: Option<String>,
}

/// An opened image.
pub trait ImageSource: Send + Sync {
    /// Format chain, e.g. `directory`, `tar.gz`, `e01+gpt+ext4`, `itunes-backup`.
    fn kind(&self) -> String;

    /// Notes from opening, e.g. partitions whose file system could not be read.
    /// They appear in the run report; an image with notes is still usable.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }

    /// Detected encrypted volumes (unlocked or not), for the run report and the UI.
    fn encrypted(&self) -> Vec<crypt::EncryptedVolume> {
        Vec::new()
    }

    /// Summary of carving (ADR 0028) if the image was opened with it.
    fn carving(&self) -> Option<CarveSummary> {
        None
    }

    /// Mounted volumes with label, serial number, UUID (ADR 0057); empty if unknown
    /// (directories, archives, logical images).
    fn volumes(&self) -> Vec<Volume> {
        Vec::new()
    }

    /// All regular files, sorted by `path`, without duplicates.
    fn entries(&self) -> &[Entry];

    /// Empty folders a logical container lists (AFF4-L `aff4:Folder`, zip of FLOW; ADR 0061
    /// addendum 2026-12-26), sorted by `path`. They have no content and are not in `entries()`.
    fn empty_folders(&self) -> &[Entry] {
        &[]
    }

    /// Several images under path prefixes (a case with several exhibits): access per exhibit
    /// without enumerating all images. `None` for a single image.
    fn prefixed(&self) -> Option<&prefixed::PrefixedImages> {
        None
    }

    /// Opens a file from `entries()` for reading.
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>>;

    /// Entry for a path (binary search over the sorted list).
    fn entry(&self, path: &str) -> Option<&Entry> {
        let e = self.entries();
        e.binary_search_by(|x| x.path.as_str().cmp(path))
            .ok()
            .map(|i| &e[i])
    }

    /// SHA-256 and MD5 of a file in the image.
    fn hash(&self, path: &str) -> Result<Hashes> {
        self.hash_with(path, HashAlgos::default())
    }

    /// Hashes of a file in the image with the chosen algorithms.
    fn hash_with(&self, path: &str, algos: HashAlgos) -> Result<Hashes> {
        self.hash_with_readers(path, algos, 1)
    }

    /// Like [`ImageSource::hash_with`]; files from 64 MiB on are read ahead with `readers`
    /// threads ([`prefetch`]). On hard disks `readers` should be 1.
    fn hash_with_readers(&self, path: &str, algos: HashAlgos, readers: usize) -> Result<Hashes> {
        let size = self.entry(path).map(|e| e.size);
        if readers > 1
            && let Some(size) = size.filter(|s| *s >= PREFETCH_FROM)
        {
            let open = || self.open(path).map_err(std::io::Error::other);
            return Ok(prefetch::read_with(&open, size, readers, |r| {
                hash_reader_with(r, algos, Some(size))
            })?);
        }
        let mut r = self.open(path)?;
        Ok(hash_reader_with(&mut r, algos, size)?)
    }

    /// Hash of the image as a whole for `meta.image_hash`: for file images the SHA-256 of the
    /// image file(s), for directories the SHA-256 over the sorted list of `path sha256`.
    fn image_hash(&self) -> Result<String>;

    /// Bytes a file actually occupies on the storage medium (without sparse ranges);
    /// `None` if the file system does not tell.
    fn allocated(&self, _path: &str) -> Option<u64> {
        None
    }

    /// Path of the file in the host file system if the image is a directory (external tools
    /// such as ffmpeg then read it directly instead of from a temp copy).
    fn host_path(&self, _path: &str) -> Option<std::path::PathBuf> {
        None
    }
}

/// SHA-256 over the lines `path sha256` of all entries (image hash of directories);
/// `sha256[i]` belongs to `entries[i]`.
pub fn entries_hash(entries: &[Entry], sha256: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (e, s) in entries.iter().zip(sha256) {
        h.update(e.path.as_bytes());
        h.update(b" ");
        h.update(s.as_bytes());
        h.update(b"\n");
    }
    hash::hex(&h.finalize())
}

/// Normalizes a path: `\` → `/`, leading `/` and `./` removed, `.` segments removed.
/// Returns None for `..` segments (the path would leave the image) or an empty path.
pub fn normalize_path(p: &str) -> Option<String> {
    let mut parts = Vec::new();
    for seg in p.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => return None,
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Sorts and deduplicates entries (first one wins), as `entries()` requires.
pub fn finalize_entries(entries: Vec<Entry>) -> Vec<Entry> {
    finalize_entries_noted(entries, "").0
}

/// Like [`finalize_entries`], plus a note for [`ImageSource::warnings`] if entries with a path
/// that occurs more than once were dropped (`what` names the source in the note).
pub fn finalize_entries_noted(mut entries: Vec<Entry>, what: &str) -> (Vec<Entry>, Option<String>) {
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let before = entries.len();
    let mut first: Option<String> = None;
    entries.dedup_by(|a, b| {
        let dup = a.path == b.path;
        if dup && first.is_none() {
            first = Some(b.path.clone());
        }
        dup
    });
    let n = before - entries.len();
    let note = (n > 0).then(|| {
        format!(
            "{what}: {n} entr{} with a path that occurs more than once not listed (the first one \
             is listed); first: {}",
            if n == 1 { "y" } else { "ies" },
            first.unwrap_or_default()
        )
    });
    (entries, note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        assert_eq!(
            normalize_path("/data/./x//y.db").as_deref(),
            Some("data/x/y.db")
        );
        assert_eq!(
            normalize_path("C:\\Users\\a").as_deref(),
            Some("C:/Users/a")
        );
        assert_eq!(normalize_path("a/../b"), None);
        assert_eq!(normalize_path("/"), None);
    }

    #[test]
    fn unsafe_paths_never_climb() {
        assert_eq!(unsafe_path("../evil.txt"), "[unsafe]/[..]/evil.txt");
        assert_eq!(unsafe_path("/a/./../..\\b"), "[unsafe]/a/[..]/[..]/b");
        assert_eq!(unsafe_path("link"), "[unsafe]/link");
        assert_eq!(unsafe_path(".."), "[unsafe]/[..]");
        assert_eq!(unsafe_path("/"), "[unsafe]/[unnamed]");
        for p in ["../x", "a/../../b", "..\\..\\c"] {
            let u = unsafe_path(p);
            assert!(u.split('/').all(|s| s != ".." && !s.is_empty()), "{u}");
            assert_eq!(normalize_path(&u).as_deref(), Some(u.as_str()));
        }
    }
}
