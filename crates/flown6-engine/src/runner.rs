//! Catalog runner: open the image → match files against every `path_glob` → run the extractor for
//! each hit → type the fields → write to the case file, with provenance per row.
//!
//! Determinism: description files by `id`, files by path, rows in source order; the only
//! timestamp is `meta.created_at` (overridable, e.g. via `SOURCE_DATE_EPOCH`).
//!
//! Parallelism: worker threads hash, extract, type and create thumbnails for the jobs
//! (description file × file); a single writer writes them in exactly the order of a serial
//! run. The case file therefore does not depend on the thread count. How many threads and how
//! much memory a run uses is governed by [`crate::resources`].
//!
//! A crash (panic) while processing a file is reported as a file error; the run
//! continues.

use crate::convert::{MediaCandidate, convert_row};
use crate::extract::{self, ExtractCtx, ExtractError, Row, Uncovered};
use crate::layout::{PackageResolver, detect_type, head};
use crate::value::Value;
use flown6_case::{ArtifactRow, CaseWriter, MediaMatch, MediaRow, SourceFileRow};
use flown6_catalog::glob::Glob;
use flown6_catalog::{Catalog, Loaded, SourceKind};
use flown6_image::{Entry, HashAlgos, Hashes, ImageSource};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, mpsc};

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Build of the engine: the git commit it was built from (12 hex digits, `+dirty` if tracked
/// files differed), or `unknown` without git (see `build.rs`). Recorded as `engine_build` in the
/// run report, the case file's `meta`, acquisition reports and `flowN6 version --json`, so that
/// case files made by different builds of the same version can be told apart.
pub const ENGINE_BUILD: &str = env!("FLOWN6_ENGINE_BUILD");
pub const REPORT_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Image(#[from] flown6_image::ImageError),
    #[error(transparent)]
    Case(#[from] flown6_case::CaseError),
    #[error(transparent)]
    Catalog(#[from] flown6_catalog::CatalogError),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
    #[error("Run cancelled")]
    Cancelled,
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// `meta.created_at`; if not given, `SOURCE_DATE_EPOCH` or the current time.
    pub created_at: Option<String>,
    /// Hash algorithms for files and media; SHA-256 is always included.
    pub hash_algos: HashAlgos,
    /// Name of the image in the report (path as passed).
    pub image_label: String,
    /// Write `run.json` next to the case file.
    pub write_report: bool,
    /// Cancel signal (UI): checked between files; a cancelled run
    /// leaves no case file.
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Key files for extraction (Android keystore, iOS keychain). They are listed with SHA-256
    /// in the report and decrypt sources (keychain); if they are not in the image, they appear
    /// as files under [`crate::keyfiles::KEY_DIR`] so that their descriptions evaluate them.
    pub key_files: Vec<(crate::systems::KeyKind, std::path::PathBuf)>,
    /// Worker threads for hashing, extraction and thumbnails; 0 = automatic (90 % of the cores,
    /// fewer on hard disks and network drives, see [`crate::resources`]).
    /// The case file is byte-identical regardless.
    pub threads: usize,
    /// Fixed upper limit in bytes for prepared results not yet written;
    /// `None` = automatic, based on free memory.
    pub pending_limit: Option<u64>,
    /// Upper limit in bytes for shared preparation per source file (event logs read once,
    /// registry hives, ESE tables, plists, see [`crate::extract::shared`]); `None` = automatic
    /// based on free memory, `Some(0)` = share nothing. The case file is byte-identical
    /// regardless.
    pub parse_cache_limit: Option<u64>,
    /// No thumbnails for documents (ADR 0029): neither the rendered first page of PDFs
    /// nor embedded previews from Office/OpenDocument files. Default: thumbnails on.
    /// The setting is recorded in `meta.doc_previews` and in the run report.
    pub skip_doc_previews: bool,
    /// Switch off the platform gate (ADR 0058): all descriptions run even if a different
    /// operating system was detected – for validation on mixed fixture folders.
    pub any_platform: bool,
    /// Content index for the content filter (ADR 0067): explicitly on or off; `None` (default)
    /// = on from 1,000,000 records ([`flown6_case::derived::CONTENT_INDEX_AUTO_MIN`]).
    pub content_index: Option<bool>,
    /// Full-text index folds German spellings (ß/ss, ä/ae, ö/oe, ü/ue; tokenizer
    /// `flown6_fold`, [`flown6_case::fold`]). Default off.
    pub fts_fold: bool,
    /// Never replace an existing case file at `out`: the run fails with an input error if one
    /// exists at the start or appears while the run is going (checked again, under the
    /// target's lock, right before the finished file is moved into place). Default: replace
    /// (callers that ask before, e.g. `flowN6 run --overwrite`).
    pub keep_existing: bool,
    /// Replace an existing case file at `out` even if its run report names a different image
    /// ([`image_identity_differs`]): the sidecar's tags and comments then stay on records of
    /// another image (they hang on `record_key`, which does not depend on the image). Without it
    /// such a replacement fails with an input error and the old case file stays.
    pub allow_different_image: bool,
    /// Also hash the whole image and compare with the hashes an E01/AFF4 container stores
    /// ([`crate::stored_verify`]); the result goes into `image.stored_hashes_check`. Default off.
    pub verify_stored_hashes: bool,
    /// Who started the run, for the activity log of the sidecar (`case.replace`); `None`: the
    /// user name of the process.
    pub author: Option<String>,
}

/// What identifies the image of a run, for [`image_identity_differs`]: canonical path, kind and
/// the hashes its container stores. `kind` may be unknown before the image is opened.
#[derive(Debug, Clone, Default)]
pub struct ImageIdentity {
    pub path: String,
    pub kind: Option<String>,
    pub stored_hashes: Option<serde_json::Value>,
}

impl ImageIdentity {
    /// Identity of the image at `path` as far as it is known without opening it (no kind).
    pub fn of_path(path: &Path) -> ImageIdentity {
        ImageIdentity {
            path: flown6_case::store::canonical_path(path)
                .display()
                .to_string(),
            kind: None,
            stored_hashes: stored_image_hashes(&path.display().to_string()),
        }
    }
}

/// Does the case file `case` come from a different image than `new`, according to its run report?
/// `Some(description of the old image)` if it does, `None` if it is the same, or if there is no
/// case file or no run report to compare with.
///
/// Same image: hashes the containers store agree (a copy of the same E01 elsewhere is the same
/// image), or, without stored hashes on both sides, the same canonical path, and, where both are
/// known, the same kind.
pub fn image_identity_differs(case: &Path, new: &ImageIdentity) -> Option<String> {
    if !case.is_file() {
        return None;
    }
    let report = flown6_case::store::run_report_of(case)?;
    let old = &report.json["image"];
    let old_path = old["path"].as_str().unwrap_or_default();
    let old_kind = old["kind"].as_str();
    let describe = || match old_kind {
        Some(k) => format!("{old_path} ({k})"),
        None => old_path.to_string(),
    };
    if let (Some(a), Some(b)) = (old["stored_hashes"].as_object(), new.stored_hashes.as_ref())
        && let Some(b) = b.as_object()
    {
        let common: Vec<&String> = a.keys().filter(|k| b.contains_key(*k)).collect();
        if !common.is_empty() {
            let same = common.iter().all(|k| {
                a[*k]
                    .as_str()
                    .zip(b[*k].as_str())
                    .is_some_and(|(x, y)| x.trim().eq_ignore_ascii_case(y.trim()))
            });
            return (!same).then(describe);
        }
    }
    if let (Some(a), Some(b)) = (old_kind, new.kind.as_deref())
        && a != b
    {
        return Some(describe());
    }
    let old_canon = flown6_case::store::canonical_path(Path::new(old_path))
        .display()
        .to_string();
    (old_canon != new.path && old_path != new.path).then(describe)
}

impl RunOptions {
    fn check_cancel(&self) -> Result<(), EngineError> {
        match &self.cancel {
            Some(c) if c.load(Ordering::Relaxed) => Err(EngineError::Cancelled),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RunReport {
    pub report_version: u32,
    pub engine_version: String,
    /// Build of the engine ([`ENGINE_BUILD`]): git commit, `+dirty`, or `unknown`.
    pub engine_build: String,
    pub catalog_version: String,
    pub catalog_content_hash: String,
    pub image: ImageInfo,
    pub case: CaseInfo,
    pub totals: Totals,
    pub results: Vec<DescriptionResult>,
    /// Files no description file touched, grouped by package.
    pub untouched: Vec<UntouchedGroup>,
    /// Hashed files whose content was read (partly) from damaged image data: ranges read as
    /// zeros or chunks failing their stored checksum (ADR 0065 addendum 2026-11-27). Also one
    /// line per file in `errors.jsonl` (stage `image`, kind `damaged`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub damaged_files: Vec<DamagedFile>,
    pub meta: ReportMeta,
}

/// A file whose content came (partly) from damaged image data.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DamagedFile {
    pub path: String,
    #[serde(flatten)]
    pub damage: flown6_image::damage::FileDamage,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ImageInfo {
    pub path: String,
    pub kind: String,
    pub sha256: Option<String>,
    /// Hashes the acquiring tool stored in the container (`{"md5", "sha1", "sha256"}`, only those
    /// present), as stated there and not verified by the run; absent for other formats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_hashes: Option<serde_json::Value>,
    pub files: usize,
    /// Notices from image access (e.g. unreadable partitions).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Detected operating systems ([`crate::systems::detect_systems`]).
    pub systems: Vec<crate::systems::DetectedSystem>,
    /// Key files passed in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub key_files: Vec<KeyFileInfo>,
    /// Encrypted volumes (BitLocker, LUKS, …) with unlock status; never the key itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub encrypted: Vec<flown6_image::crypt::EncryptedVolume>,
    /// Carving in unallocated space (ADR 0028): setting and number of finds; absent without carving.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carving: Option<flown6_image::CarveSummary>,
    /// Check of the hashes stored in the container (`--verify-stored-hashes`); absent when the
    /// run did not check them (default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_hashes_check: Option<crate::stored_verify::StoredHashCheck>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeyFileInfo {
    pub kind: crate::systems::KeyKind,
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CaseInfo {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Totals {
    pub descriptions_checked: usize,
    pub descriptions_hit: usize,
    pub files_matched: usize,
    pub artifacts: u64,
    pub conversion_errors: u64,
    pub file_errors: u64,
    /// Readable files whose structure has no matching description file.
    pub uncovered_files: u64,
    pub media_resolved: u64,
    pub media_unresolved: u64,
    pub packages_with_untouched_files: usize,
    /// Carved files without artifacts because their content already occurs: in a non-carved
    /// file or in an earlier carved one ([`crate::carved`], ADR 0028).
    #[serde(skip_serializing_if = "is_zero")]
    pub carved_duplicates: u64,
    /// Carved files without artifacts because they are empty or consist only of zeros.
    #[serde(skip_serializing_if = "is_zero")]
    pub carved_empty: u64,
    /// Carved SQLite databases that were assigned to an app by their schema.
    #[serde(skip_serializing_if = "is_zero")]
    pub carved_sqlite_assigned: u64,
    /// Hashed files read (partly) from damaged image data ([`RunReport::damaged_files`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub damaged_files: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DescriptionResult {
    pub id: String,
    pub version: u32,
    pub status: String,
    pub rows: u64,
    pub errors: u64,
    pub files: Vec<FileResult>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FileResult {
    pub path: String,
    pub rows: u64,
    pub errors: u64,
    /// Errors at file level (file not readable, query does not match the schema …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Up to five examples of conversion errors (without contents: field + reason).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub error_samples: Vec<String>,
    /// The variant that applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// The file is readable, but no query or variant matches its structure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncovered: Option<Uncovered>,
    /// Limits that left the reading incomplete without an error (e.g. the WAL history of a
    /// SQLite database capped or skipped, ADR 0088); also in `description_files.detail.notes`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UntouchedGroup {
    pub platform: String,
    pub package: String,
    pub files: u64,
    pub bytes: u64,
    pub types: BTreeMap<String, u64>,
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReportMeta {
    pub created_at: String,
    /// Thumbnails for documents created (run option, ADR 0029).
    pub doc_previews: bool,
    /// External tools for thumbnails with version (like `meta.preview_tools`), `; `-separated.
    pub preview_tools: String,
}

pub fn now_iso() -> String {
    if let Some(epoch) = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        return crate::time::format_iso(i128::from(epoch) * 1_000_000_000);
    }
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i128 * 1_000_000_000)
        .unwrap_or(0);
    crate::time::format_iso(ns)
}

/// Version prefix for rows from deleted files (`recovered:file-<stand>:<verweis>`, ADR 0026).
pub const FILE_STATE_PREFIX: &str = "file-";

/// Original reference of a row from a deleted file; otherwise `source_ref` unchanged.
pub fn strip_file_state(source_ref: &str) -> &str {
    match extract::sqlite_history::parse_ref(source_ref) {
        Some((state, _)) if state.starts_with(FILE_STATE_PREFIX) => source_ref
            .strip_prefix(flown6_case::RECOVERED_PREFIX)
            .and_then(|r| r.split_once(':'))
            .map_or(source_ref, |(_, inner)| inner),
        _ => source_ref,
    }
}

/// Files hit by a description file, sorted; for leveldb one file per directory.
/// ChromeOS (ADR 0058): the user data appears twice in an image of the stateful volume –
/// under `home/.shadow/<hash>/mount/{root,user}/…` and via the bind mounts `home/root/<hash>/…`,
/// `home/user/<hash>/…` or `home/chronos/u-<hash>/…`. A path via the bind mount does not count
/// if the same file exists under `.shadow`; otherwise every record would be in the case twice.
fn chromeos_bind_alias(path: &str, entries: &[Entry]) -> bool {
    let Some(i) = path.find("home/") else {
        return false;
    };
    if i > 0 && !path[..i].ends_with('/') {
        return false;
    }
    let (pre, rest) = path.split_at(i + 5);
    let mut parts = rest.splitn(3, '/');
    let (Some(kind), Some(hash), Some(tail)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let (hash, mount) = match kind {
        "root" => (hash, "root"),
        "user" => (hash, "user"),
        "chronos" => match hash.strip_prefix("u-") {
            Some(h) => (h, "user"),
            None => return false,
        },
        _ => return false,
    };
    if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let shadow = format!("{pre}.shadow/{hash}/mount/{mount}/{tail}");
    entries
        .binary_search_by(|x| x.path.as_str().cmp(shadow.as_str()))
        .is_ok()
}

/// macOS 10.15 and later: the data volume is mounted under `System/Volumes/Data` and visible via
/// firmlinks at the usual places (`Users`, `private/var`, `Library` …). Logical collections of a
/// running system (file collection as ZIP/TAR) therefore contain every file twice. The path under
/// `System/Volumes/Data/` is an alias if the same path exists without this prefix.
fn macos_firmlink_alias(path: &str, entries: &[Entry]) -> bool {
    const DATA: &str = "System/Volumes/Data/";
    let Some(i) = path.find(DATA) else {
        return false;
    };
    if i > 0 && !path[..i].ends_with('/') {
        return false;
    }
    let plain = format!("{}{}", &path[..i], &path[i + DATA.len()..]);
    entries
        .binary_search_by(|x| x.path.as_str().cmp(plain.as_str()))
        .is_ok()
}

/// Android with Magisk: `<sbin|debug_ramdisk|dev/…>/.magisk/mirror/data/…` mirrors `data/…`; a
/// file system dump of a rooted device contains every app file twice. The mirror path is an
/// alias if the same path exists without `<dir>/.magisk/mirror/`.
fn magisk_mirror_alias(path: &str, entries: &[Entry]) -> bool {
    const MIRROR: &str = ".magisk/mirror/";
    let Some(i) = path.find(MIRROR) else {
        return false;
    };
    if i == 0 || !path[..i].ends_with('/') {
        return false;
    }
    // Also remove the parent folder (sbin, debug_ramdisk …).
    let start = path[..i - 1].rfind('/').map_or(0, |j| j + 1);
    let plain = format!("{}{}", &path[..start], &path[i + MIRROR.len()..]);
    entries
        .binary_search_by(|x| x.path.as_str().cmp(plain.as_str()))
        .is_ok()
}

/// Android: `data/user/0` is the same as `data/data` (symlink); some dumps contain both.
/// `…/data/user/0/<rest>` is an alias if `…/data/data/<rest>` exists.
/// Likewise Android 11+: `data_mirror/data_ce/null/0/<pkg>` mirrors `data/data/<pkg>`,
/// `data_mirror/data_de/null/0/<pkg>` mirrors `data/user_de/0/<pkg>`.
fn android_user0_alias(path: &str, entries: &[Entry]) -> bool {
    const PAIRS: &[(&str, &str)] = &[
        ("data/user/0/", "data/data/"),
        ("data_mirror/data_ce/null/0/", "data/data/"),
        ("data_mirror/data_de/null/0/", "data/user_de/0/"),
    ];
    PAIRS.iter().any(|(alias, real)| {
        let Some(i) = path.find(alias) else {
            return false;
        };
        if i > 0 && !path[..i].ends_with('/') {
            return false;
        }
        let plain = format!("{}{real}{}", &path[..i], &path[i + alias.len()..]);
        entries
            .binary_search_by(|x| x.path.as_str().cmp(plain.as_str()))
            .is_ok()
    })
}

fn mount_alias(path: &str, entries: &[Entry]) -> bool {
    android_user0_alias(path, entries)
        || chromeos_bind_alias(path, entries)
        || macos_firmlink_alias(path, entries)
        || magisk_mirror_alias(path, entries)
}

pub fn matched_files<'i>(d: &Loaded, entries: &'i [Entry]) -> Result<Vec<&'i Entry>, EngineError> {
    let mut glob = Glob::new(&d.desc.source.path_glob)
        .map_err(|e| EngineError::Other(format!("{}: {e}", d.desc.id)))?;
    // Windows file systems are case-insensitive (`USERS/…`, `ntuser.dat`).
    if d.desc.platform == flown6_catalog::Platform::Windows {
        glob = glob.case_insensitive();
    }
    let mut out: Vec<&Entry> = entries
        .iter()
        .filter(|e| glob.matches(&e.path) && !mount_alias(&e.path, entries))
        .collect();
    match d.desc.source.kind {
        SourceKind::Sqlite => out.retain(|e| {
            !(e.path.ends_with("-wal") || e.path.ends_with("-shm") || e.path.ends_with("-journal"))
        }),
        SourceKind::Leveldb => {
            let mut by_dir: BTreeMap<&str, &Entry> = BTreeMap::new();
            for e in &out {
                let dir = extract::leveldb::parent_dir(&e.path);
                let current = format!("{}{}CURRENT", dir, if dir.is_empty() { "" } else { "/" });
                let rep = entries
                    .binary_search_by(|x| x.path.as_str().cmp(&current))
                    .ok()
                    .map(|i| &entries[i])
                    .unwrap_or(e);
                by_dir.entry(dir).or_insert(rep);
            }
            out = by_dir.into_values().collect();
        }
        // ADR 0085: an Outlook `.msg` is a Compound File – its size is a multiple of 512 bytes
        // and at least header, FAT and directory. Tcl/Tk catalogs and installer logs named
        // `.msg` are text of any size; they are not matched (otherwise hundreds per image).
        SourceKind::Email => out.retain(|e| {
            let msg = e
                .path
                .rsplit_once('.')
                .is_some_and(|(_, x)| x.eq_ignore_ascii_case("msg"));
            !msg || (e.size >= 1536 && e.size % 512 == 0)
        }),
        _ => {}
    }
    Ok(out)
}

struct MediaIndex<'i> {
    /// All entries, sorted by path (like `ImageSource::entries`).
    entries: &'i [Entry],
    by_name: HashMap<&'i str, Vec<&'i Entry>>,
}

impl<'i> MediaIndex<'i> {
    fn new(entries: &'i [Entry]) -> MediaIndex<'i> {
        let mut by_name: HashMap<&str, Vec<&Entry>> = HashMap::new();
        for e in entries {
            let name = e.path.rsplit('/').next().unwrap_or(&e.path);
            by_name.entry(name).or_default().push(e);
        }
        MediaIndex { entries, by_name }
    }

    /// Entry with exactly this path (binary search). Previously all files of the same name were
    /// searched for this – per row and ancestor folder; for names like `thumbnail.jpg` or `index`,
    /// which occur tens of thousands of times in an image, that cost minutes.
    fn by_path(&self, path: &str) -> Option<&'i Entry> {
        self.entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .ok()
            .and_then(|i| self.entries.get(i))
    }

    /// Finds the file for a `media_ref`: exactly, relative to ancestors of the source file, by suffix.
    /// Also returns the kind of match and the number of matching files.
    fn resolve(&self, source_path: &str, reference: &str) -> Option<(&'i Entry, MediaMatch, u32)> {
        let r = reference.trim().trim_start_matches("file://");
        let norm = flown6_image::normalize_path(r)?;
        self.resolve_norm(source_path, &norm).or_else(|| {
            let alias = storage_alias(&norm)?;
            self.resolve_norm(source_path, &alias)
        })
    }

    fn resolve_norm(&self, source_path: &str, norm: &str) -> Option<(&'i Entry, MediaMatch, u32)> {
        if let Some(e) = self.by_path(norm) {
            return Some((e, MediaMatch::Exact, 1));
        }
        let mut anc = source_path;
        while let Some((parent, _)) = anc.rsplit_once('/') {
            let cand = format!("{parent}/{norm}");
            if let Some(hit) = self.by_path(&cand) {
                return Some((hit, MediaMatch::Ancestor, 1));
            }
            anc = parent;
        }
        let name = norm.rsplit('/').next()?;
        let suffix = format!("/{norm}");
        let candidates: Vec<&Entry> = self
            .by_name
            .get(name)?
            .iter()
            .filter(|x| x.path.ends_with(&suffix) || x.path == norm)
            .copied()
            .collect();
        let n = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
        // With several hits: longest common prefix with the source file, then path order.
        candidates
            .into_iter()
            .max_by_key(|x| {
                (
                    common_prefix(&x.path, source_path),
                    std::cmp::Reverse(x.path.as_str()),
                )
            })
            .map(|x| (x, MediaMatch::Name, n))
    }
}

/// The paths a `media_ref` value of a record in `source_path` may point to, in the order the
/// matching tries them: exactly, then relative to each ancestor folder of the source file (also
/// for the storage alias of the value). The last resort of the matching, a file of the same name
/// anywhere, is not included. The viewer uses it to show the record's own copy of a medium
/// whose bytes exist at several paths.
pub fn media_ref_paths(source_path: &str, reference: &str) -> Vec<String> {
    let r = reference.trim().trim_start_matches("file://");
    let Some(norm) = flown6_image::normalize_path(r) else {
        return Vec::new();
    };
    let alias = storage_alias(&norm);
    let mut out = Vec::new();
    for n in std::iter::once(norm).chain(alias) {
        out.push(n.clone());
        let mut anc = source_path;
        while let Some((parent, _)) = anc.rsplit_once('/') {
            out.push(format!("{parent}/{n}"));
            anc = parent;
        }
    }
    out
}

/// Where a path as the running system sees it lies in the extraction: Android's
/// `/data/user/0/<pkg>` is `/data/data/<pkg>`, the shared storage `/storage/emulated/<n>` and
/// `/sdcard` are `/data/media/<n>`; iOS `/var/…` is `/private/var/…`. `None` if no rule applies.
fn storage_alias(norm: &str) -> Option<String> {
    if let Some(rest) = norm.strip_prefix("data/user/0/") {
        return Some(format!("data/data/{rest}"));
    }
    if let Some(rest) = norm.strip_prefix("storage/emulated/") {
        return Some(format!("data/media/{rest}"));
    }
    if let Some(rest) = norm.strip_prefix("sdcard/") {
        return Some(format!("data/media/0/{rest}"));
    }
    if let Some(rest) = norm.strip_prefix("var/") {
        return Some(format!("private/var/{rest}"));
    }
    None
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.split('/')
        .zip(b.split('/'))
        .take_while(|(x, y)| x == y)
        .count()
}

/// From this size on, a file without a single allocated cluster is not hashed: its
/// content consists only of zeros, and hashing would take as long as reading the whole size
/// (NTFS `$BadClus:$Bad` is as large as the volume).
const SPARSE_SKIP_FROM: u64 = 1 << 30;

/// From this size on, the allocated bytes of a file are looked up (the sparse skip, the
/// plausibility of the size and the time budget); smaller files are read in seconds anyway.
const ALLOCATION_CHECK_FROM: u64 = 64 << 20;

/// Holes of a sparse file are read this many times faster than data (zeros from memory) for the
/// time budget of the reading ([`HashCache::work_bytes`]).
const HOLE_SPEEDUP: u64 = 16;

/// Prefix of `source_files.hash_note` for a file that was not hashed (`sha256` empty).
pub const HASH_NOTE_NONE: &str = "not hashed: ";
/// Prefix of `source_files.hash_note` for a file whose hashes cover only its first
/// `hashed_bytes` bytes.
pub const HASH_NOTE_PARTIAL: &str = "partial: ";

/// How a file is hashed, decided before reading it (deterministic: from the entry, its
/// allocated bytes and the volume size only).
#[derive(Debug, Clone, PartialEq, Eq)]
enum HashPlan {
    /// The whole recorded size.
    Full,
    /// Not at all: the reason (`source_files.hash_note` without the prefix).
    Skip(String),
    /// Only the first `bytes` bytes; the reason.
    Prefix(u64, String),
}

/// [`HashPlan`] of a file of `size` bytes with `allocated` bytes on the medium, on a volume of
/// `volume` bytes (both `None` if unknown). A size larger than the allocated data plus the
/// whole volume cannot be real (a bit flip in the size field, a damaged record): the recorded
/// size is kept, the hashes cover only the allocated data (decision image-F5).
fn hash_plan(size: u64, allocated: Option<u64>, volume: Option<u64>) -> HashPlan {
    let Some(a) = allocated else {
        return HashPlan::Full;
    };
    if size >= SPARSE_SKIP_FROM && a == 0 {
        return HashPlan::Skip(format!(
            "{size} bytes without allocated clusters (fully sparse, content only zeros)"
        ));
    }
    match volume {
        Some(v) if v > 0 && size > a.saturating_add(v) => HashPlan::Prefix(
            a,
            format!(
                "implausible size: {size} bytes recorded, larger than the {a} allocated bytes plus \
                 the volume ({v} bytes); the hashes cover the first {a} bytes"
            ),
        ),
        _ => HashPlan::Full,
    }
}

/// File hashes, computed once per path and shared between the threads (errors as text,
/// so they can be reported more than once).
struct HashCache<'i> {
    entries: &'i [Entry],
    algos: HashAlgos,
    /// Read-ahead per large file (1 on hard disks).
    readers: usize,
    slots: Vec<OnceLock<Result<Hashes, String>>>,
    /// Damaged image ranges each hashed file was read from, by path (ADR 0065 addendum
    /// 2026-11-27).
    damaged: Mutex<BTreeMap<String, flown6_image::damage::FileDamage>>,
    /// Volumes as (path prefix, size), longest prefix first ([`ImageSource::volumes`]).
    volumes: Vec<(String, u64)>,
}

impl<'i> HashCache<'i> {
    fn new(
        entries: &'i [Entry],
        algos: HashAlgos,
        readers: usize,
        volumes: Vec<flown6_image::Volume>,
    ) -> HashCache<'i> {
        let mut slots = Vec::with_capacity(entries.len());
        slots.resize_with(entries.len(), OnceLock::new);
        let mut volumes: Vec<(String, u64)> = volumes
            .into_iter()
            .filter(|v| v.size > 0)
            .map(|v| (v.location, v.size))
            .collect();
        volumes.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        HashCache {
            entries,
            algos,
            readers,
            slots,
            damaged: Mutex::default(),
            volumes,
        }
    }

    /// Size of the volume a path lies on (longest matching location; an empty location is
    /// the whole image); `None` if the image names no volumes (folders, archives).
    fn volume_size(&self, path: &str) -> Option<u64> {
        self.volumes
            .iter()
            .find(|(loc, _)| {
                loc.is_empty()
                    || path
                        .strip_prefix(loc.as_str())
                        .is_some_and(|r| r.starts_with('/'))
            })
            .map(|(_, s)| *s)
    }

    fn plan(&self, image: &dyn ImageSource, e: &Entry) -> HashPlan {
        if e.size < ALLOCATION_CHECK_FROM {
            return HashPlan::Full;
        }
        hash_plan(e.size, image.allocated(&e.path), self.volume_size(&e.path))
    }

    /// Bytes the time budget of reading this file is based on (guard, ADR 0065): the allocated
    /// bytes plus the holes at [`HOLE_SPEEDUP`] times the speed, only the allocated bytes for an
    /// implausible size, nothing for a file that is not hashed. Without allocation info the
    /// recorded size.
    fn work_bytes(&self, image: &dyn ImageSource, e: &Entry) -> u64 {
        if flown6_image::versions::entry_content_unknown(e) {
            return 0;
        }
        if e.size < ALLOCATION_CHECK_FROM {
            return e.size;
        }
        let allocated = image.allocated(&e.path);
        match hash_plan(e.size, allocated, self.volume_size(&e.path)) {
            HashPlan::Skip(_) => 0,
            HashPlan::Prefix(n, _) => n,
            HashPlan::Full => match allocated {
                Some(a) if a < e.size => a + (e.size - a) / HOLE_SPEEDUP,
                _ => e.size,
            },
        }
    }

    /// Files whose content was read from damaged image ranges while hashing, by path.
    fn damaged(&self) -> Vec<DamagedFile> {
        let map = match self.damaged.lock() {
            Ok(mut m) => std::mem::take(&mut *m),
            Err(p) => std::mem::take(&mut *p.into_inner()),
        };
        map.into_iter()
            .map(|(path, damage)| DamagedFile { path, damage })
            .collect()
    }

    fn get(&self, image: &dyn ImageSource, e: &Entry) -> Result<Hashes, String> {
        let compute = || {
            // Only the name is known, or the content was overwritten: no hash at all. The
            // SHA-256 of zero bytes would make it a duplicate of every real empty file and a
            // hit of any hash list that contains the empty file.
            if flown6_image::versions::entry_content_unknown(e) {
                return Ok(Hashes {
                    sha256: String::new(),
                    md5: None,
                    sha1: None,
                    size: 0,
                    note: Some(format!(
                        "{HASH_NOTE_NONE}content unknown (name and metadata only)"
                    )),
                });
            }
            match self.plan(image, e) {
                HashPlan::Full => {
                    // Which damaged container ranges the content came from (also through the
                    // read-ahead threads); compared after hashing (ADR 0065 addendum 2026-11-27).
                    let (hashed, damage) = flown6_image::damage::track(|| {
                        image.hash_with_readers(&e.path, self.algos, self.readers)
                    });
                    if !damage.is_empty()
                        && let Ok(mut m) = self.damaged.lock()
                    {
                        m.insert(e.path.clone(), damage);
                    }
                    hashed.map_err(|err| err.to_string())
                }
                // The row stays in the case (name, size, times), without hashes (image-F11).
                HashPlan::Skip(why) => Ok(Hashes {
                    sha256: String::new(),
                    md5: None,
                    sha1: None,
                    size: 0,
                    note: Some(format!("{HASH_NOTE_NONE}{why}")),
                }),
                HashPlan::Prefix(n, why) => {
                    let mut r = image.open(&e.path).map_err(|err| err.to_string())?;
                    let mut part = std::io::Read::take(&mut r, n);
                    let mut h = flown6_image::hash_reader_with(&mut part, self.algos, Some(n))
                        .map_err(|err| err.to_string())?;
                    h.note = Some(format!("{HASH_NOTE_PARTIAL}{why}"));
                    Ok(h)
                }
            }
        };
        match self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(&e.path))
        {
            Ok(i) => self.slots[i].get_or_init(compute).clone(),
            Err(_) => compute(),
        }
    }
}

/// Bytes [`detect_type`] looks at for the report's untouched files.
const UNTOUCHED_HEAD: usize = 64;

/// Finding at the start of the file for `source.types` ([`Shared::head_facts`]).
#[derive(Clone, Copy)]
struct HeadFacts {
    kind: Option<&'static str>,
    mismatch: bool,
    encrypted: bool,
    mz: bool,
    /// Type for the report's untouched files ([`detect_type`] on the first 64 bytes), so the
    /// grouping at the end does not open every file once more.
    layout: &'static str,
}

/// A blob media item, fully hashed; the thumbnail is missing if the media item has already been written.
struct BlobMedia {
    hashes: Hashes,
    mime: &'static str,
    size: u64,
    preview: flown6_case::thumb::Preview,
}

/// A resolved path media item. MIME and thumbnail are missing if the media item has already been written.
struct PathMedia<'i> {
    entry: &'i Entry,
    /// How the path was matched and how many files matched.
    matched: (MediaMatch, u32),
    hashes: Result<Hashes, String>,
    mime: Option<&'static str>,
    preview: Result<flown6_case::thumb::Preview, EngineError>,
}

enum PreparedMedia<'i> {
    Blob {
        field: String,
        media: Option<BlobMedia>,
    },
    Path {
        field: String,
        reference: String,
        /// Resolved file; hash, MIME and thumbnail (`media`) are produced afterwards for all rows
        /// of a job together and in parallel ([`Shared::fill_path_media`]).
        hit: Option<(&'i Entry, (MediaMatch, u32))>,
        media: Option<PathMedia<'i>>,
    },
}

struct PreparedRow<'i> {
    source_ref: String,
    ts: Option<i64>,
    data: String,
    time_raw: Option<String>,
    /// `artifacts.raw_values` (ADR 0088).
    raw_values: Option<String>,
    /// `artifacts.origin`: `wal` if the content exists only in the SQLite WAL.
    origin: Option<&'static str>,
    /// `artifacts.local_times` (`tz: local` fields, schema 12).
    local_times: Option<String>,
    /// `artifacts.ts_field` (fallback of the primary time, schema 12).
    ts_field: Option<String>,
    error: Option<String>,
    errors: Vec<String>,
    media: Vec<PreparedMedia<'i>>,
}

impl PreparedRow<'_> {
    /// Estimated memory use (contents plus bookkeeping), for the result buffer.
    fn bytes(&self) -> u64 {
        let media: usize = self
            .media
            .iter()
            .map(|m| match m {
                PreparedMedia::Blob { media, .. } => {
                    256 + media
                        .as_ref()
                        .and_then(|b| b.preview.thumb.as_ref())
                        .map_or(0, Vec::len)
                }
                PreparedMedia::Path { media, .. } => {
                    256 + media
                        .as_ref()
                        .and_then(|p| p.preview.as_ref().ok())
                        .and_then(|p| p.thumb.as_ref())
                        .map_or(0, Vec::len)
                }
            })
            .sum();
        let errors: usize = self.errors.iter().map(|e| e.len() + 24).sum();
        let raw = self.time_raw.as_ref().map_or(0, String::len)
            + self.raw_values.as_ref().map_or(0, String::len);
        (128 + self.source_ref.len() + self.data.len() + raw + errors + media) as u64
    }
}

/// What a worker prepares for a job (description file × file). Writing happens in
/// job order so that row IDs and the case file stay deterministic.
struct Prepared<'i> {
    hashes: Result<Hashes, String>,
    /// Also on an error: whatever was readable up to that point is kept.
    rows: Vec<PreparedRow<'i>>,
    failure: Option<EngineError>,
    variant: Option<String>,
    uncovered: Option<Uncovered>,
    /// [`extract::ExtractReport::notes`].
    notes: Vec<String>,
    /// Bytes reserved in the result buffer; the writer releases them after writing.
    bytes: u64,
}

/// Result of an extractor call for a file.
#[derive(Default)]
struct Extracted<'i> {
    rows: Vec<PreparedRow<'i>>,
    failure: Option<EngineError>,
    variant: Option<String>,
    uncovered: Option<Uncovered>,
    notes: Vec<String>,
}

#[allow(clippy::large_enum_variant)] // passes through the channel once, a Box would gain nothing
enum Msg<'i> {
    Done(Prepared<'i>),
    /// File does not match `source.types`: neither hashed nor counted.
    Skipped,
    Cancelled,
    /// A crash (panic) while hashing; a crash while extracting ends up as a file error in `Done`.
    Panicked(String),
}

/// Text of a panic, without contents (panic messages of the extractors contain no data).
fn panic_text(_p: &(dyn std::any::Any + Send)) -> String {
    // The panic hook (flown6_guard) keeps code and source location; the message of the panic may
    // contain values of the evidence and is not recorded (ADR 0090 §6.3).
    let msg = flown6_guard::take_panic().unwrap_or_else(|| flown6_log::codes::PANIC.code.into());
    format!("internal error while processing the file (run continued): {msg}")
}

/// Read-only state shared by all workers.
struct Shared<'a, 'i> {
    image: &'a dyn ImageSource,
    catalog_root: &'a Path,
    idx: MediaIndex<'i>,
    hashes: HashCache<'i>,
    /// Findings at the start of the file, per entry (index as in `entries`), filled only on demand.
    heads: Vec<OnceLock<HeadFacts>>,
    copies: extract::sqlite::SqliteCopies,
    /// Shared preparation per file for the remaining source kinds that read a file more than once.
    parsed: extract::shared::ParseCache,
    /// Keychain for encrypted sources: `--keychain` or `*keychain.plist` in the image root.
    keychain: Option<crate::keychain::Keychain>,
    /// SHA-256 of the media the writer has already written (nobody needs their thumbnail any more).
    written: Mutex<HashSet<String>>,
    /// Threads for the media of a job (hashes and thumbnails of many references).
    threads: usize,
    /// Free helper threads for media, across all jobs together (initially `threads`).
    media_threads: AtomicUsize,
    /// Create thumbnails for documents (`!RunOptions::skip_doc_previews`).
    doc_previews: bool,
}

/// Estimated base cost of a prepared job (hashes, bookkeeping), without rows.
const JOB_OVERHEAD: u64 = 1024;

/// Reserves space in the result buffer in steps, so that not every row costs an atomic
/// operation.
struct Reserve<'s> {
    sched: &'s Sched,
    job: usize,
    open: u64,
    total: u64,
}

impl Reserve<'_> {
    const STEP: u64 = 256 << 10;

    fn add(&mut self, bytes: u64) {
        self.open += bytes;
        if self.open >= Self::STEP {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.open > 0 {
            self.sched.reserve(self.job, self.open);
            self.total += self.open;
            self.open = 0;
        }
    }
}

impl<'i> Shared<'_, 'i> {
    fn is_written(&self, sha256: &str) -> bool {
        self.written.lock().is_ok_and(|w| w.contains(sha256))
    }

    /// Does the file match `source.types` (for `file`)? Checked before hashing so that gallery and
    /// document descriptions do not hash and report every file of the image.
    fn type_matches(&self, d: &Loaded, e: &Entry) -> bool {
        let types = &d.desc.source.types;
        if d.desc.source.kind != SourceKind::File || types.is_empty() {
            return true;
        }
        let hidden = crate::extract::file::hidden_reason(e).is_some();
        // Hidden data is recognised from the entry itself, without reading the content.
        if hidden && types.iter().any(|t| t == crate::extract::file::HIDDEN_DATA) {
            return true;
        }
        if types.iter().all(|t| t == crate::extract::file::HIDDEN_DATA) {
            return false;
        }
        let facts = self.head_facts(e);
        // Encrypted files: candidates by header (ZIP, PDF, OLE, 7z, RAR5), verdict in the extractor.
        if facts.encrypted && types.iter().any(|t| t == crate::extract::file::ENCRYPTED) {
            return true;
        }
        // Renamed programs: every program with an MZ header is a candidate; whether the name matches
        // the version resource is decided by the extractor.
        if facts.mz
            && types
                .iter()
                .any(|t| t == crate::extract::file::RENAMED_EXECUTABLE)
        {
            return true;
        }
        crate::extract::file::type_selected(types, facts.kind, facts.mismatch, hidden)
    }

    /// What `type_matches` needs to know from the start of the file, once per file: the collections over
    /// all files (media, documents, encrypted files, wrong extension, renamed programs) would
    /// otherwise open every file of the image once each, just to read the same 4 KiB.
    fn head_facts(&self, e: &Entry) -> HeadFacts {
        let compute = || {
            let head = head(self.image, &e.path, flown6_case::filetype::HEAD_BYTES);
            let name = e.path.rsplit('/').next().unwrap_or(&e.path);
            HeadFacts {
                kind: flown6_case::filetype::detect(&head, name).map(|t| t.kind),
                mismatch: crate::extract::file::mismatch(e, &head, name).is_some(),
                encrypted: crate::encrypted::candidate(&head),
                mz: head.starts_with(b"MZ"),
                layout: detect_type(&e.path, &head[..head.len().min(UNTOUCHED_HEAD)]),
            }
        };
        match self
            .hashes
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(&e.path))
            .ok()
            .and_then(|i| self.heads.get(i))
        {
            Some(slot) => *slot.get_or_init(compute),
            None => compute(),
        }
    }

    fn prepare(&self, d: &Loaded, e: &'i Entry, res: &mut Reserve<'_>) -> Prepared<'i> {
        let hashes = match self.hashes.get(self.image, e) {
            Ok(h) => h,
            Err(err) => {
                return Prepared {
                    hashes: Err(err),
                    rows: Vec::new(),
                    failure: None,
                    variant: None,
                    uncovered: None,
                    notes: Vec::new(),
                    bytes: 0,
                };
            }
        };
        // A crash in the extractor becomes a file error; the file itself has already been hashed.
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.extract(d, e, &hashes, res)
        }))
        .unwrap_or_else(|p| Extracted {
            failure: Some(EngineError::Other(panic_text(&*p))),
            ..Extracted::default()
        });
        res.add(JOB_OVERHEAD);
        res.flush();
        Prepared {
            hashes: Ok(hashes),
            rows: out.rows,
            failure: out.failure,
            variant: out.variant,
            uncovered: out.uncovered,
            notes: out.notes,
            bytes: res.total,
        }
    }

    fn extract(
        &self,
        d: &Loaded,
        e: &'i Entry,
        hashes: &Hashes,
        res: &mut Reserve<'_>,
    ) -> Extracted<'i> {
        let mut file = match self.image.open(&e.path) {
            // Every read checks the job's budget: a parser looping in damaged data
            // aborts at the next read with "time limit exceeded".
            Ok(f) => flown6_guard::GuardedRead(f),
            Err(err) => {
                return Extracted {
                    failure: Some(err.into()),
                    ..Extracted::default()
                };
            }
        };
        // What `prepare_row` reads from a row: the sources of the fields (`tz` also refers to
        // a field).
        let asked: std::cell::RefCell<HashMap<String, bool>> = Default::default();
        let row_reads = |key: &str| {
            if let Some(known) = asked.borrow().get(key) {
                return *known;
            }
            let reads = d
                .desc
                .fields
                .values()
                .any(|f| extract::reads_key(&f.from, key));
            asked.borrow_mut().insert(key.to_string(), reads);
            reads
        };
        let ctx = ExtractCtx {
            image: self.image,
            entry: e,
            // Local descriptions (ADR 0060): `.ksy` from their own staging folder.
            catalog_root: d.root(self.catalog_root),
            sqlite_copies: Some(&self.copies),
            shared: Some(&self.parsed),
            // Variants read the rows themselves (`requires`, `map`): there every row stays whole.
            row_reads: if d.desc.source.variants.is_empty() {
                Some(&row_reads)
            } else {
                None
            },
            variant: Default::default(),
            keychain: self.keychain.as_ref(),
            only_ref: None,
            key_column: extract::sqlite::key_column(&d.desc),
            report: Default::default(),
        };
        let mut rows = Vec::new();
        let result = extract::for_kind(d.desc.source.kind).rows(
            &mut file,
            &d.desc.source,
            &ctx,
            &mut |row| {
                let row = self.prepare_row(d, e, hashes, row);
                res.add(row.bytes());
                rows.push(row);
                Ok(())
            },
        );
        self.fill_path_media(&mut rows, res);
        let (failure, uncovered) = match result {
            Ok(()) => (None, None),
            Err(ExtractError::Uncovered(u)) => (None, Some(u)),
            Err(err) => (Some(EngineError::Other(err.to_string())), None),
        };
        let report = ctx.report.into_inner();
        // Content only in the WAL (ADR 0088): marked by the original reference, which for rows of
        // a deleted file carries the state of the file in front.
        if !report.wal_only.is_empty() {
            for r in &mut rows {
                if report.wal_only.contains(strip_file_state(&r.source_ref)) {
                    r.origin = Some(ORIGIN_WAL);
                }
            }
        }
        Extracted {
            rows,
            failure,
            variant: ctx.variant.into_inner(),
            uncovered,
            notes: report.notes,
        }
    }

    fn prepare_row(
        &self,
        d: &Loaded,
        e: &'i Entry,
        hashes: &Hashes,
        mut row: Row,
    ) -> PreparedRow<'i> {
        if d.desc.source.kind == SourceKind::File
            && let Value::Map(m) = &mut row.node
        {
            // Content unknown or not hashed: the fields stay empty (`null`). Hashes of only the
            // readable part of a file with an implausible size are no file hashes: they stay in
            // `source_files` (marked), not in the record, so they match no duplicate or hash list.
            if hashes.note.is_none() {
                if !hashes.sha256.is_empty() {
                    m.insert("sha256".into(), Value::Text(hashes.sha256.clone()));
                }
                if let Some(md5) = &hashes.md5 {
                    m.insert("md5".into(), Value::Text(md5.clone()));
                }
                if let Some(sha1) = &hashes.sha1 {
                    m.insert("sha1".into(), Value::Text(sha1.clone()));
                }
            }
        }
        // Pseudo columns for the source file (`$file.path`, `$file.name`, `$file.dir`): only for
        // descriptions that use them (e.g. the SID from the folder name in the recycle bin).
        if let Value::Map(m) = &mut row.node {
            for f in d.desc.fields.values() {
                let v = match f.from.as_str() {
                    "$file.path" => Some(e.path.as_str()),
                    "$file.name" => e.path.rsplit('/').next(),
                    "$file.dir" => e.path.rsplit('/').nth(1),
                    _ => continue,
                };
                if let Some(v) = v {
                    m.insert(f.from.clone(), Value::Text(v.to_string()));
                }
            }
        }
        let mut c = convert_row(&d.desc, &row);
        // File itself deleted (ADR 0026, e.g. from an earlier session or generation):
        // every row from it is deleted; version `file-<stand>` before the original reference.
        if let Some(state) = &e.deleted
            && extract::sqlite_history::parse_ref(&row.source_ref).is_none()
        {
            row.source_ref = format!(
                "{}{}{state}:{}",
                flown6_case::RECOVERED_PREFIX,
                FILE_STATE_PREFIX,
                row.source_ref
            );
        }
        // Recovered from an earlier WAL version: deleted (Q3), with the origin of the version.
        // The marker never replaces a value the description itself reads into a field of the same
        // name (e.g. an app's own `deleted` flag or deletion time): that value is evidence, and the
        // record stays marked as deleted through its `source_ref` (`recovered:…`).
        if let Some((state, _)) = extract::sqlite_history::parse_ref(&row.source_ref) {
            c.data
                .entry("deleted")
                .or_insert(serde_json::Value::Bool(true));
            c.data
                .entry("recovered_from")
                .or_insert_with(|| serde_json::Value::String(state.to_string()));
        }
        let error = c.error_text();
        let local_times = c.local_times_text();
        let ts_field = c.ts_field.take();
        let time_raw = c.time_raw_text();
        let raw_values = c.raw_values_text();
        let media = c
            .media
            .into_iter()
            .map(|m| match m {
                MediaCandidate::Blob { field, data, media } => PreparedMedia::Blob {
                    field,
                    media: self.blob_media(&data, media),
                },
                MediaCandidate::Path { field, path } => {
                    let hit = self
                        .idx
                        .resolve(&e.path, &path)
                        .map(|(hit, how, n)| (hit, (how, n)));
                    PreparedMedia::Path {
                        field,
                        reference: path,
                        hit,
                        media: None,
                    }
                }
            })
            .collect();
        PreparedRow {
            source_ref: row.source_ref,
            ts: c.ts,
            time_raw,
            raw_values,
            origin: None,
            local_times,
            ts_field,
            data: serde_json::Value::Object(c.data).to_string(),
            error,
            errors: c.errors,
            media,
        }
    }

    fn blob_media(&self, data: &[u8], asserted: bool) -> Option<BlobMedia> {
        // Only media-like blobs become media; other blobs stay as length + hash in the artifact.
        // A `media_ref` with content (decrypted attachment) always becomes a media item.
        let sniffed = flown6_case::magic::identify(data);
        let mime = match sniffed
            .filter(|f| matches!(f.kind, Some("image" | "audio" | "video")))
            .map(|f| f.mime)
        {
            Some(m) => m,
            None if asserted && !data.is_empty() => flown6_case::filetype::detect(data, "")
                .map(|t| t.mime)
                .or(sniffed.map(|f| f.mime))
                .unwrap_or(if std::str::from_utf8(data).is_ok() {
                    "text/plain"
                } else {
                    "application/octet-stream"
                }),
            None => return None,
        };
        let hashes = flown6_image::hash_reader_with(
            &mut std::io::Cursor::new(data),
            self.hashes.algos,
            Some(data.len() as u64),
        )
        .ok()?;
        // Documents (PDF, Office containers) only with the run option; an Office blob has the
        // MIME type of its content or – if unrecognised – that of the ZIP container.
        let document = crate::preview::is_document(mime) || mime == "application/zip";
        let preview = if self.is_written(&hashes.sha256) || (document && !self.doc_previews) {
            flown6_case::thumb::Preview::default()
        } else if mime == crate::preview::pdf::MIME {
            flown6_case::thumb::Preview {
                thumb: crate::preview::pdf::thumbnail_of_bytes(data),
                perceptual: None,
                frames: vec![],
            }
        } else {
            // A crash in the image decoder costs the thumbnail, not all rows of the file.
            std::panic::catch_unwind(|| flown6_case::thumb::preview_for(data)).unwrap_or_else(
                |_| {
                    let _ = flown6_guard::take_panic();
                    Default::default()
                },
            )
        };
        Some(BlobMedia {
            hashes,
            mime,
            size: data.len() as u64,
            preview,
        })
    }

    /// Hash, MIME and thumbnail of all resolved path media of a job, spread over the
    /// threads: a photo library with thousands of references would otherwise hold up a single thread
    /// for minutes while the others had nothing left to do at the end of the run.
    fn fill_path_media(&self, rows: &mut [PreparedRow<'i>], res: &mut Reserve<'_>) {
        let mut todo: Vec<(&'i Entry, (MediaMatch, u32))> = Vec::new();
        for row in rows.iter() {
            for m in &row.media {
                if let PreparedMedia::Path { hit: Some(h), .. } = m {
                    todo.push(*h);
                }
            }
        }
        if todo.is_empty() {
            return;
        }
        // Each file only once: many rows refer to the same media item (sticker, profile picture);
        // reading the header and creating the thumbnail would otherwise repeat for every row.
        let mut uniq: Vec<(&'i Entry, (MediaMatch, u32))> = Vec::new();
        let mut index: HashMap<&'i str, usize> = HashMap::new();
        let slots: Vec<usize> = todo
            .iter()
            .map(|h| {
                *index.entry(h.0.path.as_str()).or_insert_with(|| {
                    uniq.push(*h);
                    uniq.len() - 1
                })
            })
            .collect();
        let computed: Vec<PathMedia<'i>> = if uniq.len() < 8 {
            uniq.iter()
                .map(|&(e, matched)| self.path_media(e, matched))
                .collect()
        } else {
            self.path_media_parallel(&uniq)
        };
        // The first occurrence (in write order) carries the thumbnail and stills, the
        // others only hash and type; the kind of match belongs to the respective reference.
        let mut full: Vec<Option<PathMedia<'i>>> = computed.into_iter().map(Some).collect();
        type HashAndMime = (Result<Hashes, String>, Option<&'static str>);
        let mut seen: Vec<Option<HashAndMime>> = vec![None; full.len()];
        let mut done =
            todo.iter()
                .zip(&slots)
                .map(
                    |(&(entry, matched), &u)| match full.get_mut(u).and_then(Option::take) {
                        Some(mut m) => {
                            if let Some(s) = seen.get_mut(u) {
                                *s = Some((m.hashes.clone(), m.mime));
                            }
                            m.matched = matched;
                            m
                        }
                        None => {
                            let (hashes, mime) =
                                seen.get(u).cloned().flatten().unwrap_or_else(|| {
                                    (Err("Media item not prepared".into()), None)
                                });
                            PathMedia {
                                entry,
                                matched,
                                hashes,
                                mime,
                                preview: Ok(Default::default()),
                            }
                        }
                    },
                )
                .collect::<Vec<_>>()
                .into_iter();
        for row in rows.iter_mut() {
            for m in &mut row.media {
                if let PreparedMedia::Path {
                    hit: Some(_),
                    media,
                    ..
                } = m
                {
                    *media = done.next();
                    let thumb = media
                        .as_ref()
                        .and_then(|p| p.preview.as_ref().ok())
                        .and_then(|p| p.thumb.as_ref())
                        .map_or(0, Vec::len);
                    res.add(thumb as u64);
                }
            }
        }
    }

    /// Media of a job on helper threads. Two things distinguish this from the job itself:
    ///
    /// - The job's budget (ADR 0065) applies to reading the source file, not to the media its
    ///   rows refer to: thumbnails for tens of thousands of photos take longer than the
    ///   time budget of a 100 MB database. Under the supervisor the hard limit then ended the
    ///   process and the next attempt skipped the database along with all its rows. The job
    ///   therefore pauses, and every media item is an activity of its own with a budget by its size.
    /// - Helper threads are limited across all jobs (`media_threads`); previously every
    ///   worker started as many threads again for its job as there are workers running.
    fn path_media_parallel(&self, uniq: &[(&'i Entry, (MediaMatch, u32))]) -> Vec<PathMedia<'i>> {
        struct Borrowed<'a>(&'a AtomicUsize, usize);
        impl Drop for Borrowed<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(self.1, Ordering::AcqRel);
            }
        }
        let mut free = self.media_threads.load(Ordering::Acquire);
        let got = loop {
            let want = free.min(self.threads);
            match self.media_threads.compare_exchange_weak(
                free,
                free - want,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break want,
                Err(now) => free = now,
            }
        };
        let borrowed = Borrowed(&self.media_threads, got);
        let one = |&(e, matched): &(&'i Entry, (MediaMatch, u32))| {
            let key = format!("media-file:{}", e.path);
            if let Some(c) = flown6_guard::skipped(&key) {
                return PathMedia {
                    entry: e,
                    matched,
                    hashes: Err(c.message().to_string()),
                    mime: None,
                    preview: Ok(Default::default()),
                };
            }
            // Allowance for external tools: a video needs up to two dozen ffmpeg calls,
            // each with its own time limit; they should apply before the activity counts as hung.
            let mut budget = flown6_guard::Budget::for_bytes(self.hashes.work_bytes(self.image, e));
            budget.time = budget
                .time
                .saturating_add(std::time::Duration::from_secs(600));
            let _act = flown6_guard::enter(&key, budget);
            self.path_media(e, matched)
        };
        let _pause = flown6_guard::pause();
        if borrowed.1 > 1 {
            return crate::par::map(uniq, borrowed.1, one);
        }
        // No helper thread free: still a thread of its own, so that every media item is a top-level
        // activity (crash journal, exclusion) and does not hang under the paused job.
        std::thread::scope(
            |s| match s.spawn(|| uniq.iter().map(one).collect::<Vec<_>>()).join() {
                Ok(v) => v,
                Err(p) => std::panic::resume_unwind(p),
            },
        )
    }

    /// Hash, MIME and thumbnail of a media file. A crash (panic) while hashing makes the
    /// media item unreadable, one in the image decoder only costs the thumbnail – not, as before, all
    /// rows of the job.
    fn path_media(&self, e: &'i Entry, matched: (MediaMatch, u32)) -> PathMedia<'i> {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let hashes = catch_unwind(AssertUnwindSafe(|| self.hashes.get(self.image, e)))
            .unwrap_or_else(|p| Err(panic_text(&*p)));
        let (mime, preview) = catch_unwind(AssertUnwindSafe(|| self.mime_and_preview(e, &hashes)))
            .unwrap_or_else(|p| (None, Err(EngineError::Other(panic_text(&*p)))));
        PathMedia {
            entry: e,
            matched,
            hashes,
            mime,
            preview,
        }
    }

    fn mime_and_preview(
        &self,
        e: &'i Entry,
        hashes: &Result<Hashes, String>,
    ) -> (
        Option<&'static str>,
        Result<flown6_case::thumb::Preview, EngineError>,
    ) {
        match hashes {
            Ok(h) if !self.is_written(&h.sha256) => {
                let head = head(self.image, &e.path, flown6_case::filetype::HEAD_BYTES);
                let name = e.path.rsplit('/').next().unwrap_or(&e.path);
                let mime = flown6_case::filetype::detect(&head, name)
                    .map(|t| t.mime)
                    .or_else(|| flown6_case::thumb::sniff_mime(&head));
                // A thumbnail that is not produced (damaged, no ffmpeg, no pdfium) is not an
                // error of the file: the media item stays, just without a thumbnail. A limit of FLOW
                // (time, depends on the machine load; size of the copy for ffmpeg) is made visible
                // in the report (add_path_media).
                let preview = match mime
                    .filter(|m| {
                        wants_thumb(m) && (self.doc_previews || !crate::preview::is_document(m))
                    })
                    .map(|m| crate::preview::thumbnail(self.image, e, m))
                {
                    Some(Ok(t)) => Ok(t),
                    Some(Err(err)) if err.is_limit() => Err(EngineError::Other(err.to_string())),
                    _ => Ok(Default::default()),
                };
                (mime, preview)
            }
            _ => (None, Ok(Default::default())),
        }
    }
}

/// Types for which a thumbnail is attempted: images, videos and documents (PDF,
/// Office/OpenDocument; can be switched off, [`RunOptions::skip_doc_previews`]).
fn wants_thumb(mime: &str) -> bool {
    mime.starts_with("image/") || mime.starts_with("video/") || crate::preview::is_document(mime)
}

/// Pacer between workers and writer: workers run ahead of the writer as far as the
/// result buffer allows. Prepared rows occupy at most `limit` bytes; the writer adjusts the
/// limit to the free memory ([`crate::resources::MemoryGauge`]). The job the writer is
/// currently waiting for is never throttled, otherwise everything would stall.
///
/// Everything is atomic so that the writer takes no lock per job; mutex and condvar only
/// serve for sleeping when the buffer is full.
struct Sched {
    next: AtomicUsize,
    written: AtomicUsize,
    sleep: Mutex<()>,
    turn: Condvar,
    abort: AtomicBool,
    pending: AtomicU64,
    limit: AtomicU64,
}

impl Sched {
    fn new(limit: u64) -> Sched {
        Sched {
            next: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            sleep: Mutex::new(()),
            turn: Condvar::new(),
            abort: AtomicBool::new(false),
            pending: AtomicU64::new(0),
            limit: AtomicU64::new(limit),
        }
    }

    /// Reserves `bytes` in the result buffer for job `job`; waits while the buffer is full
    /// and the writer has not yet reached this job.
    fn reserve(&self, job: usize, bytes: u64) {
        loop {
            let head = self.written.load(Ordering::Acquire) >= job;
            let fits =
                self.pending.load(Ordering::Acquire) + bytes <= self.limit.load(Ordering::Acquire);
            if head || fits || self.abort.load(Ordering::Acquire) {
                self.pending.fetch_add(bytes, Ordering::AcqRel);
                return;
            }
            // Waiting does not count towards the job's budget and blocks nobody who must run
            // alone (flown6_guard::Exclusive).
            let _pause = flown6_guard::pause();
            // Sleep briefly instead of waiting for a signal: the case is rare (buffer full), and this way
            // the writer needs no lock when releasing.
            let Ok(g) = self.sleep.lock() else { return };
            let _ = self
                .turn
                .wait_timeout(g, std::time::Duration::from_millis(10));
        }
    }

    fn release(&self, bytes: u64) {
        self.pending.fetch_sub(bytes, Ordering::AcqRel);
    }

    /// Reports the write progress: `written` jobs are in the case file.
    fn advance(&self, written: usize) {
        self.written.store(written, Ordering::Release);
    }

    fn stop(&self) {
        self.abort.store(true, Ordering::Release);
        let _g = self.sleep.lock();
        self.turn.notify_all();
    }
}

fn worker<'i>(
    sh: &Shared<'_, 'i>,
    sched: &Sched,
    jobs: &[(usize, &'i Entry)],
    catalog: &Catalog,
    opts: &RunOptions,
    tx: &mpsc::Sender<(usize, Msg<'i>)>,
) {
    loop {
        let i = sched.next.fetch_add(1, Ordering::Relaxed);
        let Some(&(di, e)) = jobs.get(i) else { break };
        if sched.abort.load(Ordering::Acquire) {
            break;
        }
        let d = &catalog.descriptions[di];
        let msg = if opts.check_cancel().is_err() {
            Msg::Cancelled
        } else {
            let mut res = Reserve {
                sched,
                job: i,
                open: 0,
                total: 0,
            };
            // Every job is an activity with a time and memory budget (ADR 0065). If it crashed
            // the process in an earlier attempt, it is skipped.
            let key = job_key(d, e);
            if let Some(c) = flown6_guard::skipped(&key) {
                Msg::Panicked(c.message().to_string())
            } else {
                let budget = flown6_guard::Budget::for_bytes(sh.hashes.work_bytes(sh.image, e));
                let act = flown6_guard::enter(&key, budget);
                let msg = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    sh.type_matches(d, e).then(|| sh.prepare(d, e, &mut res))
                })) {
                    Ok(Some(p)) => Msg::Done(p),
                    Ok(None) => Msg::Skipped,
                    Err(p) => {
                        res.flush();
                        sched.release(res.total);
                        Msg::Panicked(panic_text(&*p))
                    }
                };
                drop(act);
                msg
            }
        };
        if d.desc.source.kind == SourceKind::Sqlite {
            sh.copies.release(&e.path);
        }
        if shares_parse(d.desc.source.kind) {
            sh.parsed.release(&e.path);
        }
        if tx.send((i, msg)).is_err() {
            break;
        }
    }
}

/// Source kinds whose jobs share the preparation of a file ([`extract::shared`]).
fn shares_parse(kind: SourceKind) -> bool {
    matches!(
        kind,
        SourceKind::Evtx
            | SourceKind::Registry
            | SourceKind::Shimcache
            | SourceKind::Shellbags
            | SourceKind::Ese
            | SourceKind::Plist
    )
}

/// Key of a job for budget and crash journal; the same across restarts.
fn job_key(d: &Loaded, e: &Entry) -> String {
    format!("job:{}:{}", d.desc.id, e.path)
}

/// `artifacts.origin` of a record whose content exists only in the SQLite WAL (ADR 0088).
pub const ORIGIN_WAL: &str = "wal";

/// `description_files.detail` (JSON, names and messages only, no contents): the uncovered
/// structure (`reason`, `tables`), the error that ended the reading of the file (`error`: the
/// rows read up to then are in the case file, the file is incomplete – also without `run.json`)
/// and the notes on limits (`notes`, ADR 0088). `None` if there is nothing to record.
fn file_detail(
    uncovered: Option<&Uncovered>,
    failure: Option<&EngineError>,
    notes: &[String],
) -> Result<Option<String>, EngineError> {
    let mut m = match uncovered.map(serde_json::to_value).transpose() {
        Ok(Some(serde_json::Value::Object(m))) => m,
        Ok(_) => serde_json::Map::new(),
        Err(err) => return Err(EngineError::Other(err.to_string())),
    };
    if let Some(f) = failure {
        m.insert("error".into(), serde_json::Value::String(f.to_string()));
    }
    if !notes.is_empty() {
        m.insert("notes".into(), serde_json::json!(notes));
    }
    Ok((!m.is_empty()).then(|| serde_json::Value::Object(m).to_string()))
}

/// Writes prepared jobs to the case file, in the same order as a serial run.
struct Writer<'a> {
    writer: CaseWriter,
    media_paths: HashMap<String, Option<String>>,
    totals: Totals,
    written: &'a Mutex<HashSet<String>>,
}

impl Writer<'_> {
    fn source_file(&mut self, e: &Entry, h: &Hashes) -> Result<i64, EngineError> {
        Ok(self.writer.add_source_file(&SourceFileRow {
            path: e.path.clone(),
            size: e.size,
            sha256: h.sha256.clone(),
            md5: h.md5.clone().unwrap_or_default(),
            sha1: h.sha1.clone(),
            mtime: e.mtime,
            ctime: e.ctime,
            atime: e.atime,
            btime: e.btime,
            inode: e.inode.clone(),
            local_times: flown6_image::local_time_names(e.local_times),
            times_ms: [
                e.time_ms(flown6_image::T_M),
                e.time_ms(flown6_image::T_C),
                e.time_ms(flown6_image::T_A),
                e.time_ms(flown6_image::T_B),
            ],
            fn_times: [0, 1, 2, 3].map(|i| e.fn_time(i)),
            hash_note: h.note.clone(),
            // Bytes covered when that is not the recorded size (0 = not hashed).
            hashed_bytes: h.note.as_ref().map(|_| h.size),
        })?)
    }

    fn add_media(&mut self, m: &MediaRow) -> Result<(), EngineError> {
        self.writer.add_media(m)?;
        if let Ok(mut w) = self.written.lock() {
            w.insert(m.sha256.clone());
        }
        Ok(())
    }

    fn add_blob_media(&mut self, b: BlobMedia, source_file_id: i64) -> Result<String, EngineError> {
        if !self.writer.has_media(&b.hashes.sha256)? {
            self.add_media(&MediaRow {
                sha256: b.hashes.sha256.clone(),
                md5: b.hashes.md5.unwrap_or_default(),
                sha1: b.hashes.sha1,
                mime: Some(b.mime.to_string()),
                size: b.size,
                source_file_id: Some(source_file_id),
                offset: None,
                length: None,
                thumb: b.preview.thumb,
                perceptual: b.preview.perceptual,
            })?;
        }
        Ok(b.hashes.sha256)
    }

    fn add_path_media(
        &mut self,
        source_path: &str,
        reference: &str,
        media: Option<PathMedia<'_>>,
        fres: &mut FileResult,
    ) -> Result<Option<String>, EngineError> {
        let key = format!("{source_path}\u{0}{reference}");
        if let Some(v) = self.media_paths.get(&key) {
            return Ok(v.clone());
        }
        let Some(m) = media else {
            self.media_paths.insert(key, None);
            self.totals.media_unresolved += 1;
            return Ok(None);
        };
        // A media file that cannot be hashed does not abort the other artifacts: it counts like
        // an unresolved reference and ends up (without content) among the error examples.
        let h = match m.hashes {
            // Content unknown (name only, overwritten) or not (fully) hashed (sparse, implausible
            // size): no medium by content hash; the file itself keeps its row and note.
            Ok(h) if h.sha256.is_empty() || h.note.is_some() => {
                self.media_paths.insert(key, None);
                return Ok(None);
            }
            Ok(h) => h,
            Err(err) => {
                self.media_paths.insert(key, None);
                self.totals.media_unresolved += 1;
                let msg = format!("Media item not readable: {err}");
                if fres.error_samples.len() < 5 && !fres.error_samples.contains(&msg) {
                    fres.error_samples.push(msg);
                }
                return Ok(None);
            }
        };
        let sf = self.source_file(m.entry, &h)?;
        if !self.writer.has_media(&h.sha256)? {
            // Only a limit (time limit of ffmpeg or pdfium, size of the copy) arrives here as an error:
            // media item without thumbnail, but with an example in the report.
            let preview = m.preview.unwrap_or_else(|err| {
                let msg = format!("{err}: {}", m.entry.path);
                if fres.error_samples.len() < 5 && !fres.error_samples.contains(&msg) {
                    fres.error_samples.push(msg);
                }
                Default::default()
            });
            self.add_media(&MediaRow {
                sha256: h.sha256.clone(),
                md5: h.md5.clone().unwrap_or_default(),
                sha1: h.sha1.clone(),
                mime: m.mime.map(str::to_string),
                size: m.entry.size,
                source_file_id: Some(sf),
                offset: None,
                length: None,
                thumb: preview.thumb,
                perceptual: preview.perceptual,
            })?;
            if !preview.frames.is_empty() {
                self.writer.add_video_frames(&h.sha256, &preview.frames)?;
            }
        }
        self.totals.media_resolved += 1;
        self.media_paths.insert(key, Some(h.sha256.clone()));
        Ok(Some(h.sha256))
    }

    fn write_file<'i>(
        &mut self,
        d: &Loaded,
        e: &'i Entry,
        p: Prepared<'i>,
        fres: &mut FileResult,
        touched: &mut BTreeSet<&'i str>,
    ) -> Result<(), EngineError> {
        let hashes = p.hashes.map_err(EngineError::Other)?;
        let source_file_id = self.source_file(e, &hashes)?;

        if p.variant.is_some()
            || p.uncovered.is_some()
            || p.failure.is_some()
            || !p.notes.is_empty()
        {
            let detail = file_detail(p.uncovered.as_ref(), p.failure.as_ref(), &p.notes)?;
            self.writer.add_description_file(
                &d.desc.id,
                source_file_id,
                p.variant.as_deref(),
                p.uncovered.is_some(),
                detail.as_deref(),
            )?;
        }
        if p.uncovered.is_some() {
            self.totals.uncovered_files += 1;
        }
        fres.variant = p.variant;
        fres.uncovered = p.uncovered;
        fres.notes = p.notes;
        // A file that was not (fully) hashed is a warning of the run (`run.json`, `errors.jsonl`);
        // a file whose content is unknown (name only) is not.
        if let Some(note) = &hashes.note
            && !flown6_image::versions::entry_content_unknown(e)
        {
            fres.notes.push(note.clone());
        }
        for row in p.rows {
            if row.error.is_some() {
                fres.errors += 1;
                self.totals.conversion_errors += 1;
                if fres.error_samples.len() < 5 {
                    for msg in &row.errors {
                        // Only field name and reason, without values over 24 characters (see convert::short).
                        if fres.error_samples.len() < 5 && !fres.error_samples.contains(msg) {
                            fres.error_samples.push(msg.clone());
                        }
                    }
                }
            }
            let artifact_id = self.writer.add_artifact(&ArtifactRow {
                description_id: d.desc.id.clone(),
                source_file_id,
                source_ref: row.source_ref,
                ts: row.ts,
                data: row.data,
                error: row.error,
                time_raw: row.time_raw,
                raw_values: row.raw_values,
                origin: row.origin.map(str::to_string),
                local_times: row.local_times,
                ts_field: row.ts_field,
            })?;
            fres.rows += 1;
            self.totals.artifacts += 1;
            for m in row.media {
                match m {
                    PreparedMedia::Blob { media: None, .. } => {}
                    PreparedMedia::Blob {
                        field,
                        media: Some(b),
                    } => {
                        let sha = self.add_blob_media(b, source_file_id)?;
                        self.writer.link_media(artifact_id, &sha, &field)?;
                    }
                    PreparedMedia::Path {
                        field,
                        reference,
                        media,
                        ..
                    } => {
                        let hit = media.as_ref().map(|m| m.entry);
                        let matched = media.as_ref().map(|m| m.matched);
                        if let Some(sha) = self.add_path_media(&e.path, &reference, media, fres)? {
                            self.writer
                                .link_media_via(artifact_id, &sha, &field, matched)?;
                            if let Some(hit) = hit {
                                touched.insert(hit.path.as_str());
                            }
                        }
                    }
                }
            }
        }
        p.failure.map_or(Ok(()), Err)
    }
}

/// Runs the catalog against an image and writes `out` (case file) and optionally `run.json`.
pub fn run(
    catalog: &Catalog,
    image: &dyn ImageSource,
    out: &Path,
    opts: &RunOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<RunReport, EngineError> {
    // Writing goes to a temp file next to it; only after successful completion does it replace
    // `out` by rename. Cancellation or errors leave an existing case file untouched.
    let tmp = partial_path(out);
    // Passed-in key files (e.g. the keychain next to the file archive) as files of the
    // image, so that their descriptions evaluate them (see [`crate::keyfiles`]).
    let host_keys: Vec<std::path::PathBuf> =
        opts.key_files.iter().map(|(_, p)| p.clone()).collect();
    let with_keys = crate::keyfiles::WithKeyFiles::new(image, &host_keys);
    let image: &dyn ImageSource = match &with_keys {
        Some(w) => w,
        None => image,
    };
    // One run per target at a time, across processes (CLI, a second FLOW, network nodes): the
    // second one would delete the first one's `<out>.partial` or silently replace its result.
    // Callers that open the image first (minutes for carving or a large mail store) take the lock
    // before that with [`lock_target`]; then it is already held here.
    let _lock = if TargetLock::held_here(out) {
        None
    } else {
        Some(TargetLock::acquire(out)?)
    };
    if opts.keep_existing {
        check_target_free(out)?;
    }
    // Leftovers of a crashed attempt (ADR 0065) – a run always starts fresh.
    remove_with_journals(&tmp);
    // Ctrl+C also interrupts a long SQLite query, not only the next file.
    let _cancel_sqlite = crate::extract::sqlite::CancelWatch::new(opts.cancel.clone());
    let r = run_inner(catalog, image, out, &tmp, opts, progress);
    if r.is_err() {
        remove_with_journals(&tmp);
    }
    r
}

/// Error if a case file already exists at `out` (also as a folder or dead symlink).
fn check_target_free(out: &Path) -> Result<(), EngineError> {
    if std::fs::symlink_metadata(out).is_ok() {
        return Err(EngineError::Case(flown6_case::CaseError::Input(format!(
            "The case file {} already exists and would be replaced; nothing was changed.",
            out.display()
        ))));
    }
    Ok(())
}

/// Takes the lock of the target case file `out` (`<out>.lock`) for this process before the image
/// is opened, so a second run into the same target fails at once instead of after opening its
/// image. [`run`] into `out` then uses this lock while the guard lives. Fails with an input error
/// if another run holds it.
pub fn lock_target(out: &Path) -> Result<TargetLock, EngineError> {
    TargetLock::acquire(out)
}

/// Removes the lock file of `out` left by a run that was killed (the operating system released
/// its lock, the file stays). Only if no other run holds it: a running run keeps its lock. A
/// lock of this process is removed too (the caller is about to end hard).
pub fn remove_stale_lock(out: &Path) {
    let path = TargetLock::path_of(out);
    if TargetLock::held_here(out) {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let Ok(f) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    else {
        return;
    };
    if f.try_lock().is_ok() {
        let _ = std::fs::remove_file(&path);
    }
}

/// Targets this process holds a [`TargetLock`] on (lock file paths).
static HELD: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Exclusive lock on `<out>.lock` for the whole run. Held by the operating system: a crashed
/// or killed run releases it at once. The file is removed again at the end.
pub struct TargetLock {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
}

impl TargetLock {
    fn path_of(out: &Path) -> std::path::PathBuf {
        let mut name = out.file_name().unwrap_or_default().to_os_string();
        name.push(".lock");
        out.with_file_name(name)
    }

    /// This process already holds the lock of `out` ([`lock_target`]).
    fn held_here(out: &Path) -> bool {
        let p = TargetLock::path_of(out);
        HELD.lock().unwrap_or_else(|e| e.into_inner()).contains(&p)
    }

    fn acquire(out: &Path) -> Result<TargetLock, EngineError> {
        let lock = TargetLock::acquire_file(out)?;
        if lock.file.is_some() {
            HELD.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(lock.path.clone());
        }
        Ok(lock)
    }

    fn acquire_file(out: &Path) -> Result<TargetLock, EngineError> {
        let path = TargetLock::path_of(out);
        // The run creates the folder of the case file anyway; the lock must exist before.
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(dir);
        }
        // A run that cannot create the lock file cannot write the case file there either: the
        // run then fails on that with the precise reason.
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
        else {
            return Ok(TargetLock { path, file: None });
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(EngineError::Case(flown6_case::CaseError::Input(format!(
                    "Another run is writing the case file {} right now (lock {}). Wait until it has finished or choose another target.",
                    out.display(),
                    path.display()
                ))));
            }
            // File system without locks (some network shares): nothing to coordinate.
            Err(std::fs::TryLockError::Error(_)) => {
                return Ok(TargetLock { path, file: None });
            }
        }
        // The previous holder may have removed the file between our open and our lock: the
        // lock would then sit on a file nobody else can find. Take it again on the new one.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let same = match (file.metadata(), std::fs::metadata(&path)) {
                (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
                _ => false,
            };
            if !same {
                drop(file);
                return TargetLock::acquire_file(out);
            }
        }
        Ok(TargetLock {
            path,
            file: Some(file),
        })
    }
}

impl Drop for TargetLock {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = held.iter().position(|p| *p == self.path) {
                held.swap_remove(i);
            }
            drop(held);
            // Removed while still held, so no other run can take a lock on the old file and
            // believe it alone. (Windows refuses while another process has it open; it stays.)
            let _ = std::fs::remove_file(&self.path);
            drop(f);
        }
    }
}

/// Hashes stored in the image container at `label` (E01/Ex01, AFF4) as a JSON object with the
/// keys present (`md5`, `sha1`, `sha256`); `None` if `label` is no such file or stores none.
fn stored_image_hashes(label: &str) -> Option<serde_json::Value> {
    let p = Path::new(label);
    if !p.is_file() {
        return None;
    }
    let h = flown6_image::stored_hashes(p)?;
    let mut m = serde_json::Map::new();
    for (k, v) in [("md5", h.md5), ("sha1", h.sha1), ("sha256", h.sha256)] {
        if let Some(v) = v {
            m.insert(k.into(), serde_json::Value::String(v));
        }
    }
    (!m.is_empty()).then_some(serde_json::Value::Object(m))
}

/// Temp file for a running run: `<out>.partial` in the same folder (rename stays atomic).
fn partial_path(out: &Path) -> std::path::PathBuf {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    out.with_file_name(name)
}

fn remove_with_journals(p: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", p.display()));
    }
}

/// Replaces `out` with the finished `tmp`; outdated journals of the old case file are dropped.
/// Plans the move of annotations from the record keys of the old case file `old` to those of the
/// new one `new` (both read only, closed again before the replacement).
fn plan_key_moves(
    notes: &flown6_case::notes::Notes,
    old: &Path,
    new: &Path,
    old_sha: &str,
) -> Result<flown6_case::notes::KeyPlan, flown6_case::CaseError> {
    let o = flown6_case::open_read_only(old)?;
    let n = flown6_case::open_read_only(new)?;
    flown6_case::notes::plan_key_moves(notes, &o, &n, old_sha, None)
}

fn commit_case(tmp: &Path, out: &Path) -> Result<(), EngineError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let p = std::path::PathBuf::from(format!("{}{suffix}", out.display()));
        if p.exists() {
            retry_in_use(|| std::fs::remove_file(&p))?;
        }
    }
    retry_in_use(|| std::fs::rename(tmp, out))?;
    Ok(())
}

/// Windows refuses to replace or delete a file another handle still has open: a virus scanner
/// or the index, or FLOW Explore's background threads in the seconds after a case was closed.
/// Such handles go away by themselves, so try again for a while instead of failing the run.
fn retry_in_use(mut f: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match f() {
            // ERROR_ACCESS_DENIED (5) and ERROR_SHARING_VIOLATION (32).
            Err(e)
                if cfg!(windows)
                    && matches!(e.raw_os_error(), Some(5 | 32))
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

/// Description files over all files (`app.package: filesystem`, glob `**/*`, e.g.
/// `filesystem/timestamps`, `filesystem/media`) exist per platform; they would deliver the same
/// files several times. Per kind only those of the detected platforms run; if none matches (nothing
/// detected, or the platform lacks this kind), the first of the kind in the catalog runs. The category
/// does not count: media and documents are under `media` or `documents`, timestamps under `filesystem`.
/// If several platforms are detected (e.g. Windows with a WSL or VM disk in it), only one runs per
/// kind – that of the main system (`primary`); the variants are equivalent, otherwise every
/// file would be in the case twice.
/// Packages whose descriptions read a file format rather than an operating system: run on every image.
const PLATFORM_NEUTRAL: &[&str] = &[
    "filesystem",
    "Crypto",
    "WebServer",
    "com.topografix.GPX",
    "Microsoft.Windows.CrashDumps",
    // PST/OST/MSG (ADR 0085): mail stores are copied between systems; one description only.
    "com.microsoft.Outlook",
    // OneNote sections and tables of contents (ADR 0092): copied, synchronised, on macOS too.
    "com.microsoft.OneNote",
];

/// Platform-neutral package: in [`PLATFORM_NEUTRAL`], a data export (`Export.…`, ADR 0085),
/// which lies wherever it was copied to or is the source itself, or an own importer
/// (`custom.…`, ADR 0089).
fn neutral_package(pkg: &str) -> bool {
    PLATFORM_NEUTRAL.contains(&pkg)
        || pkg.starts_with("Export.")
        || pkg.starts_with(flown6_catalog::importers::PACKAGE_PREFIX)
}

/// `gate`: an operating system was detected (not merely inferred from the file system). Then
/// only descriptions of detected platforms run (ADR 0058) – no Linux descriptions on a
/// Mac. macOS includes the iOS descriptions (same Apple formats: keychain, "Find My" …).
fn platform_skips(
    catalog: &Catalog,
    detected: &BTreeSet<&str>,
    primary: Option<&str>,
    gate: bool,
) -> Vec<bool> {
    // Applies equally to every platform: all files (`**/*`) or the overviews created by FLOW
    // (`$FLOW/…`, ADR 0057) – only one platform variant runs per image.
    // Also every description with a platform-independent glob (`**/…`): if it exists for several
    // platforms (web shells, crypto …), it would otherwise run per platform – duplicate records.
    let catch_all = |d: &Loaded| {
        let g = d.desc.source.path_glob.trim_start_matches('/');
        (d.desc.app.package == "filesystem" && (g == "**/*" || g.starts_with("$FLOW/")))
            || g.starts_with("**/")
    };
    let tail = |d: &Loaded| d.desc.id.split_once('/').map_or("", |(_, t)| t).to_string();
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, d) in catalog.descriptions.iter().enumerate() {
        if catch_all(d) {
            groups.entry(tail(d)).or_default().push(i);
        }
    }
    let mut skip = vec![false; catalog.descriptions.len()];
    for members in groups.values() {
        let keep: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&i| detected.contains(catalog.descriptions[i].desc.platform.as_str()))
            .collect();
        // No variant for the detected platform: then none at all – otherwise the collection would appear
        // under a foreign platform name (Android image with "chromeos/filesystem/timestamps").
        // A platform-neutral package with a single description (Outlook) has no variant
        // for the detected platform but runs everywhere.
        let neutral = members.len() == 1
            && neutral_package(&catalog.descriptions[members[0]].desc.app.package);
        let keep = if keep.is_empty() {
            if gate && !detected.is_empty() && !neutral {
                Vec::new()
            } else {
                vec![members[0]]
            }
        } else if keep.len() > 1 {
            let main = keep
                .iter()
                .copied()
                .find(|&i| Some(catalog.descriptions[i].desc.platform.as_str()) == primary)
                .unwrap_or(keep[0]);
            vec![main]
        } else {
            keep
        };
        for &i in members {
            skip[i] = !keep.contains(&i);
        }
    }
    if gate {
        let allowed = |p: &str| detected.contains(p) || (p == "ios" && detected.contains("macos"));
        // iOS descriptions only run along under macOS if the package does not also exist for macOS:
        // Apple databases with the same name (PowerLog, Notes …) have their own schema under macOS,
        // the iOS queries would only report "structure not covered" there.
        let macos_packages: BTreeSet<&str> = catalog
            .descriptions
            .iter()
            .filter(|d| d.desc.platform.as_str() == "macos")
            .map(|d| d.desc.app.package.as_str())
            .collect();
        // Same app, different package name: then only the same artifact is dropped (Safari history),
        // not the remaining iOS descriptions of the package (tabs, searches).
        const IOS_TO_MACOS: &[(&str, &str)] = &[("com.apple.mobilesafari", "com.apple.Safari")];
        let macos_ids: BTreeSet<&str> = catalog
            .descriptions
            .iter()
            .filter(|d| d.desc.platform.as_str() == "macos")
            .map(|d| d.desc.id.as_str())
            .collect();
        let ios_via_macos = !detected.contains("ios") && detected.contains("macos");
        for (i, d) in catalog.descriptions.iter().enumerate() {
            let pkg = d.desc.app.package.as_str();
            let same_artifact = || {
                IOS_TO_MACOS.iter().any(|(ios, mac)| {
                    *ios == pkg
                        && d.desc.id.rsplit('/').next().is_some_and(|art| {
                            macos_ids.contains(format!("macos/{mac}/{art}").as_str())
                        })
                })
            };
            let shadowed = ios_via_macos
                && d.desc.platform.as_str() == "ios"
                && (macos_packages.contains(pkg) || same_artifact());
            if !neutral_package(&d.desc.app.package)
                && (!allowed(d.desc.platform.as_str()) || shadowed)
            {
                skip[i] = true;
            }
        }
    }
    skip
}

fn run_inner(
    catalog: &Catalog,
    image: &dyn ImageSource,
    out: &Path,
    tmp: &Path,
    opts: &RunOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<RunReport, EngineError> {
    // Record panics in jobs quietly with location instead of per file on stderr (ADR 0065).
    flown6_guard::install_panic_hook();
    let entries = image.entries();
    let (threads, storage) = crate::resources::workers_for(
        opts.threads,
        Some(Path::new(&opts.image_label)).filter(|p| p.exists()),
    );
    let created_at = opts.created_at.clone().unwrap_or_else(now_iso);
    // Cancelled while the image was being opened: nothing to report any more.
    opts.check_cancel()?;
    // Replacing a case file made from a different image: its sidecar's tags and comments would
    // land on the other image's records (they hang on `record_key`). Refused before any work
    // unless the caller asked (CLI `--replace-different-image`, FLOW after asking).
    let identity = ImageIdentity {
        kind: Some(image.kind()),
        ..ImageIdentity::of_path(Path::new(&opts.image_label))
    };
    let replaced_image = image_identity_differs(out, &identity);
    if let Some(old) = &replaced_image {
        if !opts.allow_different_image {
            return Err(EngineError::Case(flown6_case::CaseError::Input(format!(
                "The case file {} was made from a different image ({old}); replacing it would leave its tags and comments on the records of {}. Nothing was changed. Choose another target, or confirm the replacement (flowN6 run --replace-different-image).",
                out.display(),
                identity.path
            ))));
        }
        progress(&format!(
            "Note: the case file is replaced by a run on a different image (was {old}); tags and comments are kept"
        ));
    }
    progress(&format!(
        "{} files in the image ({}), {} description files, {threads} threads ({}), hashes {}",
        entries.len(),
        image.kind(),
        catalog.descriptions.len(),
        storage.as_str(),
        opts.hash_algos
    ));
    for v in image.encrypted() {
        if v.unlocked {
            progress(&format!(
                "Decrypted: {} in {} ({}, with {})",
                v.name,
                v.label,
                v.cipher.as_deref().unwrap_or("?"),
                flown6_image::crypt::kind_label(v.unlocked_with.as_deref().unwrap_or("?"))
            ));
        }
    }
    for w in image.warnings() {
        progress(&format!("Warning: {w}"));
    }
    let mut key_files = Vec::new();
    for (kind, path) in &opts.key_files {
        let sha256 = flown6_case::file_sha256(path).map_err(|e| {
            EngineError::Other(format!(
                "{} not readable: {} ({e})",
                kind.as_str(),
                path.display()
            ))
        })?;
        progress(&format!(
            "{}: {} (sha256 {sha256})",
            kind.as_str(),
            path.display()
        ));
        key_files.push(KeyFileInfo {
            kind: *kind,
            path: path.display().to_string(),
            sha256,
        });
    }
    // Load only if a description needs it (encrypted sources).
    let keychain = if catalog
        .descriptions
        .iter()
        .any(|d| d.desc.source.cipher.is_some())
    {
        let from_opts = opts
            .key_files
            .iter()
            .filter(|(k, _)| *k == crate::systems::KeyKind::Keychain)
            .find_map(|(_, p)| crate::keychain::Keychain::from_file(p));
        let k = from_opts.or_else(|| crate::keychain::Keychain::from_image(image));
        if let Some(k) = &k {
            progress(&format!(
                "Keychain: {} entries for encrypted sources",
                k.len()
            ));
        }
        k
    } else {
        None
    };
    let systems = crate::systems::detect_systems(image);
    let mut detected: BTreeSet<&str> = systems.iter().map(|s| s.platform.as_str()).collect();
    // No operating system (pure data volume): platform by file system, otherwise e.g.
    // the Android/iOS descriptions would run on NTFS (first group in the catalog).
    let fallback = if detected.is_empty() {
        crate::systems::fallback_platforms(&image.kind())
    } else {
        Vec::new()
    };
    detected.extend(fallback.iter().copied());
    // Main system: the outermost one (not from an image within an image), on a tie the one with the
    // shortest root.
    let primary = systems
        .iter()
        .min_by_key(|s| {
            let nested = s
                .roots
                .iter()
                .all(|r| r.starts_with(flown6_image::nested::NESTED_DIR));
            let shortest = s.roots.iter().map(String::len).min().unwrap_or(usize::MAX);
            (nested, shortest)
        })
        .map(|s| s.platform.as_str());
    let skips = platform_skips(
        catalog,
        &detected,
        primary,
        !systems.is_empty() && !opts.any_platform,
    );
    // Whole platforms that do not apply are only counted (hundreds of ids would bury the log);
    // skipped descriptions of a detected platform (duplicate file system variants, iOS
    // descriptions under macOS …) are named.
    let mut other_platforms: BTreeMap<&str, usize> = BTreeMap::new();
    let mut named: Vec<&str> = Vec::new();
    for (d, _) in catalog.descriptions.iter().zip(&skips).filter(|(_, s)| **s) {
        let p = d.desc.platform.as_str();
        if detected.contains(p) {
            named.push(d.desc.id.as_str());
        } else {
            *other_platforms.entry(p).or_default() += 1;
        }
    }
    if !named.is_empty() || !other_platforms.is_empty() {
        let mut parts = Vec::new();
        if !other_platforms.is_empty() {
            parts.push(format!(
                "{} description files of other platforms ({})",
                other_platforms.values().sum::<usize>(),
                other_platforms
                    .iter()
                    .map(|(p, n)| format!("{p} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !named.is_empty() {
            parts.push(named.join(", "));
        }
        progress(&format!(
            "Detected: {}; skipped: {}",
            if detected.is_empty() {
                "nothing".to_string()
            } else if !fallback.is_empty() {
                format!(
                    "no operating system, by file system {}",
                    fallback.join(", ")
                )
            } else {
                detected.iter().copied().collect::<Vec<_>>().join(", ")
            },
            parts.join("; ")
        ));
    }

    // The finishing step keeps its temporary data in memory only when it fits there.
    flown6_case::writer::set_memory_probe(crate::resources::memory);
    let writer = CaseWriter::create_with(
        tmp,
        flown6_case::WriterOptions {
            cache_kib: crate::resources::sqlite_cache_kib(),
            content_index: opts.content_index,
            fts_fold: opts.fts_fold,
        },
    )?;
    let catalog_version = catalog.version();
    writer.set_meta("engine_version", ENGINE_VERSION)?;
    writer.set_meta("engine_build", ENGINE_BUILD)?;
    writer.set_meta("catalog_commit", &catalog_version)?;
    writer.set_meta("catalog_content_hash", &catalog.content_hash())?;
    // Catalog level (ADR 0078): what this engine reads, and what it had to leave out.
    writer.set_meta("catalog_level", &flown6_catalog::CATALOG_LEVEL.to_string())?;
    if !catalog.skipped.is_empty() {
        progress(&format!(
            "Skipped (need a newer FLOW): {}",
            catalog
                .skipped
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        writer.set_meta(
            "skipped_descriptions",
            &serde_json::Value::Array(catalog.skipped.iter().map(|s| s.meta_json()).collect())
                .to_string(),
        )?;
    }
    // Local descriptions (ADR 0060): not yet in the official catalog, marked in the viewer.
    let local = flown6_catalog::local::local_descriptions(catalog);
    if !local.is_empty() {
        progress(&format!(
            "Local descriptions (not in the official catalog): {}",
            local
                .iter()
                .filter_map(|l| l["id"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        writer.set_meta(
            flown6_catalog::local::META_KEY,
            &serde_json::Value::Array(local).to_string(),
        )?;
    }
    // The image was hashed at acquisition; the run only hashes the files inside it.
    writer.set_meta("image_hash", "")?;
    // Identity of the exhibit: the hashes the acquiring tool stored in the container (E01/Ex01,
    // AFF4), as stated there – not recomputed by the run (`flowN6 image verify` does that). They
    // tie the case file to the acquisition report without hashing the whole image again. Content
    // of the image, not its location: the case file stays independent of where the image lies.
    let stored_hashes = stored_image_hashes(&opts.image_label);
    if let Some(h) = &stored_hashes {
        writer.set_meta("image_stored_hashes", &h.to_string())?;
    }
    // On request: are the image's bytes those the acquisition recorded? Reads the whole image.
    let stored_hashes_check = if opts.verify_stored_hashes {
        let check = crate::stored_verify::verify(
            Path::new(&opts.image_label),
            stored_hashes.as_ref(),
            opts.cancel.as_deref(),
            &mut *progress,
        )?;
        Some(check)
    } else {
        None
    };
    writer.set_meta("image_kind", &image.kind())?;
    writer.set_meta("hash_algos", &opts.hash_algos.to_string())?;
    writer.set_meta("perceptual_version", flown6_case::pdq::VERSION)?;
    // External tools for thumbnails (HEIC, video, PDF): their version is part of
    // reproducibility, as is the run option for documents (ADR 0029).
    let doc_previews = !opts.skip_doc_previews;
    let preview_tools = crate::preview::tools(doc_previews);
    writer.set_meta("preview_tools", &preview_tools)?;
    writer.set_meta("doc_previews", if doc_previews { "on" } else { "off" })?;
    if crate::preview::ffmpeg().is_none() {
        progress("Note: ffmpeg not found – no thumbnails for HEIC and videos");
    }
    if !doc_previews {
        progress("Thumbnails for documents: switched off");
    } else if crate::preview::pdf::renderer().is_none() {
        progress(
            "Note: pdfium not found (flown6-pdfthumb with the pdfium library) – no thumbnails for PDF",
        );
    }
    writer.set_meta("created_at", &created_at)?;
    // Detected systems with version: pre-fill for the verification on the device (ADR 0024).
    writer.set_meta(
        "systems",
        &serde_json::to_string(
            &systems
                .iter()
                .map(|s| serde_json::json!({ "platform": s.platform, "name": s.name }))
                .collect::<Vec<_>>(),
        )
        .unwrap_or_else(|_| "[]".into()),
    )?;

    // Glob matching of all description files in parallel; jobs in serial write order.
    let mut matched_ok: Vec<Vec<&Entry>> = Vec::new();
    let mut matched_err = None;
    let indexes: Vec<usize> = (0..catalog.descriptions.len()).collect();
    for m in crate::par::map(&indexes, threads, |&i| {
        if skips[i] {
            Ok(Vec::new())
        } else {
            matched_files(&catalog.descriptions[i], entries)
        }
    }) {
        match m {
            Ok(files) => matched_ok.push(files),
            Err(err) => {
                matched_err = Some(err);
                break;
            }
        }
    }
    // Review carved files (ADR 0028) before the jobs are created: old copies and empty
    // finds are dropped, carved SQLite databases join the descriptions of their app. Both
    // depend only on the content, not on the thread count. Without carved files nothing happens.
    let hashes = HashCache::new(
        entries,
        opts.hash_algos,
        storage.prefetch_readers(),
        image.volumes(),
    );
    let cancel = || opts.check_cancel();
    let noise =
        crate::carved::drop_noise(image, entries, threads, &|e| hashes.get(image, e), &cancel)?;
    let mut carved_sqlite_assigned = 0u64;
    if noise.carved > 0 {
        progress(&format!(
            "Carving: {} finds, of which {} with already existing content and {} empty ones were discarded",
            noise.carved, noise.duplicates, noise.empty
        ));
        if !noise.paths.is_empty() {
            for files in &mut matched_ok {
                files.retain(|e| !noise.paths.contains(e.path.as_str()));
            }
        }
        let dbs: Vec<&Entry> = entries
            .iter()
            .filter(|e| {
                crate::carved::is_carved_sqlite(e) && !noise.paths.contains(e.path.as_str())
            })
            .collect();
        let assigned = crate::carved::sqlite_matches(
            image, catalog, &skips, &detected, &dbs, threads, &cancel,
        )?;
        if !dbs.is_empty() {
            progress(&format!(
                "Carving: {} SQLite databases, {} assigned to an app by their schema",
                dbs.len(),
                assigned.len()
            ));
        }
        carved_sqlite_assigned = assigned.len() as u64;
        for (path, descs) in &assigned {
            // The entry from `entries` (same lifetime as the other jobs).
            let Some(e) = entries
                .binary_search_by(|x| x.path.as_str().cmp(path))
                .ok()
                .and_then(|i| entries.get(i))
            else {
                continue;
            };
            for &di in descs {
                if let Some(files) = matched_ok.get_mut(di)
                    && !files.iter().any(|x| x.path == e.path)
                {
                    // Files stay sorted by path (write order).
                    let at = files.partition_point(|x| x.path < e.path);
                    files.insert(at, e);
                }
            }
        }
    }
    let jobs: Vec<(usize, &Entry)> = matched_ok
        .iter()
        .enumerate()
        .flat_map(|(di, files)| files.iter().map(move |e| (di, *e)))
        .collect();

    let sh = Shared {
        image,
        catalog_root: &catalog.root,
        idx: MediaIndex::new(entries),
        hashes,
        heads: std::iter::repeat_with(OnceLock::new)
            .take(entries.len())
            .collect(),
        copies: extract::sqlite::SqliteCopies::new(
            jobs.iter()
                .filter(|(di, _)| catalog.descriptions[*di].desc.source.kind == SourceKind::Sqlite)
                .map(|(_, e)| e.path.as_str()),
        ),
        parsed: extract::shared::ParseCache::new(
            jobs.iter()
                .filter(|(di, _)| shares_parse(catalog.descriptions[*di].desc.source.kind))
                .map(|(_, e)| e.path.as_str()),
            opts.parse_cache_limit
                .unwrap_or_else(extract::shared::ParseCache::default_limit),
        ),
        keychain,
        written: Mutex::new(HashSet::new()),
        threads,
        media_threads: AtomicUsize::new(threads),
        doc_previews,
    };
    let mut w = Writer {
        writer,
        media_paths: HashMap::new(),
        totals: Totals::default(),
        written: &sh.written,
    };
    w.totals.descriptions_checked = catalog.descriptions.len();
    w.totals.carved_duplicates = noise.duplicates;
    w.totals.carved_empty = noise.empty;
    w.totals.carved_sqlite_assigned = carved_sqlite_assigned;

    // Workers run ahead of the writer as far as the result buffer allows: a huge file
    // (hiberfil.sys, a large DB) thus does not hold up the other workers.
    let sched = Sched::new(
        opts.pending_limit
            .unwrap_or_else(|| crate::resources::pending_limit(0)),
    );
    let written = std::thread::scope(|s| {
        let (tx, rx) = mpsc::channel();
        for _ in 0..threads {
            let tx = tx.clone();
            let (sh, sched, jobs) = (&sh, &sched, &jobs);
            s.spawn(move || worker(sh, sched, jobs, catalog, opts, &tx));
        }
        drop(tx);
        let r = write_all(
            &mut w,
            image,
            catalog,
            &matched_ok,
            matched_err,
            &sched,
            &rx,
            opts,
            progress,
        );
        sched.stop();
        r
    });
    let (results, touched) = written?;

    // Untouched files, grouped by package and file type (detection parallel, counting serial).
    progress("Grouping untouched files …");
    let chunks: Vec<(usize, &[Entry])> = entries
        .chunks(1024)
        .enumerate()
        .map(|(n, c)| (n * 1024, c))
        .collect();
    let typed = crate::par::map(&chunks, threads, |&(first, chunk)| {
        opts.check_cancel()?;
        let mut resolver = PackageResolver::new(image);
        Ok::<_, EngineError>(
            chunk
                .iter()
                .enumerate()
                // Discarded carved files are neither touched nor untouched: they only count
                // in `totals.carved_duplicates` or `carved_empty`.
                // Alias paths (symlink/mount copies, ADR 0059) count as touched together with the original.
                .filter(|(_, e)| {
                    !touched.contains(e.path.as_str())
                        && !noise.paths.contains(e.path.as_str())
                        && !mount_alias(&e.path, entries)
                })
                .map(|(k, e)| {
                    let pkg = resolver.resolve(&e.path);
                    // The start of the file was usually read already (`head_facts`).
                    let ty = match sh.heads.get(first + k).and_then(OnceLock::get) {
                        Some(f) => f.layout,
                        None => detect_type(&e.path, &head(image, &e.path, UNTOUCHED_HEAD)),
                    };
                    (e, pkg, ty)
                })
                .collect::<Vec<_>>(),
        )
    });
    let mut groups: BTreeMap<(String, String), UntouchedGroup> = BTreeMap::new();
    for chunk in typed {
        for (e, pkg, ty) in chunk? {
            let g = groups
                .entry((pkg.platform.clone(), pkg.package.clone()))
                .or_insert_with(|| UntouchedGroup {
                    platform: pkg.platform.clone(),
                    package: pkg.package.clone(),
                    files: 0,
                    bytes: 0,
                    types: BTreeMap::new(),
                    examples: Vec::new(),
                });
            g.files += 1;
            g.bytes += e.size;
            *g.types.entry(ty.to_string()).or_default() += 1;
            if g.examples.len() < 10
                && matches!(
                    ty,
                    "sqlite"
                        | "plist"
                        | "json"
                        | "xml"
                        | "leveldb"
                        | "abx"
                        | "segb"
                        | "ese"
                        | "evtx"
                        | "registry"
                        | "prefetch"
                        | "lnk"
                        | "onenote"
                )
            {
                g.examples.push(e.path.clone());
            }
        }
    }
    let untouched: Vec<UntouchedGroup> = groups.into_values().collect();
    w.totals.packages_with_untouched_files = untouched
        .iter()
        .filter(|g| !g.package.starts_with("system:"))
        .count();

    progress("Finishing the case file (indexes, full-text search) …");
    let descs: Vec<&flown6_catalog::Description> =
        catalog.descriptions.iter().map(|d| &d.desc).collect();
    // Files read from damaged image data (ADR 0065 addendum 2026-11-27).
    let damaged_files = sh.hashes.damaged();
    w.totals.damaged_files = damaged_files.len() as u64;
    if !damaged_files.is_empty() {
        progress(&format!(
            "{} file(s) were read (partly) from damaged image data – see errors.jsonl",
            damaged_files.len()
        ));
    }
    let totals = w.totals.clone();
    w.writer
        .finish_cancellable(&descs, &mut *progress, opts.cancel.clone())
        .map_err(|e| match opts.check_cancel() {
            Err(c) => c,
            Ok(()) => e.into(),
        })?;
    opts.check_cancel()?;
    // The sidecar (tags, notes) is kept on replacement; annotations hang on `record_key` and
    // stay valid in the new case file (ADR 0012). An error here does not abort the run: the
    // annotations then stay on the old hash, the viewer warns.
    let notes_path = flown6_case::store::default_notes(out);
    // What is replaced, for the activity entry `case.replace`.
    let old_image = out.is_file().then(|| {
        flown6_case::store::run_report_of(out)
            .and_then(|r| r.image_path())
            .unwrap_or_default()
    });
    let handoff = flown6_case::notes::before_replace(out, &notes_path).unwrap_or_else(|e| {
        progress(&format!(
            "Sidecar {} not taken over: {e}",
            notes_path.display()
        ));
        None
    });
    if opts.keep_existing {
        check_target_free(out)?;
    }
    // Record keys that changed for the same record (ADR 0012 addendum 2026-11-27): decided now,
    // while the old case file still exists, applied once the new one is in place.
    let key_plan = handoff.as_ref().and_then(|(notes, _, old_sha)| {
        plan_key_moves(notes, out, tmp, old_sha)
            .map_err(|e| progress(&format!("Sidecar: record keys not checked: {e}")))
            .ok()
    });
    commit_case(tmp, out)?;
    let case_sha = flown6_case::file_sha256(out)?;
    if let Some((notes, m, _)) = handoff {
        if m.migrated > 0 || m.remaining > 0 {
            progress(&format!(
                "Sidecar: {} old targets switched to record_key, {} without artifact",
                m.migrated, m.remaining
            ));
        }
        let old_sha = notes.bound_case().unwrap_or_default();
        if let Some(plan) = key_plan {
            match notes.apply_key_moves(&plan, &case_sha) {
                Ok(k) if k.moved + k.unmatched + k.kept > 0 => {
                    let (moved, kept, unmatched) = (k.moved, k.kept, k.unmatched);
                    progress(&format!(
                        "Annotations: {moved} records moved to their new record key, {kept} kept, {unmatched} not found (activity log)"
                    ));
                }
                Ok(_) => {}
                Err(e) => progress(&format!("Sidecar: record keys not moved: {e}")),
            }
        }
        if let Err(e) = notes.rebind(&case_sha) {
            progress(&format!(
                "Sidecar {} not taken over: {e}",
                notes_path.display()
            ));
        }
        // Every replacement of an annotated case file is in its log, with both case files and
        // images; a different image is marked.
        let author = opts
            .author
            .clone()
            .filter(|a| !a.trim().is_empty())
            .or_else(|| std::env::var("USER").ok())
            .or_else(|| std::env::var("USERNAME").ok())
            .unwrap_or_else(|| "Examiner".into());
        let detail = format!(
            "{}case file SHA-256 {old_sha} → {case_sha}; image {} → {}",
            if replaced_image.is_some() {
                "different image; "
            } else {
                ""
            },
            old_image
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("?"),
            identity.path
        );
        if let Err(e) = notes.log(
            &author,
            "case.replace",
            Some(&out.display().to_string()),
            Some(&detail),
        ) {
            progress(&format!(
                "Note: activity entry case.replace not written ({e})"
            ));
        }
    }

    let mut warnings = image.warnings();
    if let Some(c) = stored_hashes_check
        .as_ref()
        .filter(|c| matches!(c.result.as_str(), "mismatch" | "damaged"))
    {
        warnings.push(c.summary());
    }
    let report = RunReport {
        report_version: REPORT_VERSION,
        engine_version: ENGINE_VERSION.into(),
        engine_build: ENGINE_BUILD.into(),
        catalog_version,
        catalog_content_hash: catalog.content_hash(),
        image: ImageInfo {
            path: opts.image_label.clone(),
            kind: image.kind(),
            sha256: None,
            stored_hashes,
            files: entries.len(),
            warnings,
            systems,
            key_files,
            encrypted: image.encrypted(),
            carving: image.carving(),
            stored_hashes_check,
        },
        case: CaseInfo {
            // Canonical: a relative path names a folder nobody knows later.
            path: flown6_case::store::canonical_path(out)
                .display()
                .to_string(),
            sha256: case_sha,
        },
        totals,
        results,
        untouched,
        damaged_files,
        meta: ReportMeta {
            created_at,
            doc_previews,
            preview_tools,
        },
    };
    if opts.write_report {
        let p = flown6_case::store::default_run_report(out);
        let json =
            serde_json::to_string_pretty(&report).map_err(|e| EngineError::Other(e.to_string()))?;
        std::fs::write(p, json + "\n")?;
        // Compact error log (ADR 0065); an error here does not cost the run.
        let errors = errors_log_path(out);
        if let Err(e) = problems(&report).write(&errors) {
            progress(&format!(
                "Note: {} not written ({e})",
                errors.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }
    Ok(report)
}

/// Error log of the run next to its run report: `errors.jsonl` for `case.db`,
/// `<stem>.errors.jsonl` for other case files ([`flown6_case::store::default_errors_log`]).
pub fn errors_log_path(case_path: &Path) -> std::path::PathBuf {
    flown6_case::store::default_errors_log(case_path)
}

/// All errors of a run for `errors.jsonl`: notices of the image access, file errors per
/// description (kind from the message), conversion errors (examples) and uncovered
/// structures.
pub fn problems(report: &RunReport) -> flown6_guard::problems::Collector {
    use flown6_guard::problems::{Problem, classify};
    let mut c = flown6_guard::problems::Collector::new();
    for w in &report.image.warnings {
        c.add(Problem::new("image", "warning", w.clone()));
    }
    for d in &report.damaged_files {
        c.add(Problem::new("image", "damaged", d.damage.message()).path(d.path.clone()));
    }
    for r in &report.results {
        for f in &r.files {
            if let Some(e) = &f.error {
                c.add(
                    Problem::new("extract", classify(e), e.clone())
                        .path(f.path.clone())
                        .source(r.id.clone()),
                );
            }
            for s in &f.error_samples {
                c.add(
                    Problem::new("extract", "conversion", s.clone())
                        .path(f.path.clone())
                        .source(r.id.clone()),
                );
            }
            for n in f
                .notes
                .iter()
                .filter(|n| n.starts_with(HASH_NOTE_NONE) || n.starts_with(HASH_NOTE_PARTIAL))
            {
                c.add(
                    Problem::new("hash", "warning", n.clone())
                        .path(f.path.clone())
                        .source(r.id.clone()),
                );
            }
            if f.uncovered.is_some() {
                c.add(
                    Problem::new("extract", "uncovered", "no variant matches the structure")
                        .path(f.path.clone())
                        .source(r.id.clone()),
                );
            }
        }
    }
    c
}

/// Writer side: walks the description files in catalog order and writes the
/// prepared jobs as soon as the next one in line has arrived.
#[allow(clippy::too_many_arguments)]
fn write_all<'i>(
    w: &mut Writer<'_>,
    image: &'i dyn ImageSource,
    catalog: &Catalog,
    matched: &[Vec<&'i Entry>],
    mut matched_err: Option<EngineError>,
    sched: &Sched,
    rx: &mpsc::Receiver<(usize, Msg<'i>)>,
    opts: &RunOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<(Vec<DescriptionResult>, BTreeSet<&'i str>), EngineError> {
    let mut pending: BTreeMap<usize, Msg<'i>> = BTreeMap::new();
    let mut next = 0usize;
    let mut touched: BTreeSet<&'i str> = BTreeSet::new();
    let mut results = Vec::new();
    let mut gauge = crate::resources::MemoryGauge::new();
    for (di, d) in catalog.descriptions.iter().enumerate() {
        opts.check_cancel()?;
        w.writer
            .add_description(&d.desc.id, d.desc.version, &d.sha256, &d.yaml)?;
        let Some(files) = matched.get(di) else {
            return Err(matched_err
                .take()
                .unwrap_or_else(|| EngineError::Other("glob match missing".into())));
        };
        if files.is_empty() {
            continue;
        }
        progress(&format!("{}: {} file(s)", d.desc.id, files.len()));
        let mut dres = DescriptionResult {
            id: d.desc.id.clone(),
            version: d.desc.version,
            status: d.desc.status().as_str().to_string(),
            rows: 0,
            errors: 0,
            files: Vec::new(),
        };
        for &e in files {
            opts.check_cancel()?;
            let started = std::time::Instant::now();
            let msg = loop {
                if let Some(m) = pending.remove(&next) {
                    break m;
                }
                match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                    Ok((i, m)) => {
                        pending.insert(i, m);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // Make long single files visible (huge DB, hiberfil.sys …).
                        progress(&format!(
                            "… {} ({} MB) in progress for {} s, {} further jobs finished",
                            e.path,
                            e.size / 1_000_000,
                            started.elapsed().as_secs(),
                            pending.len()
                        ));
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(EngineError::Other("worker terminated".into()));
                    }
                }
            };
            next += 1;
            sched.advance(next);
            if opts.pending_limit.is_none()
                && let Some(limit) = gauge.poll(sched.pending.load(Ordering::Relaxed))
            {
                sched.limit.store(limit, Ordering::Release);
            }
            if matches!(msg, Msg::Skipped) {
                continue;
            }
            // The cross-platform `filesystem` collections (timestamps, media, documents,
            // hidden data …) read every file; if they counted as "touched", there would never be untouched
            // files and the report would no longer show any app without a description (ADR 0059).
            let counts = d.desc.app.package != "filesystem";
            if counts {
                touched.insert(e.path.as_str());
            }
            if counts && d.desc.source.kind == SourceKind::Leveldb {
                let dir = extract::leveldb::parent_dir(&e.path);
                for x in extract::leveldb::files_in_dir(image.entries(), dir) {
                    touched.insert(x.path.as_str());
                }
            }
            if counts && d.desc.source.kind == SourceKind::Sqlite {
                for suffix in ["-wal", "-shm", "-journal"] {
                    if let Some(x) = image.entry(&format!("{}{suffix}", e.path)) {
                        touched.insert(x.path.as_str());
                    }
                }
            }
            w.totals.files_matched += 1;
            let mut fres = FileResult {
                path: e.path.clone(),
                rows: 0,
                errors: 0,
                error: None,
                error_samples: Vec::new(),
                variant: None,
                uncovered: None,
                notes: Vec::new(),
            };
            let res = match msg {
                Msg::Done(p) => {
                    let bytes = p.bytes;
                    let r = w.write_file(d, e, p, &mut fres, &mut touched);
                    sched.release(bytes);
                    r
                }
                Msg::Cancelled => return Err(EngineError::Cancelled),
                Msg::Skipped => continue,
                Msg::Panicked(text) => Err(EngineError::Other(text)),
            };
            if let Err(err) = res {
                w.totals.file_errors += 1;
                fres.error = Some(err.to_string());
            }
            dres.rows += fres.rows;
            dres.errors += fres.errors;
            dres.files.push(fres);
        }
        if dres.rows > 0 {
            w.totals.descriptions_hit += 1;
        }
        results.push(dres);
    }
    Ok((results, touched))
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    /// ADR 0085: a `.msg` must have the size of a Compound File to be matched.
    #[test]
    fn msg_text_files_are_not_matched() {
        let yaml = "schema: 1\nid: windows/com.microsoft.Outlook/m\nversion: 1\napp: { package: com.microsoft.Outlook, versions: [] }\nplatform: windows\ncategory: email\nsource: { kind: email, path_glob: \"**/*.{pst,ost,msg}\" }\nfields:\n  s: { from: subject, type: string, nullable: true }\nfixtures: []\nground_truth: []\n";
        let desc = flown6_catalog::parse_yaml(yaml).expect("yaml");
        let d = Loaded {
            desc,
            yaml: yaml.into(),
            sha256: String::new(),
            file: "m.yaml".into(),
        };
        let entries = vec![
            Entry::new("Program Files/Git/msgs/de.msg", 4914),
            Entry::new("Users/a/Desktop/real.msg", 24_576),
            Entry::new("Users/a/Desktop/tiny.msg", 512),
            Entry::new("Users/a/Outlook/a.pst", 1000),
        ];
        let got: Vec<&str> = matched_files(&d, &entries)
            .expect("match")
            .iter()
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(got, ["Users/a/Desktop/real.msg", "Users/a/Outlook/a.pst"]);
    }

    #[test]
    fn media_refs_with_runtime_paths() {
        let entries = vec![
            Entry::new("Dump/data/data/com.x/files/a.m4a", 1),
            Entry::new("Dump/data/media/0/DCIM/b.jpg", 1),
        ];
        let idx = MediaIndex::new(&entries);
        let src = "Dump/data/data/com.x/databases/db";
        let hit = |r: &str| idx.resolve(src, r).map(|(e, _, _)| e.path.clone());
        assert_eq!(
            hit("/data/user/0/com.x/files/a.m4a").as_deref(),
            Some("Dump/data/data/com.x/files/a.m4a")
        );
        assert_eq!(
            hit("/storage/emulated/0/DCIM/b.jpg").as_deref(),
            Some("Dump/data/media/0/DCIM/b.jpg")
        );
        assert_eq!(
            hit("/sdcard/DCIM/b.jpg").as_deref(),
            Some("Dump/data/media/0/DCIM/b.jpg")
        );
        assert_eq!(storage_alias("private/var/x"), None);
        // The same candidates in the same order for the viewer, without the name search.
        let paths = media_ref_paths(src, "/data/user/0/com.x/files/a.m4a");
        assert_eq!(paths[0], "data/user/0/com.x/files/a.m4a");
        assert!(paths.contains(&"Dump/data/data/com.x/files/a.m4a".to_string()));
        for p in &paths {
            if let Some(e) = idx.by_path(p) {
                assert_eq!(Some(e.path.clone()), hit("/data/user/0/com.x/files/a.m4a"));
                break;
            }
        }
        assert!(media_ref_paths(src, "../x").is_empty());
    }

    #[test]
    fn chromeos_bind_mount_alias() {
        let h = "d4e6f8a0b2c4d6e8f0a1b3c5d7e9f1a2b4c6d8e0";
        let mk = |p: String| Entry {
            path: p,
            ..Entry::default()
        };
        let mut entries = vec![
            mk(format!(
                "home/.shadow/{h}/mount/root/android-data/data/data/x/db"
            )),
            mk(format!("home/.shadow/{h}/mount/user/History")),
            mk(format!("home/root/{h}/android-data/data/data/x/db")),
            mk(format!("home/user/{h}/History")),
            mk(format!("home/chronos/u-{h}/History")),
            mk(format!("home/root/{h}/only-here")),
        ];
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(chromeos_bind_alias(
            &format!("home/root/{h}/android-data/data/data/x/db"),
            &entries
        ));
        assert!(chromeos_bind_alias(
            &format!("home/user/{h}/History"),
            &entries
        ));
        assert!(chromeos_bind_alias(
            &format!("home/chronos/u-{h}/History"),
            &entries
        ));
        assert!(!chromeos_bind_alias(
            &format!("home/root/{h}/only-here"),
            &entries
        ));
        assert!(!chromeos_bind_alias(
            &format!("home/.shadow/{h}/mount/user/History"),
            &entries
        ));
        assert!(!chromeos_bind_alias("home/user/short/History", &entries));
    }

    #[test]
    fn macos_firmlink_duplicates() {
        let mut entries: Vec<Entry> = [
            "Users/q/Library/Safari/History.db",
            "System/Volumes/Data/Users/q/Library/Safari/History.db",
            "System/Volumes/Data/only/here",
            "x/System/Volumes/Data/private/var/run/utmpx",
            "x/private/var/run/utmpx",
        ]
        .iter()
        .map(|p| Entry {
            path: (*p).into(),
            ..Entry::default()
        })
        .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(macos_firmlink_alias(
            "System/Volumes/Data/Users/q/Library/Safari/History.db",
            &entries
        ));
        assert!(macos_firmlink_alias(
            "x/System/Volumes/Data/private/var/run/utmpx",
            &entries
        ));
        assert!(!macos_firmlink_alias(
            "System/Volumes/Data/only/here",
            &entries
        ));
        assert!(!macos_firmlink_alias(
            "Users/q/Library/Safari/History.db",
            &entries
        ));
        let mut entries: Vec<Entry> = [
            "P3/data/data/x/db",
            "P3/sbin/.magisk/mirror/data/data/x/db",
            "P3/sbin/.magisk/mirror/data/data/y/db",
        ]
        .iter()
        .map(|p| Entry {
            path: (*p).into(),
            ..Entry::default()
        })
        .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(magisk_mirror_alias(
            "P3/sbin/.magisk/mirror/data/data/x/db",
            &entries
        ));
        assert!(!magisk_mirror_alias(
            "P3/sbin/.magisk/mirror/data/data/y/db",
            &entries
        ));
        assert!(!magisk_mirror_alias("P3/data/data/x/db", &entries));
        let mut entries: Vec<Entry> = ["data/data/x/db", "data/user/0/x/db", "data/user/0/y/db"]
            .iter()
            .map(|p| Entry {
                path: (*p).into(),
                ..Entry::default()
            })
            .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(android_user0_alias("data/user/0/x/db", &entries));
        assert!(!android_user0_alias("data/user/0/y/db", &entries));
        let mut entries: Vec<Entry> = [
            "data/data/x/db",
            "data_mirror/data_ce/null/0/x/db",
            "data/user_de/0/z/db",
            "data_mirror/data_de/null/0/z/db",
        ]
        .iter()
        .map(|p| Entry {
            path: (*p).into(),
            ..Entry::default()
        })
        .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(android_user0_alias(
            "data_mirror/data_ce/null/0/x/db",
            &entries
        ));
        assert!(android_user0_alias(
            "data_mirror/data_de/null/0/z/db",
            &entries
        ));
    }

    #[test]
    fn one_catch_all_per_kind_when_two_platforms() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
        let catalog = Catalog::load(&root).expect("catalog");
        let idx = |id: &str| {
            catalog
                .descriptions
                .iter()
                .position(|d| d.desc.id == id)
                .unwrap_or_else(|| panic!("{id} missing"))
        };
        let detected: BTreeSet<&str> = ["windows", "linux"].into_iter().collect();
        let skip = platform_skips(&catalog, &detected, Some("windows"), false);
        assert!(!skip[idx("windows/filesystem/timestamps")]);
        assert!(skip[idx("linux/filesystem/timestamps")]);
        let skip = platform_skips(&catalog, &detected, Some("linux"), false);
        assert!(skip[idx("windows/filesystem/timestamps")]);
        assert!(!skip[idx("linux/filesystem/timestamps")]);
        // Only one platform: its variant runs.
        let only: BTreeSet<&str> = ["linux"].into_iter().collect();
        let skip = platform_skips(&catalog, &only, Some("linux"), false);
        assert!(!skip[idx("linux/filesystem/timestamps")]);
        assert!(skip[idx("windows/filesystem/timestamps")]);
    }
}

#[cfg(test)]
mod image_identity_tests {
    #[test]
    fn stored_container_hashes_are_taken_over() {
        let e01 = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../flown6-image/tests/data/e01/e01_deflate.E01");
        let h = super::stored_image_hashes(&e01.to_string_lossy()).expect("stored hashes");
        assert_eq!(h["md5"], "6981daacaa6eb9102a62bc34a6353774");
        // Directories and missing paths: nothing.
        assert!(super::stored_image_hashes(env!("CARGO_MANIFEST_DIR")).is_none());
        assert!(super::stored_image_hashes("/does/not/exist.E01").is_none());
    }
}

#[cfg(test)]
mod hash_plan_tests {
    use super::*;

    /// Decisions image-F5 and image-F11: what is hashed, decided from the sizes only.
    #[test]
    fn plan_by_size_allocation_and_volume() {
        let gib = 1u64 << 30;
        // Unknown allocation: everything.
        assert_eq!(hash_plan(5 * gib, None, Some(gib)), HashPlan::Full);
        // Fully sparse from 1 GiB on: not hashed; below it hashed (zeros are quick).
        assert!(matches!(hash_plan(gib, Some(0), None), HashPlan::Skip(_)));
        assert_eq!(hash_plan(gib - 1, Some(0), None), HashPlan::Full);
        // Partly sparse, plausible: everything.
        assert_eq!(hash_plan(4 * gib, Some(gib), Some(8 * gib)), HashPlan::Full);
        // Larger than allocated + volume: only the allocated bytes.
        match hash_plan(4 * gib, Some(gib), Some(gib)) {
            HashPlan::Prefix(n, why) => {
                assert_eq!(n, gib);
                assert!(why.starts_with("implausible size"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        // Exactly allocated + volume is still possible.
        assert_eq!(hash_plan(2 * gib, Some(gib), Some(gib)), HashPlan::Full);
    }
}
