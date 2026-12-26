//! `flowN6 portable`: portable case for handing over (ADR 0032).
//!
//! Builds a package in a new, empty destination folder that works without image, without catalog and
//! without installation. The working case is only read.
//!
//! ```text
//! <destination>/
//!   FLOW-Explore(.exe)        viewer (with WebView2Loader.dll, if present; WebView2/ on request)
//!   portable.txt             portable mode: settings in flown6-data/ next to it
//!   flown6-defaults.json     defaults (language, design …), if present next to the program
//!   start-case.txt           case the viewer opens at startup (relative path)
//!   README.txt, LICENSE, THIRD_PARTY_LICENSES
//!   SHA256SUMS.txt           SHA-256 of every file of the package (`sha256sum -c SHA256SUMS.txt`)
//!   <case>/
//!     case.db                byte-identical copy of the case file
//!     run.json               run report, if present
//!     case.media.zip         media as one uncompressed ZIP (`<aa>/<sha>`, ADR 0036), plus
//!     case.media.idx         the index for the viewer; with `media_zip: false` instead
//!                            case.media/<aa>/<sha>. Source is the media store (folder or ZIP),
//!                            missing ones from the image; every medium re-hashed
//!     case.notes.db          sidecar (tags, notes, reports, lists), if requested
//!     case.hashset.txt       SHA-256 of the blocked media, so the viewer keeps blocking them
//! ```
//!
//! Blocked media (hash set, list with effect "Block", ADR 0019) are never copied, even
//! if they are in the media store of the working case.

use crate::ViewError;
use crate::state::load_hashsets;
use flown6_case::fall::{self, Fall};
use flown6_case::media_zip::{Added, MediaZipWriter};
use flown6_engine::media_store::{self, ExtractOptions};
use flown6_image::ImageSource;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// File next to the viewer that names the case opened at startup.
pub const START_CASE_FILE: &str = "start-case.txt";
pub const MANIFEST_FILE: &str = "SHA256SUMS.txt";
/// At most this many SHA-256 per list in the report; the counters are always complete.
const REPORT_SAMPLE: usize = 100;

pub const PORTABLE_TXT: &str = "This file switches FLOW to portable mode.

As long as it is next to the programs, FLOW stores settings, the list of recently opened
cases and the data of the display window in the folder flown6-data/ next to the program –
nothing in the user profile. Delete it to use the user profile instead.

Cases (case.db, media, notes) are always in the case folder chosen when creating them.
";

/// Image per exhibit (identifier) of a case with exhibits.
pub type Images<'a> = BTreeMap<String, &'a dyn ImageSource>;

/// Where the viewer for the package comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ViewerSource {
    /// Next to the running program (portable app); if it is missing there, the package is created
    /// without a viewer and the report says so.
    #[default]
    Auto,
    /// From this folder; if it is missing there, that is an error.
    Dir(PathBuf),
    /// Package without a viewer (only the case folder with all media).
    None,
}

#[derive(Debug, Clone)]
pub struct PortableOptions {
    /// Size limit per media file; `None` = all media.
    pub max_media_bytes: Option<u64>,
    /// Include the sidecar (tags, notes, reports, lists with their hits).
    pub include_notes: bool,
    /// With the sidecar, also include the entries of the imported lists (hash and term lists) and
    /// the path of their source file. Without them lists and hits stay visible, but a new
    /// match is not possible for the recipient.
    pub include_list_entries: bool,
    pub viewer: ViewerSource,
    /// Also copy the fixed WebView2 runtime (`WebView2/` next to the viewer), if present.
    pub webview2: bool,
    /// Media store of the working case (default: `case.media/` next to the case file).
    pub store: Option<PathBuf>,
    /// Media in the package as one uncompressed ZIP file `case.media.zip` instead of a folder with
    /// one file per medium (ADR 0036): much faster to copy and move.
    pub media_zip: bool,
    /// Sidecar (default: `case.notes.db` next to the case file).
    pub notes: Option<PathBuf>,
    /// Additional hash set; `<case>.hashset.txt` is always taken into account if present.
    pub hashset: Option<PathBuf>,
    /// Catalog for embedded media from the image (blob in a DB).
    pub catalog_root: Option<PathBuf>,
    /// Detail map (`.pmtiles`, ADR 0070): the tiles around the locations of the case go into the
    /// package as `map.pmtiles` next to the case. `None` = no map.
    pub map: Option<PathBuf>,
    /// Size limit of that map extract in bytes.
    pub map_budget: u64,
}

/// Default size limit of the map extract in a portable case.
pub const MAP_BUDGET: u64 = 500 * 1024 * 1024;

impl Default for PortableOptions {
    fn default() -> Self {
        PortableOptions {
            max_media_bytes: None,
            include_notes: true,
            include_list_entries: true,
            viewer: ViewerSource::Auto,
            webview2: false,
            store: None,
            media_zip: true,
            notes: None,
            hashset: None,
            catalog_root: None,
            map: None,
            map_budget: MAP_BUDGET,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableMedia {
    /// Media in the case file.
    pub total: u64,
    /// Present in the package (`from_store + from_image`).
    pub included: u64,
    pub from_store: u64,
    pub from_image: u64,
    pub bytes: u64,
    pub too_large: u64,
    pub missing: u64,
    pub blocked: u64,
    /// File in the media store of the working case whose SHA-256 does not match its name (not taken over).
    pub damaged: u64,
    /// Examples (at most 100 SHA-256 per list).
    pub too_large_sample: Vec<String>,
    pub missing_sample: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableReport {
    pub out: PathBuf,
    /// Case file in the package.
    pub case_db: PathBuf,
    pub case_sha256: String,
    pub media: PortableMedia,
    pub image_used: bool,
    pub notes_included: bool,
    /// `false`: sidecar without the entries of the imported lists (or no sidecar at all).
    pub list_entries_included: bool,
    /// Program file of the viewer in the package (file name), `None` without a viewer.
    pub viewer: Option<String>,
    pub webview2_included: bool,
    /// Media in the package as a ZIP (`case.media.zip`, ADR 0036).
    pub media_zip: bool,
    pub manifest: PathBuf,
    pub files: u64,
    pub bytes: u64,
    pub warnings: Vec<String>,
    /// Map extract in the package (ADR 0070), if a detail map was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map: Option<PortableMap>,
    /// Case with exhibits (ADR 0033); `None` for a single case file. Then `case_db` names
    /// the `fall.json` in the package and `case_sha256` is empty; the case files are listed here per exhibit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fall: Option<PortableFall>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableMap {
    /// File in the package.
    pub file: String,
    pub tiles: u64,
    pub bytes: u64,
    /// Highest zoom level included (the world overview up to 5 always).
    pub max_zoom: u8,
    /// Areas with locations the extract covers.
    pub areas: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableFall {
    pub name: String,
    pub reference: Option<String>,
    pub exhibits: Vec<PortableExhibit>,
    /// `true`: case index taken over from the working case; `false`: rebuilt in the package.
    pub index_copied: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableExhibit {
    pub id: String,
    pub name: String,
    /// Case file in the package.
    pub case_db: PathBuf,
    pub case_sha256: String,
    pub media: PortableMedia,
    pub image_used: bool,
}

/// Key figures of an exhibit for the UI.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExhibitInfo {
    pub id: String,
    pub name: String,
    pub media_total: u64,
    pub media_bytes: u64,
    pub media_in_store: u64,
    /// Image according to `fall.json`.
    pub image: Option<String>,
    pub image_exists: bool,
}

/// Key figures for the UI before a package is built.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableInfo {
    pub media_total: u64,
    pub media_bytes: u64,
    /// Media already in the media store of the working case.
    pub media_in_store: u64,
    pub notes: bool,
    /// Image according to `run.json`, if named there.
    pub image: Option<String>,
    pub image_exists: bool,
    pub viewer: Option<String>,
    pub webview2: bool,
    /// Name of a case with exhibits (ADR 0033); the media are then listed per exhibit in
    /// `exhibits` and summed up in `media_*`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fall: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exhibits: Vec<ExhibitInfo>,
}

fn input(m: impl Into<String>) -> ViewError {
    ViewError::Input(m.into())
}

fn cancelled(cancel: Option<&AtomicBool>) -> Result<(), ViewError> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(input(media_store::CANCELLED));
    }
    Ok(())
}

/// Program file of the viewer in `dir`: names from the ZIP and from `cargo build`, with and without `.exe`
/// (a Windows package can also be assembled under Linux).
pub fn find_viewer(dir: &Path) -> Option<PathBuf> {
    let own = std::env::consts::EXE_SUFFIX;
    let suffixes: &[&str] = if own.is_empty() {
        &["", ".exe"]
    } else {
        &[".exe", ""]
    };
    suffixes
        .iter()
        .flat_map(|s| ["FLOW-Explore", "flow-explore"].map(|stem| dir.join(format!("{stem}{s}"))))
        .find(|p| p.is_file())
}

fn own_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
}

fn resolve_viewer(src: &ViewerSource) -> Result<Option<PathBuf>, ViewError> {
    match src {
        ViewerSource::None => Ok(None),
        ViewerSource::Auto => Ok(own_dir().and_then(|d| find_viewer(&d))),
        ViewerSource::Dir(d) => find_viewer(d).map(Some).ok_or_else(|| {
            input(format!(
                "FLOW Explore not found in {} (FLOW-Explore[.exe] or flow-explore[.exe])",
                d.display()
            ))
        }),
    }
}

/// Image of a case according to its run report (`run.json` next to `case.db`, `<name>.run.json`
/// next to other case files; a report of another case file in the same folder does not count).
pub fn image_of_run_report(case: &Path) -> Option<String> {
    let report = flown6_case::store::run_report_of(case)?;
    let text = std::fs::read(&report.path).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&text).ok()?;
    let i = &v["image"];
    i["path"]
        .as_str()
        .or_else(|| i["label"].as_str())
        .or_else(|| i.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Media of a case file: count, bytes, of which in the media store.
fn media_counts(case: &Path) -> Result<(u64, u64, u64), ViewError> {
    let conn = flown6_case::open_read_only(case)?;
    let (total, bytes): (i64, i64) = conn.query_row(
        "SELECT count(*), coalesce(sum(max(size, 0)), 0) FROM media",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let store = flown6_case::store::MediaStore::for_case(case);
    let mut in_store = 0u64;
    if store.available() {
        let mut s = conn.prepare("SELECT sha256 FROM media")?;
        for sha in s.query_map([], |r| r.get::<_, String>(0))? {
            if store.contains(&sha?) {
                in_store += 1;
            }
        }
    }
    Ok((total.max(0) as u64, bytes.max(0) as u64, in_store))
}

fn exists(p: &str) -> bool {
    crate::launcher::user_path(p).exists()
}

/// Key figures of a case file or of a case with exhibits (folder or `fall.json`).
pub fn info(case: &Path, viewer: &ViewerSource) -> Result<PortableInfo, ViewError> {
    let viewer = resolve_viewer(viewer).ok().flatten();
    let mut i = PortableInfo {
        webview2: viewer
            .as_deref()
            .and_then(Path::parent)
            .is_some_and(|d| d.join("WebView2").is_dir()),
        viewer: viewer.map(|p| p.display().to_string()),
        ..Default::default()
    };
    if fall::is_fall(case) {
        let f = Fall::open(case)?;
        for e in &f.manifest.exhibits {
            let c = f.case_path(e);
            let (total, bytes, in_store) = media_counts(&c)?;
            let image = f.image_path(e).map(|p| p.display().to_string());
            i.media_total += total;
            i.media_bytes += bytes;
            i.media_in_store += in_store;
            i.exhibits.push(ExhibitInfo {
                id: e.id.clone(),
                name: e.name.clone(),
                media_total: total,
                media_bytes: bytes,
                media_in_store: in_store,
                image_exists: image.as_deref().is_some_and(exists),
                image,
            });
        }
        i.notes = f.notes_path().is_file();
        i.fall = Some(f.manifest.name);
        return Ok(i);
    }
    let (total, bytes, in_store) = media_counts(case)?;
    let image = image_of_run_report(case);
    i.media_total = total;
    i.media_bytes = bytes;
    i.media_in_store = in_store;
    i.notes = flown6_case::store::default_notes(case).is_file();
    i.image_exists = image.as_deref().is_some_and(exists);
    i.image = image;
    Ok(i)
}

/// Error writing the media ZIP; near 4 GB probably a drive with FAT32.
fn zip_error(e: std::io::Error, pos: u64) -> ViewError {
    if e.kind() == std::io::ErrorKind::Interrupted {
        return input(media_store::CANCELLED);
    }
    if pos + (64 << 20) >= flown6_case::media_zip::FOUR_GB
        && pos < flown6_case::media_zip::FOUR_GB + (64 << 20)
    {
        return input(format!(
            "The media ZIP cannot be written beyond 4 GB ({e}). The destination drive is \
             probably formatted with FAT32: choose a drive with exFAT or NTFS, or hand over the \
             media as a folder."
        ));
    }
    ViewError::Io(e)
}

/// Copies `src` to `dst` and returns size and SHA-256 of the written data.
fn copy_hashed(
    src: &Path,
    dst: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String), ViewError> {
    copy_reader_hashed(&mut std::fs::File::open(src)?, dst, cancel)
}

/// Like [`copy_hashed`], from a reader (e.g. a medium in the ZIP).
fn copy_reader_hashed(
    input_file: &mut impl Read,
    dst: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String), ViewError> {
    let mut out = std::fs::File::create(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        cancelled(cancel)?;
        let got = input_file.read(&mut buf)?;
        if got == 0 {
            break;
        }
        hasher.update(&buf[..got]);
        out.write_all(&buf[..got])?;
        n += got as u64;
    }
    out.sync_all()?;
    Ok((n, flown6_catalog::hex(&hasher.finalize())))
}

/// Compares the SHA-256 of the copied case file with the one its run recorded in `run.json`
/// (`case.sha256`). A difference means the case file was changed after the run (or `run.json`
/// belongs to another run): the package is still built, the report says so.
fn check_case_against_run(case: &Path, copied_sha256: &str, warnings: &mut Vec<String>) {
    let Some(recorded) = flown6_case::store::recorded_sha256_for(case, copied_sha256) else {
        return;
    };
    if !recorded.eq_ignore_ascii_case(copied_sha256) {
        let case = case.display();
        warnings.push(format!(
            "The case file {case} does not match the SHA-256 recorded by its run in run.json ({recorded}); the copy has {copied_sha256}. It was changed after the run."
        ));
    }
}

/// The run report to copy with the case file `case` (SHA-256 `case_sha256`): its own report
/// ([`flown6_case::store::run_report_of`]); a legacy folder-wide `run.json` only if it also records
/// this hash. A run report in the folder that belongs to another case file is never copied (it
/// would then describe another image and run in the package): a warning says so.
fn own_run_report(case: &Path, case_sha256: &str, warnings: &mut Vec<String>) -> Option<PathBuf> {
    if let Some(r) = flown6_case::store::run_report_of(case)
        && r.belongs_to(case_sha256)
    {
        return Some(r.path);
    }
    for (p, _) in flown6_case::store::run_report_candidates(case) {
        if p.is_file() {
            warnings.push(format!(
                "The run report {} belongs to another case file than {}; it was not copied. The package has no run report for this case file.",
                p.display(),
                case.display()
            ));
        }
    }
    None
}

/// Files of the package with SHA-256, relative to the destination folder (`/` as separator).
#[derive(Default)]
struct Manifest {
    files: BTreeMap<String, String>,
    bytes: u64,
}

impl Manifest {
    fn add(&mut self, rel: &str, size: u64, sha: String) {
        self.files.insert(rel.replace('\\', "/"), sha);
        self.bytes += size;
    }

    fn copy(
        &mut self,
        src: &Path,
        root: &Path,
        rel: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<String, ViewError> {
        let dst = root.join(rel);
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p)?;
        }
        let (n, sha) = copy_hashed(src, &dst, cancel)?;
        // Executable stays executable (Unix).
        if let Ok(md) = std::fs::metadata(src) {
            let _ = std::fs::set_permissions(&dst, md.permissions());
        }
        self.add(rel, n, sha.clone());
        Ok(sha)
    }

    fn write_text(&mut self, root: &Path, rel: &str, text: &str) -> Result<(), ViewError> {
        std::fs::write(root.join(rel), text)?;
        self.add(
            rel,
            text.len() as u64,
            flown6_catalog::sha256_hex(text.as_bytes()),
        );
        Ok(())
    }

    /// Hashes the files under `src` in place (`rel` = their path in the package). Without
    /// SQLite side files and partially written files.
    fn hash_tree(
        &mut self,
        src: &Path,
        rel: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), ViewError> {
        let mut entries: Vec<_> = std::fs::read_dir(src)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            cancelled(cancel)?;
            let name = e.file_name().to_string_lossy().into_owned();
            let child = format!("{rel}/{name}");
            let ty = e.file_type()?;
            if ty.is_dir() {
                self.hash_tree(&e.path(), &child, cancel)?;
            } else if ty.is_file()
                && !name.starts_with('.')
                && !["-wal", "-shm", "-journal", ".partial", ".tmp", ".lock"]
                    .iter()
                    .any(|s| name.ends_with(s))
            {
                if self.files.contains_key(&child) {
                    // Already known (e.g. hashed while packing the media).
                    continue;
                }
                let p = e.path();
                self.add(
                    &child,
                    std::fs::metadata(&p)?.len(),
                    flown6_case::file_sha256(&p)?,
                );
            }
        }
        Ok(())
    }

    fn copy_tree(
        &mut self,
        src: &Path,
        root: &Path,
        rel: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), ViewError> {
        let mut entries: Vec<_> = std::fs::read_dir(src)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let child = format!("{rel}/{}", e.file_name().to_string_lossy());
            // Do not follow links: only real folders and files.
            let ty = e.file_type()?;
            if ty.is_dir() {
                self.copy_tree(&e.path(), root, &child, cancel)?;
            } else if ty.is_file() {
                self.copy(&e.path(), root, &child, cancel)?;
            }
        }
        Ok(())
    }
}

/// Copy the sidecar consistently, even if a viewer has it open right now (WAL).
fn copy_notes(src: &Path, dst: &Path) -> Result<(), ViewError> {
    let c = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.execute("VACUUM INTO ?1", [dst.to_string_lossy().as_ref()])?;
    Ok(())
}

/// Removes the entries of the imported lists and the path of their source file in the copy of
/// the sidecar; lists, counters and hits stay. The file is then rewritten so that the
/// entries do not remain in free pages either. The activity log is append-only
/// and stays unchanged: name, kind and path of the source file of a list remain there.
fn strip_list_entries(notes: &Path) -> Result<(), ViewError> {
    let c = Connection::open(notes)?;
    // No WAL: otherwise the deleted rows would remain in a side file until the checkpoint.
    c.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))?;
    c.execute_batch("PRAGMA secure_delete = ON;")?;
    let has = |t: &str| {
        c.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [t],
            |_| Ok(()),
        )
        .is_ok()
    };
    if has("list_entries") {
        c.execute("DELETE FROM list_entries", [])?;
    }
    if has("lists") {
        c.execute("UPDATE lists SET source = NULL", [])?;
    }
    c.execute_batch("VACUUM;")?;
    Ok(())
}

/// Files hit by a list with effect "Block" (ADR 0019).
fn list_blocked(notes: &Path) -> Result<HashSet<String>, ViewError> {
    if !notes.is_file() {
        return Ok(HashSet::new());
    }
    let c = Connection::open_with_flags(
        notes,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let has = |t: &str| {
        c.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [t],
            |_| Ok(()),
        )
        .is_ok()
    };
    if !has("lists") || !has("list_file_hits") {
        return Ok(HashSet::new());
    }
    let mut s = c.prepare(
        "SELECT DISTINCT h.sha256 FROM list_file_hits h JOIN lists l ON l.id = h.list_id WHERE l.policy = 'block'",
    )?;
    let set = s
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    Ok(set)
}

/// Folder name in the package without characters that do not work under Windows, and without names
/// the package itself uses.
fn clean_folder_name(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_end_matches('.').to_string();
    let reserved = ["webview2", "flown6-data", "licenses"];
    if clean.is_empty() || clean == "." || clean == ".." {
        "Fall".into()
    } else if reserved.contains(&clean.to_ascii_lowercase().as_str()) {
        format!("Fall-{clean}")
    } else {
        clean
    }
}

fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Like [`canon`], for a destination folder that may not exist yet.
fn canon_target(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    // Not there yet (a new destination folder): the deepest existing folder canonical plus the
    // rest, so it compares with canonical paths (macOS `/var` → `/private/var`, Windows `\\?\`).
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut rest = Vec::new();
    let mut cur = abs.as_path();
    while let Some(parent) = cur.parent() {
        let Some(name) = cur.file_name() else {
            return abs.clone();
        };
        rest.push(name.to_os_string());
        if let Ok(mut c) = parent.canonicalize() {
            c.extend(rest.iter().rev());
            return c;
        }
        cur = parent;
    }
    abs.clone()
}

/// Name of the case folder in the package: the folder of the case file.
fn case_folder_name(case: &Path) -> String {
    let raw = canon(case)
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    clean_folder_name(&raw)
}

/// Name of the case folder in the package for a case with exhibits: the case folder.
fn fall_folder_name(f: &Fall) -> String {
    let raw = canon(&f.dir)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| f.manifest.name.clone());
    clean_folder_name(&raw)
}

fn liesmich(
    viewer: Option<&str>,
    folder: &str,
    start: &str,
    contents: &str,
    r: &PortableReport,
) -> String {
    let mut t = String::from("FLOW – portable case\n====================\n\n");
    match viewer {
        Some(v) => t.push_str(&format!(
            "Start: double-click {v}. The case in the folder \"{folder}\" opens by itself.\n\
             No installation, no administrator rights, no network. The image the case was\n\
             created from is not needed.\n\n\
             Requirement on Windows: Microsoft Edge WebView2 Runtime. It is preinstalled on\n\
             Windows 10 (current) and Windows 11. If it is missing, install the runtime or unpack\n\
             the \"Fixed Version\" from Microsoft into a folder WebView2/ next to the program.\n\n"
        )),
        None => t.push_str(&format!(
            "This package contains no viewer. Open the case with FLOW Explore:\n  {start}\n\
             The image the case was created from is not needed.\n\n"
        )),
    }
    let m = &r.media;
    t.push_str("Contents\n");
    t.push_str(contents);
    t.push_str(&format!(
        "  Media: {} of {} in the package ({} bytes)\n",
        m.included, m.total, m.bytes
    ));
    if m.from_store > 0 {
        t.push_str(&format!("    {} from the media store\n", m.from_store));
    }
    if m.from_image > 0 {
        t.push_str(&format!("    {} fetched from the image\n", m.from_image));
    }
    if m.too_large > 0 {
        t.push_str(&format!(
            "    {} above the chosen size limit: thumbnail, hash and path only\n",
            m.too_large
        ));
    }
    if m.missing > 0 {
        t.push_str(&format!(
            "    {} not available (found neither in the media store nor in the image): thumbnail, hash and path only\n",
            m.missing
        ));
    }
    if m.blocked > 0 {
        t.push_str(&format!(
            "    {} blocked (hash set or list with effect \"Block\"): not included, not shown in the viewer\n",
            m.blocked
        ));
    }
    t.push_str(if r.notes_included && !r.list_entries_included {
        "  Tags, notes, reports and lists of the review are included, the lists with their\n  hits but without their entries: a new match is not possible here.\n"
    } else if r.notes_included {
        "  Tags, notes, reports and lists of the review are included.\n"
    } else {
        "  Tags, notes, reports and lists of the review are not included.\n"
    });
    if r.media_zip {
        t.push_str(
            "  The media are stored uncompressed in case.media.zip (entries <aa>/<SHA-256>); any\n  ZIP program can unpack them. case.media.idx is the index the viewer uses to find them\n  directly in the ZIP.\n",
        );
    }
    t.push_str(&format!(
        "\nWithout the image, the viewer only lacks the raw data in the source panel.\n\n\
         Integrity: {MANIFEST_FILE} lists the SHA-256 of every file of this package\n\
         (check e.g. with `sha256sum -c {MANIFEST_FILE}`, on Windows with\n\
         `flowN6 portable --verify <this folder>`). The viewer never writes to the case file;\n\
         your own tags and notes go into the sidecar (*.notes.db), settings into flown6-data/ –\n\
         so these files change while you work. The folder must be writable for that.\n\n\
         Licence: code AGPL-3.0-or-later (LICENSE), third-party components see THIRD_PARTY_LICENSES.\n"
    ));
    t
}

impl PortableMedia {
    fn add(&mut self, o: &PortableMedia) {
        self.total += o.total;
        self.included += o.included;
        self.from_store += o.from_store;
        self.from_image += o.from_image;
        self.bytes += o.bytes;
        self.too_large += o.too_large;
        self.missing += o.missing;
        self.blocked += o.blocked;
        self.damaged += o.damaged;
        for (dst, src) in [
            (&mut self.too_large_sample, &o.too_large_sample),
            (&mut self.missing_sample, &o.missing_sample),
        ] {
            let room = REPORT_SAMPLE.saturating_sub(dst.len());
            dst.extend(src.iter().take(room).cloned());
        }
    }
}

/// Checks the destination folder (new or empty, not in a media store) and creates it. Returns whether
/// it already existed.
fn prepare_out(out_dir: &Path, stores: &[PathBuf]) -> Result<bool, ViewError> {
    let existed = out_dir.exists();
    if existed {
        if !out_dir.is_dir() {
            return Err(input(format!(
                "The destination is not a folder: {}",
                out_dir.display()
            )));
        }
        if std::fs::read_dir(out_dir)?.next().is_some() {
            return Err(input(format!(
                "The destination folder is not empty: {} – please choose a new or empty folder.",
                out_dir.display()
            )));
        }
        if stores
            .iter()
            .any(|s| canon_target(out_dir).starts_with(canon(s)))
        {
            return Err(input(
                "The destination folder is inside the media store of the case; please choose a different folder.",
            ));
        }
    }
    std::fs::create_dir_all(out_dir)?;
    Ok(existed)
}

/// Leave nothing half-done behind; the folder was empty or is from here.
fn clean_out(out_dir: &Path, existed: bool) {
    if existed {
        if let Ok(rd) = std::fs::read_dir(out_dir) {
            for e in rd.flatten() {
                let p = e.path();
                let _ = if p.is_dir() {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
            }
        }
    } else {
        let _ = std::fs::remove_dir_all(out_dir);
    }
}

/// Builds the portable case in `out_dir` (must not exist or must be empty). `case` is a
/// case file or a case with exhibits (folder or `fall.json`, ADR 0033); for a case
/// `image` applies to no exhibit, see [`export_portable_fall`]. `image` fills in media that are not
/// in the media store of the working case.
pub fn export_portable(
    case: &Path,
    out_dir: &Path,
    image: Option<&dyn ImageSource>,
    opts: &PortableOptions,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<PortableReport, ViewError> {
    if fall::is_fall(case) {
        if image.is_some() {
            return Err(input(
                "In a case with exhibits, each exhibit has its own image.",
            ));
        }
        return export_portable_fall(case, out_dir, &Images::new(), opts, cancel, progress);
    }
    if !case.is_file() {
        return Err(input(format!("Case file not found: {}", case.display())));
    }
    // Before any writing: valid case file, viewer present, destination empty.
    drop(flown6_case::open_read_only(case)?);
    let viewer_src = resolve_viewer(&opts.viewer)?;
    let src_store = opts
        .store
        .clone()
        .unwrap_or_else(|| flown6_case::store::default_store(case));
    let existed = prepare_out(out_dir, std::slice::from_ref(&src_store))?;
    let result = build(
        case,
        out_dir,
        image,
        opts,
        viewer_src.as_deref(),
        &src_store,
        cancel,
        progress,
    );
    if result.is_err() {
        clean_out(out_dir, existed);
    }
    result
}

/// Like [`export_portable`] for a case with exhibits (ADR 0033): all exhibits with their
/// media, case index and sidecar of the case. `images` names, per exhibit (identifier), the image for
/// media that are not in the media store.
pub fn export_portable_fall(
    fall_path: &Path,
    out_dir: &Path,
    images: &Images,
    opts: &PortableOptions,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<PortableReport, ViewError> {
    let f = Fall::open(fall_path)?;
    if f.manifest.exhibits.is_empty() {
        return Err(input(format!(
            "The case “{}” has no exhibits yet",
            f.manifest.name
        )));
    }
    for e in &f.manifest.exhibits {
        // The identifier becomes a folder name in the package: a `fall.json` from someone else must not
        // use it to write outside the destination folder (`../…`).
        fall::check_exhibit_id(&e.id)?;
        let case = f.case_path(e);
        if !case.is_file() {
            return Err(input(format!(
                "Exhibit {} ({}): case file not found: {}",
                e.id,
                e.name,
                case.display()
            )));
        }
        drop(flown6_case::open_read_only(&case)?);
    }
    if canon_target(out_dir).starts_with(canon(&f.dir)) {
        return Err(input(
            "The destination folder is inside the case folder; please choose a different folder.",
        ));
    }
    let viewer_src = resolve_viewer(&opts.viewer)?;
    let stores: Vec<PathBuf> = f
        .manifest
        .exhibits
        .iter()
        .map(|e| flown6_case::store::default_store(&f.case_path(e)))
        .collect();
    let existed = prepare_out(out_dir, &stores)?;
    let result = build_fall(
        &f,
        out_dir,
        images,
        opts,
        viewer_src.as_deref(),
        cancel,
        progress,
    );
    if result.is_err() {
        clean_out(out_dir, existed);
    }
    result
}

/// SHA-256 and size per medium of a case file.
type MediaRows = Vec<(String, i64)>;

/// Blocked media of a case file: hash set (SHA-256 or MD5) and lists with effect "Block".
fn blocked_rows(
    case: &Path,
    hashset: &HashSet<String>,
    by_list: &HashSet<String>,
) -> Result<(MediaRows, HashSet<String>), ViewError> {
    let conn = flown6_case::open_read_only(case)?;
    let rows: Vec<(String, String, i64)> = {
        let mut s =
            conn.prepare("SELECT sha256, coalesce(md5, ''), size FROM media ORDER BY sha256")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?
    };
    drop(conn);
    let blocked: HashSet<String> = rows
        .iter()
        .filter(|(sha, md5, _)| {
            hashset.contains(sha)
                || (!md5.is_empty() && hashset.contains(md5))
                || by_list.contains(sha)
        })
        .map(|(sha, _, _)| sha.clone())
        .collect();
    Ok((
        rows.into_iter().map(|(sha, _, size)| (sha, size)).collect(),
        blocked,
    ))
}

/// Media of a case file into the package: from the media store of the working case (every file
/// re-hashed), what is missing from the image (like `flowN6 extract`), blocked ones never. `new_case` is the
/// case file in the package, `rel_dir` its folder relative to the package.
#[allow(clippy::too_many_arguments)]
fn copy_media(
    case: &Path,
    src_store: &Path,
    new_case: &Path,
    out_dir: &Path,
    rel_dir: &str,
    image: Option<&dyn ImageSource>,
    hashset: &HashSet<String>,
    by_list: &HashSet<String>,
    opts: &PortableOptions,
    man: &mut Manifest,
    warnings: &mut Vec<String>,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<(PortableMedia, HashSet<String>), ViewError> {
    let (rows, blocked) = blocked_rows(case, hashset, by_list)?;
    let new_store = flown6_case::store::default_store(new_case);
    let store_rel = new_store
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "case.media".into());
    let max = opts.max_media_bytes.unwrap_or(u64::MAX);
    let mut media = PortableMedia {
        total: rows.len() as u64,
        blocked: blocked.len() as u64,
        ..Default::default()
    };
    // Source: folder or ZIP of the working case (ADR 0036); destination: ZIP or folder in the package.
    let src = flown6_case::store::MediaStore::new(src_store);
    let mut zip = if opts.media_zip {
        if let Some(p) = new_store.parent() {
            std::fs::create_dir_all(p)?;
        }
        Some(MediaZipWriter::create(&new_store)?)
    } else {
        None
    };
    let mut pending: Vec<&str> = vec![];
    let mut last = std::time::Instant::now();
    progress(&format!("Collecting {} media files …", rows.len()));
    for (i, (sha, size)) in rows.iter().enumerate() {
        cancelled(cancel)?;
        if last.elapsed().as_secs() >= 5 {
            last = std::time::Instant::now();
            progress(&format!(
                "Media: {i} of {} checked, {} copied",
                rows.len(),
                media.from_store
            ));
        }
        // `sha` names the copies: only a real hash, never a path from a crafted case file.
        if blocked.contains(sha) || !crate::media::valid_sha(sha) {
            continue;
        }
        if u64::try_from(*size).unwrap_or(u64::MAX) > max {
            media.too_large += 1;
            if media.too_large_sample.len() < REPORT_SAMPLE {
                media.too_large_sample.push(sha.clone());
            }
            continue;
        }
        let Some(loc) = src.locate(sha) else {
            pending.push(sha);
            continue;
        };
        let ok = if let Some(w) = zip.as_mut() {
            let pos = w.position();
            match w.add(&loc, sha, cancel).map_err(|e| zip_error(e, pos))? {
                Added::Added(n) => {
                    media.bytes += n;
                    true
                }
                Added::Duplicate => true,
                Added::Mismatch => false,
            }
        } else {
            let rel = format!("{rel_dir}/{store_rel}/{}/{sha}", &sha[..2]);
            let dst = out_dir.join(&rel);
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p)?;
            }
            let (n, got) = copy_reader_hashed(&mut loc.open()?, &dst, cancel)?;
            if got == *sha {
                man.add(&rel, n, got);
                media.bytes += n;
                true
            } else {
                std::fs::remove_file(&dst)?;
                false
            }
        };
        if ok {
            media.from_store += 1;
        } else {
            media.damaged += 1;
            warnings.push(format!(
                "A media item in the media store does not match its SHA-256 and was not included: {} ({sha})",
                loc.file.display()
            ));
            pending.push(sha);
        }
    }

    // What is missing comes from the image (like `flowN6 extract`, without the blocked ones); for the ZIP via an
    // intermediate folder from which each file is deleted again right after adding it.
    let mut missing: Vec<&str> = pending.clone();
    if let Some(image) = image.filter(|_| !pending.is_empty()) {
        progress(&format!(
            "Reading {} media files from the image …",
            pending.len()
        ));
        // For the ZIP the media already taken over are not in the intermediate folder: skip them.
        let skip: HashSet<String> = if zip.is_some() {
            let want: HashSet<&str> = pending.iter().copied().collect();
            rows.iter()
                .map(|(sha, _)| sha)
                .filter(|sha| !want.contains(sha.as_str()))
                .cloned()
                .chain(blocked.iter().cloned())
                .collect()
        } else {
            HashSet::new()
        };
        let s = media_store::extract_media_with(
            new_case,
            image,
            &new_store,
            &ExtractOptions {
                max_size: max,
                catalog_root: opts.catalog_root.as_deref(),
                skip: Some(if zip.is_some() { &skip } else { &blocked }),
                cancel,
            },
            progress,
        )
        .map_err(|e| {
            if e == media_store::CANCELLED {
                input(e)
            } else {
                ViewError::Other(e)
            }
        })?;
        media.from_image = s.copied;
        if zip.is_none() {
            media.bytes += s.bytes;
        }
        missing.clear();
        for sha in pending {
            match flown6_case::store::media_path(&new_store, sha).filter(|p| p.is_file()) {
                Some(p) => {
                    let n = std::fs::metadata(&p)?.len();
                    if let Some(w) = zip.as_mut() {
                        let pos = w.position();
                        // Re-hashed once more while adding.
                        match w.add_file(&p, sha, cancel).map_err(|e| zip_error(e, pos))? {
                            Added::Added(n) => media.bytes += n,
                            Added::Duplicate => {}
                            Added::Mismatch => {
                                return Err(ViewError::Other(format!(
                                    "A media item read from the image does not match its SHA-256: {sha}"
                                )));
                            }
                        }
                        std::fs::remove_file(&p)?;
                    } else {
                        // Re-hashed while writing: the name is the SHA-256.
                        man.add(
                            &format!("{rel_dir}/{store_rel}/{}/{sha}", &sha[..2]),
                            n,
                            sha.to_string(),
                        );
                    }
                }
                None => missing.push(sha),
            }
        }
        if zip.is_some() && new_store.is_dir() {
            std::fs::remove_dir_all(&new_store)?;
        }
    } else if image.is_none() && !pending.is_empty() {
        warnings.push(format!(
            "{} media files are not in the media store of the case; without the image they are missing from the package.",
            pending.len()
        ));
    }
    if let Some(w) = zip {
        if w.is_empty() {
            w.discard()?;
        } else {
            progress("Finishing the media ZIP …");
            let pos = w.position();
            let z = w.finish().map_err(|e| zip_error(e, pos))?;
            man.add(
                &format!("{rel_dir}/{store_rel}.zip"),
                z.zip_bytes,
                z.zip_sha256,
            );
            man.add(
                &format!("{rel_dir}/{store_rel}.idx"),
                z.index_bytes,
                z.index_sha256,
            );
        }
    }
    media.missing = missing.len() as u64;
    media.missing_sample = missing
        .iter()
        .take(REPORT_SAMPLE)
        .map(|s| (*s).to_string())
        .collect();
    media.included = media.from_store + media.from_image;
    Ok((media, blocked))
}

/// Blocked media stay blocked for the recipient too (thumbnails are in the case file).
fn write_hashset(
    man: &mut Manifest,
    out_dir: &Path,
    rel: &str,
    blocked: &HashSet<String>,
) -> Result<(), ViewError> {
    if blocked.is_empty() {
        return Ok(());
    }
    let mut list: Vec<&String> = blocked.iter().collect();
    list.sort();
    let mut text =
        String::from("# Blocked media of this case (SHA-256); FLOW Explore does not show them.\n");
    for h in list {
        text.push_str(h);
        text.push('\n');
    }
    man.write_text(out_dir, rel, &text)
}

/// Sidecar consistently into the package, on request without the entries of the imported lists.
fn add_notes(
    man: &mut Manifest,
    out_dir: &Path,
    src: &Path,
    rel: &str,
    opts: &PortableOptions,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<bool, ViewError> {
    if !opts.include_notes || !src.is_file() {
        return Ok(false);
    }
    cancelled(cancel)?;
    progress("Copying notes and tags …");
    let dst = out_dir.join(rel);
    copy_notes(src, &dst)?;
    if !opts.include_list_entries {
        strip_list_entries(&dst)?;
    }
    man.add(
        rel,
        std::fs::metadata(&dst)?.len(),
        flown6_case::file_sha256(&dst)?,
    );
    Ok(true)
}

/// Viewer, portable mode and start case (`start` relative to the package). Returns the file name of
/// the viewer and whether the WebView2 runtime is included.
#[allow(clippy::too_many_arguments)]
fn add_viewer(
    man: &mut Manifest,
    out_dir: &Path,
    viewer_src: Option<&Path>,
    opts: &PortableOptions,
    start: &str,
    warnings: &mut Vec<String>,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<(Option<String>, bool), ViewError> {
    let Some(exe) = viewer_src else {
        if opts.viewer != ViewerSource::None {
            warnings.push(
                "FLOW Explore not found next to this program; the package contains no viewer (specify the folder with --viewer)."
                    .into(),
            );
        }
        return Ok((None, false));
    };
    progress("Copying FLOW Explore …");
    let name = if exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        "FLOW-Explore.exe"
    } else {
        "FLOW-Explore"
    };
    man.copy(exe, out_dir, name, cancel)?;
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    for extra in [
        "WebView2Loader.dll",
        "LICENSE",
        "THIRD_PARTY_LICENSES",
        crate::launcher::DEFAULTS_FILE,
    ] {
        let p = dir.join(extra);
        if p.is_file() {
            man.copy(&p, out_dir, extra, cancel)?;
        } else if extra == "LICENSE" {
            warnings.push(format!(
                "LICENSE is missing next to {} – include the licence text (AGPL-3.0-or-later) when handing over the viewer.",
                exe.display()
            ));
        }
    }
    let mut webview2 = false;
    if opts.webview2 {
        let w = dir.join("WebView2");
        if w.is_dir() {
            progress("Copying the WebView2 runtime …");
            man.copy_tree(&w, out_dir, "WebView2", cancel)?;
            webview2 = true;
        } else {
            warnings.push(format!(
                "WebView2 runtime not found ({}); the package uses the runtime installed on the recipient's computer.",
                w.display()
            ));
        }
    }
    man.write_text(out_dir, "portable.txt", PORTABLE_TXT)?;
    man.write_text(
        out_dir,
        START_CASE_FILE,
        &format!(
            "# FLOW Explore opens this case at startup (path relative to the program).\n{start}\n"
        ),
    )?;
    Ok((Some(name.to_string()), webview2))
}

/// Map extract around the locations of `cases` as `<rel>` (ADR 0070). A failure is a warning:
/// the package works without the map (world map built in).
#[allow(clippy::too_many_arguments)]
fn add_map(
    man: &mut Manifest,
    out_dir: &Path,
    rel: &str,
    cases: &[PathBuf],
    opts: &PortableOptions,
    warnings: &mut Vec<String>,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<Option<PortableMap>, ViewError> {
    let Some(src) = &opts.map else {
        return Ok(None);
    };
    progress("Extracting the map around the locations …");
    let areas = crate::map::case_areas(cases, 5000);
    if areas.is_empty() {
        warnings.push("No map in the package: the case has no locations.".into());
        return Ok(None);
    }
    let reader = match crate::pmtiles::Reader::open(src) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("No map in the package: {}: {e}", src.display()));
            return Ok(None);
        }
    };
    let dst = out_dir.join(rel);
    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    match crate::pmtiles::extract(&reader, &areas, 16, opts.map_budget, &dst, &is_cancelled) {
        Ok(rep) => {
            cancelled(cancel)?;
            man.add(
                rel,
                std::fs::metadata(&dst)?.len(),
                flown6_case::file_sha256(&dst)?,
            );
            // Cut off by the size limit (not by the zoom range of the source).
            if rep.max_zoom < reader.header.max_zoom.min(16) && rep.max_zoom < 12 {
                warnings.push(format!(
                    "Map in the package only up to zoom {} (size limit); the locations are spread widely.",
                    rep.max_zoom
                ));
            }
            Ok(Some(PortableMap {
                file: rel.to_string(),
                tiles: rep.tiles,
                bytes: rep.bytes,
                max_zoom: rep.max_zoom,
                areas: areas.len(),
            }))
        }
        Err(_) if is_cancelled() => {
            let _ = std::fs::remove_file(&dst);
            cancelled(cancel).map(|_| None)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&dst);
            warnings.push(format!("No map in the package: {e}"));
            Ok(None)
        }
    }
}

/// README and checksums; last, because they name all other files.
#[allow(clippy::too_many_arguments)]
fn finish(
    mut man: Manifest,
    out_dir: &Path,
    folder: &str,
    start: &str,
    contents: &str,
    mut report: PortableReport,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<PortableReport, ViewError> {
    // Lock files of a case (ADR 0075) are created by the index build in the package; they belong to
    // a working case, not to the package and its checksums.
    for name in [fall::LOCK, fall::BUILD_LOCK, fall::READERS_LOCK] {
        let p = out_dir.join(folder).join(name);
        if p.is_file() && !man.files.contains_key(&format!("{folder}/{name}")) {
            let _ = std::fs::remove_file(p);
        }
    }
    let text = liesmich(report.viewer.as_deref(), folder, start, contents, &report);
    man.write_text(out_dir, "README.txt", &text)?;
    cancelled(cancel)?;
    let mut sums = String::new();
    for (path, sha) in &man.files {
        sums.push_str(&format!("{sha}  {path}\n"));
    }
    std::fs::write(&report.manifest, sums)?;
    report.files = man.files.len() as u64;
    report.bytes = man.bytes;
    progress(&format!(
        "Portable case created: {} files, {} bytes → {}",
        report.files,
        report.bytes,
        out_dir.display()
    ));
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn build(
    case: &Path,
    out_dir: &Path,
    image: Option<&dyn ImageSource>,
    opts: &PortableOptions,
    viewer_src: Option<&Path>,
    src_store: &Path,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<PortableReport, ViewError> {
    let mut man = Manifest::default();
    let mut warnings = vec![];
    let folder = case_folder_name(case);
    let case_file = case
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "case.db".into());
    let case_dir = out_dir.join(&folder);
    std::fs::create_dir_all(&case_dir)?;
    let new_case = case_dir.join(&case_file);

    // Case file and run report
    progress("Copying the case file …");
    let case_sha256 = man.copy(case, out_dir, &format!("{folder}/{case_file}"), cancel)?;
    check_case_against_run(case, &case_sha256, &mut warnings);
    if let Some(run_report) = own_run_report(case, &case_sha256, &mut warnings) {
        // Under the name a reader of the copy looks for (`run.json` only for `case.db`).
        let name = flown6_case::store::default_run_report(&new_case)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| flown6_case::store::RUN_REPORT.into());
        man.copy(&run_report, out_dir, &format!("{folder}/{name}"), cancel)?;
    }

    // Media; blocked are hits of the hash sets and of the lists with effect "Block"
    let notes_path = opts
        .notes
        .clone()
        .unwrap_or_else(|| flown6_case::store::default_notes(case));
    let (hashset, _) = load_hashsets(case, opts.hashset.as_deref())?;
    let by_list = list_blocked(&notes_path)?;
    let (media, blocked) = copy_media(
        case,
        src_store,
        &new_case,
        out_dir,
        &folder,
        image,
        &hashset,
        &by_list,
        opts,
        &mut man,
        &mut warnings,
        cancel,
        progress,
    )?;
    let stem = Path::new(&case_file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "case".into());
    write_hashset(
        &mut man,
        out_dir,
        &format!("{folder}/{stem}.hashset.txt"),
        &blocked,
    )?;

    // Sidecar
    let notes_rel = format!(
        "{folder}/{}",
        flown6_case::store::default_notes(&new_case)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    );
    let notes_included = add_notes(
        &mut man,
        out_dir,
        &notes_path,
        &notes_rel,
        opts,
        cancel,
        progress,
    )?;

    // Map extract around the locations (ADR 0070)
    let map_rel = format!("{folder}/{}", crate::map::CASE_MAP_FILE);
    let map = add_map(
        &mut man,
        out_dir,
        &map_rel,
        &[case.to_path_buf()],
        opts,
        &mut warnings,
        cancel,
        progress,
    )?;

    // Viewer
    let start = format!("{folder}/{case_file}");
    let (viewer, webview2_included) = add_viewer(
        &mut man,
        out_dir,
        viewer_src,
        opts,
        &start,
        &mut warnings,
        cancel,
        progress,
    )?;

    let mut contents = format!("  {start}   Case file (SHA-256 {case_sha256})\n");
    if map.is_some() {
        contents.push_str(&format!("  {map_rel}   Map around the locations\n"));
    }
    let report = PortableReport {
        out: out_dir.to_path_buf(),
        case_db: new_case,
        case_sha256,
        media_zip: opts.media_zip && media.included > 0,
        media,
        image_used: image.is_some(),
        notes_included,
        list_entries_included: notes_included && opts.include_list_entries,
        viewer,
        webview2_included,
        manifest: out_dir.join(MANIFEST_FILE),
        files: 0,
        bytes: 0,
        warnings,
        map,
        fall: None,
    };
    finish(
        man, out_dir, &folder, &start, &contents, report, cancel, progress,
    )
}

/// Modification time in nanoseconds, as the case index records it per exhibit.
fn mtime_ns(p: &Path) -> i64 {
    std::fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Copies the applicable case index into the package and records there the paths and modification
/// times of the copied case files. `false` if the index does not match the exhibits; then the
/// caller rebuilds it in the package.
fn copy_index(
    f: &Fall,
    pkg: &Fall,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<bool, ViewError> {
    // As a reader: no build may append to the index in place while it is being copied.
    let _reader = f.index_reader(true);
    if f.index_plan() != fall::IndexPlan::Fresh {
        return Ok(false);
    }
    cancelled(cancel)?;
    progress("Copying the case index …");
    let src = f.current_index();
    let dst = pkg.index_path();
    let mut wal = src.as_os_str().to_owned();
    wal.push("-wal");
    if std::fs::metadata(PathBuf::from(wal)).is_ok_and(|m| m.len() > 0) {
        // Pages not yet written back: only a consistent copy will do.
        copy_notes(&src, &dst)?;
    } else {
        copy_hashed(&src, &dst, cancel)?;
    }
    // Search indexes of the case index in files of their own (ADR 0083).
    for side in flown6_case::search::all() {
        let from = flown6_case::search::path(&src, side);
        let to = flown6_case::search::path(&dst, side);
        let _ = std::fs::remove_file(&to);
        if from.is_file() {
            copy_hashed(&from, &to, cancel)?;
        }
    }
    let c = Connection::open(&dst)?;
    c.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))?;
    let sources: Option<String> = c
        .query_row("SELECT value FROM meta WHERE key = 'sources'", [], |r| {
            r.get(0)
        })
        .ok();
    let mut sources: Vec<serde_json::Value> = sources
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if sources.len() != pkg.manifest.exhibits.len() {
        return Ok(false);
    }
    for (s, e) in sources.iter_mut().zip(&pkg.manifest.exhibits) {
        s["case"] = serde_json::json!(e.case);
        s["caseMtimeNs"] = serde_json::json!(mtime_ns(&pkg.case_path(e)));
    }
    c.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES ('sources', ?1)",
        [serde_json::to_string(&sources).unwrap_or_default()],
    )?;
    drop(c);
    Ok(pkg.index_plan() == fall::IndexPlan::Fresh)
}

#[allow(clippy::too_many_arguments)]
fn build_fall(
    f: &Fall,
    out_dir: &Path,
    images: &Images,
    opts: &PortableOptions,
    viewer_src: Option<&Path>,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<PortableReport, ViewError> {
    let mut man = Manifest::default();
    let mut warnings = vec![];
    let folder = fall_folder_name(f);
    let fall_dir = out_dir.join(&folder);
    std::fs::create_dir_all(&fall_dir)?;

    // Blocked: hash sets of the case and of the exhibits, lists with effect "Block" in the sidecar of the
    // case (and in still existing sidecars of the exhibits).
    let notes_path = opts.notes.clone().unwrap_or_else(|| f.notes_path());
    // A new index may wait beside the open one: annotations made since then move along in the copy.
    if let Err(e) = f.refresh_key_moves() {
        flown6_log::report_any!(e);
    }
    let (mut hashset, _) = load_hashsets(&f.dir.join("fall.db"), opts.hashset.as_deref())?;
    let mut by_list = list_blocked(&notes_path)?;
    for e in &f.manifest.exhibits {
        let case = f.case_path(e);
        hashset.extend(load_hashsets(&case, None)?.0);
        by_list.extend(list_blocked(&flown6_case::store::default_notes(&case))?);
    }

    // Exhibits: case file, run report, media
    let mut manifest = f.manifest.clone();
    // In the package there is no case node, and the images are not available to the recipient.
    manifest.case_node = None;
    let mut media = PortableMedia::default();
    let mut blocked = HashSet::new();
    let mut exhibits = vec![];
    let mut contents = format!(
        "  {folder}/   Case \"{}\"{} with {} exhibit(s)\n",
        f.manifest.name,
        f.manifest
            .reference
            .as_deref()
            .map(|r| format!(", case reference {r}"))
            .unwrap_or_default(),
        f.manifest.exhibits.len()
    );
    for (e, me) in f.manifest.exhibits.iter().zip(manifest.exhibits.iter_mut()) {
        let case = f.case_path(e);
        let rel_case = format!("{}/{}/case.db", fall::EXHIBITS, e.id);
        let rel_dir = format!("{folder}/{}/{}", fall::EXHIBITS, e.id);
        progress(&format!(
            "Exhibit {} ({}): copying the case file …",
            e.id, e.name
        ));
        let case_sha256 = man.copy(&case, out_dir, &format!("{folder}/{rel_case}"), cancel)?;
        check_case_against_run(&case, &case_sha256, &mut warnings);
        if let Some(run_report) = own_run_report(&case, &case_sha256, &mut warnings) {
            man.copy(&run_report, out_dir, &format!("{rel_dir}/run.json"), cancel)?;
        }
        let new_case = fall_dir.join(&rel_case);
        let image = images.get(&e.id).copied();
        let (m, b) = copy_media(
            &case,
            &flown6_case::store::default_store(&case),
            &new_case,
            out_dir,
            &rel_dir,
            image,
            &hashset,
            &by_list,
            opts,
            &mut man,
            &mut warnings,
            cancel,
            progress,
        )?;
        media.add(&m);
        blocked.extend(b);
        contents.push_str(&format!(
            "    {} {}: {}/{rel_case} (SHA-256 {case_sha256}), media {} of {}\n",
            e.id, e.name, folder, m.included, m.total
        ));
        me.case = rel_case;
        me.image = None;
        exhibits.push(PortableExhibit {
            id: e.id.clone(),
            name: e.name.clone(),
            case_db: new_case,
            case_sha256,
            media: m,
            image_used: image.is_some(),
        });
    }
    let text =
        serde_json::to_string_pretty(&manifest).map_err(|e| ViewError::Other(e.to_string()))?;
    man.write_text(out_dir, &format!("{folder}/{}", fall::MANIFEST), &text)?;
    write_hashset(
        &mut man,
        out_dir,
        &format!("{folder}/fall.hashset.txt"),
        &blocked,
    )?;
    let notes_included = add_notes(
        &mut man,
        out_dir,
        &notes_path,
        &format!("{folder}/{}", fall::NOTES),
        opts,
        cancel,
        progress,
    )?;

    // Case index: copied if it matches the exhibits; otherwise rebuilt in the package so that
    // the recipient does not have to wait.
    let pkg = Fall::open(&fall_dir)?;
    let index_copied = copy_index(f, &pkg, cancel, progress)?;
    if !index_copied {
        cancelled(cancel)?;
        let _ = std::fs::remove_file(pkg.index_path());
        progress("Building the case index in the package …");
        pkg.build_index(progress)?;
    }
    let index = pkg.current_index();
    man.add(
        &format!("{folder}/{}", fall::INDEX),
        std::fs::metadata(&index)?.len(),
        flown6_case::file_sha256(&index)?,
    );
    for side in flown6_case::search::all() {
        let file = flown6_case::search::path(&index, side);
        if file.is_file() {
            man.add(
                &format!("{folder}/{}{}", fall::INDEX, side.suffix()),
                std::fs::metadata(&file)?.len(),
                flown6_case::file_sha256(&file)?,
            );
        }
    }

    let map_rel = format!("{folder}/{}", crate::map::CASE_MAP_FILE);
    let cases: Vec<PathBuf> = f.manifest.exhibits.iter().map(|e| f.case_path(e)).collect();
    let map = add_map(
        &mut man,
        out_dir,
        &map_rel,
        &cases,
        opts,
        &mut warnings,
        cancel,
        progress,
    )?;

    if map.is_some() {
        contents.push_str(&format!("  {map_rel}   Map around the locations\n"));
    }

    let start = format!("{folder}/{}", fall::MANIFEST);
    let (viewer, webview2_included) = add_viewer(
        &mut man,
        out_dir,
        viewer_src,
        opts,
        &start,
        &mut warnings,
        cancel,
        progress,
    )?;
    let report = PortableReport {
        out: out_dir.to_path_buf(),
        case_db: fall_dir.join(fall::MANIFEST),
        case_sha256: String::new(),
        media_zip: opts.media_zip && media.included > 0,
        media,
        image_used: exhibits.iter().any(|e| e.image_used),
        notes_included,
        list_entries_included: notes_included && opts.include_list_entries,
        viewer,
        webview2_included,
        manifest: out_dir.join(MANIFEST_FILE),
        files: 0,
        bytes: 0,
        warnings,
        map,
        fall: Some(PortableFall {
            name: f.manifest.name.clone(),
            reference: f.manifest.reference.clone(),
            exhibits,
            index_copied,
        }),
    };
    finish(
        man, out_dir, &folder, &start, &contents, report, cancel, progress,
    )
}

/// Turns a freshly processed case in the package folder into a portable case ("portable only"
/// in Processing): `case` is the case file or the case folder, both directly in `out_dir`. Nothing
/// is copied except the viewer; all files of the case are hashed and go into the
/// checksums. Media that are not in the media store count as too large (above `max_media_bytes`)
/// or missing.
pub fn finalize_in_place(
    case: &Path,
    out_dir: &Path,
    opts: &PortableOptions,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> Result<PortableReport, ViewError> {
    let is_fall = fall::is_fall(case);
    let root = if is_fall {
        Fall::open(case)?.dir
    } else {
        case.parent().map(Path::to_path_buf).unwrap_or_default()
    };
    let folder_path = canon(&root);
    let out_canon = canon(out_dir);
    if folder_path.parent() != Some(out_canon.as_path()) {
        return Err(input(format!(
            "{} is not located directly in the package folder {}",
            root.display(),
            out_dir.display()
        )));
    }
    let folder = folder_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let viewer_src = resolve_viewer(&opts.viewer)?;
    let mut man = Manifest::default();
    let mut warnings = vec![];
    // Media of the run as a ZIP (ADR 0036): pack every media store folder before hashing.
    let mut packed = false;
    if opts.media_zip {
        let cases: Vec<PathBuf> = if is_fall {
            let f = Fall::open(case)?;
            f.manifest.exhibits.iter().map(|e| f.case_path(e)).collect()
        } else {
            vec![case.to_path_buf()]
        };
        for c in cases {
            let store = flown6_case::store::default_store(&c);
            // An existing ZIP (killed pack, media added later) is continued by `pack_dir`.
            if !store.is_dir() {
                continue;
            }
            progress("Packing media into a ZIP file …");
            let mut last = std::time::Instant::now();
            let z = flown6_case::media_zip::pack_dir(&store, cancel, &mut |i, n| {
                if last.elapsed().as_secs() >= 5 {
                    last = std::time::Instant::now();
                    progress(&format!("Media packed: {i} of {n}"));
                }
            })
            .map_err(|e| zip_error(e, 0))?;
            packed = true;
            for (file, bytes, sha) in [
                (&z.zip, z.zip_bytes, z.zip_sha256),
                (&z.index, z.index_bytes, z.index_sha256),
            ] {
                if let Ok(rel) = canon(file).strip_prefix(&out_canon) {
                    man.add(&rel.to_string_lossy().replace('\\', "/"), bytes, sha);
                }
            }
        }
    }
    progress("Checksums of the case files …");
    man.hash_tree(&root, &folder, cancel)?;

    let max = opts.max_media_bytes.unwrap_or(u64::MAX);
    let count = |case: &Path| -> Result<PortableMedia, ViewError> {
        let store = flown6_case::store::MediaStore::for_case(case);
        let (rows, _) = blocked_rows(case, &HashSet::new(), &HashSet::new())?;
        let mut m = PortableMedia {
            total: rows.len() as u64,
            ..Default::default()
        };
        for (sha, size) in rows {
            match store.locate(&sha) {
                // Already in the media store of the run: nothing was fetched from the image.
                Some(loc) => {
                    m.from_store += 1;
                    m.bytes += loc.len;
                }
                None if u64::try_from(size).unwrap_or(u64::MAX) > max => {
                    m.too_large += 1;
                    if m.too_large_sample.len() < REPORT_SAMPLE {
                        m.too_large_sample.push(sha);
                    }
                }
                None => {
                    m.missing += 1;
                    if m.missing_sample.len() < REPORT_SAMPLE {
                        m.missing_sample.push(sha);
                    }
                }
            }
        }
        m.included = m.from_store;
        Ok(m)
    };
    let (media, fall_report, case_db, case_sha256, start, contents, notes_included) = if is_fall {
        let f = Fall::open(case)?;
        let mut media = PortableMedia::default();
        let mut exhibits = vec![];
        let mut contents = format!(
            "  {folder}/   Case \"{}\" with {} exhibit(s)\n",
            f.manifest.name,
            f.manifest.exhibits.len()
        );
        for e in &f.manifest.exhibits {
            let c = f.case_path(e);
            let m = count(&c)?;
            media.add(&m);
            let rel = canon(&c)
                .strip_prefix(&out_canon)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let sha = man.files.get(&rel).cloned().unwrap_or_default();
            contents.push_str(&format!(
                "    {} {}: {rel} (SHA-256 {sha}), media {} of {}\n",
                e.id, e.name, m.included, m.total
            ));
            exhibits.push(PortableExhibit {
                id: e.id.clone(),
                name: e.name.clone(),
                case_db: c,
                case_sha256: sha,
                media: m,
                image_used: true,
            });
        }
        let notes = f.notes_path().is_file();
        (
            media,
            Some(PortableFall {
                name: f.manifest.name.clone(),
                reference: f.manifest.reference.clone(),
                exhibits,
                index_copied: false,
            }),
            root.join(fall::MANIFEST),
            String::new(),
            format!("{folder}/{}", fall::MANIFEST),
            contents,
            notes,
        )
    } else {
        let file = case
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "case.db".into());
        let rel = format!("{folder}/{file}");
        let sha = man.files.get(&rel).cloned().unwrap_or_default();
        (
            count(case)?,
            None,
            case.to_path_buf(),
            sha.clone(),
            rel.clone(),
            format!("  {rel}   Case file (SHA-256 {sha})\n"),
            flown6_case::store::default_notes(case).is_file(),
        )
    };
    let (viewer, webview2_included) = add_viewer(
        &mut man,
        out_dir,
        viewer_src.as_deref(),
        opts,
        &start,
        &mut warnings,
        cancel,
        progress,
    )?;
    let report = PortableReport {
        out: out_dir.to_path_buf(),
        case_db,
        case_sha256,
        media_zip: packed,
        media,
        image_used: true,
        notes_included,
        list_entries_included: notes_included,
        viewer,
        webview2_included,
        manifest: out_dir.join(MANIFEST_FILE),
        files: 0,
        bytes: 0,
        warnings,
        map: None,
        fall: fall_report,
    };
    finish(
        man, out_dir, &folder, &start, &contents, report, cancel, progress,
    )
}

/// Result of checking a package against its `SHA256SUMS.txt` ([`verify_package`]).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageCheck {
    pub manifest: PathBuf,
    /// Files listed in the checksum file.
    pub files: u64,
    /// Bytes read and hashed.
    pub bytes: u64,
    /// No file differs from or is missing against the checksum file (sidecars excepted).
    pub ok: bool,
    /// Files whose content differs from the checksum file.
    pub mismatched: Vec<String>,
    /// Listed files that are not in the package.
    pub missing: Vec<String>,
    /// Sidecars (`*.notes.db`) that changed: expected once the recipient has worked with the case
    /// (tags, notes); the checksum describes the state at handover.
    pub notes_changed: Vec<String>,
    /// Lines that are not `<sha256>  <relative path>` or leave the package (`..`, absolute).
    pub invalid_lines: Vec<String>,
    /// Files in the package that the checksum file does not list (added after the handover).
    /// A warning, not a failure: the viewer's own files (settings in `flown6-data/`, sidecars
    /// `*.notes.db`, SQLite side files, lock files) are left out.
    pub unlisted: Vec<String>,
}

/// Files the viewer creates by itself in a package that is being worked with (see
/// [`PackageCheck::unlisted`]).
fn viewer_own_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    rel == MANIFEST_FILE
        || rel.starts_with("flown6-data/")
        || name.ends_with(".lock")
        || [".notes.db", "-wal", "-shm", "-journal"]
            .iter()
            .any(|s| name.ends_with(s))
}

/// Every file below `dir`, relative with `/`.
fn package_files(dir: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            package_files(&e.path(), &r, out);
        } else {
            out.push(r);
        }
    }
}

/// Checks every file of a package (ADR 0032) against `SHA256SUMS.txt`, the same check as
/// `sha256sum -c` – also on machines without such a tool. Files that are not listed are named in
/// `unlisted` (without the viewer's settings `flown6-data/` and SQLite side files).
pub fn verify_package(dir: &Path, cancel: Option<&AtomicBool>) -> Result<PackageCheck, ViewError> {
    let manifest = dir.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&manifest).map_err(|e| {
        let m = manifest.display();
        input(format!("No checksum file {m} ({e}); not a portable case?"))
    })?;
    let mut check = PackageCheck {
        manifest,
        ..Default::default()
    };
    let mut listed = std::collections::HashSet::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        cancelled(cancel)?;
        let parsed = line.split_once("  ").filter(|(h, rel)| {
            h.len() == 64
                && h.bytes().all(|b| b.is_ascii_hexdigit())
                && !rel.is_empty()
                && Path::new(rel)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        });
        let Some((want, rel)) = parsed else {
            check.invalid_lines.push(line.to_string());
            continue;
        };
        check.files += 1;
        listed.insert(rel.replace('\\', "/"));
        let p = dir.join(rel);
        if !p.is_file() {
            check.missing.push(rel.to_string());
            continue;
        }
        let (n, got) = {
            let mut f = std::fs::File::open(&p)?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            let mut n = 0u64;
            loop {
                cancelled(cancel)?;
                let k = f.read(&mut buf)?;
                if k == 0 {
                    break;
                }
                hasher.update(&buf[..k]);
                n += k as u64;
            }
            (n, flown6_catalog::hex(&hasher.finalize()))
        };
        check.bytes += n;
        if !got.eq_ignore_ascii_case(want) {
            if rel.ends_with(".notes.db") {
                check.notes_changed.push(rel.to_string());
            } else {
                check.mismatched.push(rel.to_string());
            }
        }
    }
    let mut present = vec![];
    package_files(dir, "", &mut present);
    present.sort();
    check.unlisted = present
        .into_iter()
        .filter(|r| !listed.contains(r) && !viewer_own_file(r))
        .collect();
    check.ok =
        check.mismatched.is_empty() && check.missing.is_empty() && check.invalid_lines.is_empty();
    Ok(check)
}

/// Case from `start-case.txt` in `dir` (next to the viewer): first line that is not a comment, as
/// a path relative to `dir`. Only paths inside `dir`, and only if the file exists.
pub fn start_case_in(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join(START_CASE_FILE)).ok()?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let rel = Path::new(line);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let p = dir.join(rel);
    p.is_file().then_some(p)
}

/// Like [`start_case_in`], for the folder of the running program.
pub fn start_case() -> Option<PathBuf> {
    start_case_in(&own_dir()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(case_folder_name(Path::new("/x/Fall 12/case.db")), "Fall 12");
        assert_eq!(
            case_folder_name(Path::new("/x/WebView2/case.db")),
            "Fall-WebView2"
        );
        assert_eq!(case_folder_name(Path::new("/x/a:b?/case.db")), "a_b_");
        assert!(!case_folder_name(Path::new("case.db")).is_empty());
    }

    #[test]
    fn start_case_stays_inside_the_folder() {
        let d = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(d.path().join("Fall")).expect("dir");
        std::fs::write(d.path().join("Fall/case.db"), b"x").expect("file");
        assert_eq!(start_case_in(d.path()), None);
        std::fs::write(
            d.path().join(START_CASE_FILE),
            "# Comment\n\nFall/case.db\n",
        )
        .expect("txt");
        assert_eq!(start_case_in(d.path()), Some(d.path().join("Fall/case.db")));
        std::fs::write(d.path().join(START_CASE_FILE), "../Fall/case.db\n").expect("txt");
        assert_eq!(start_case_in(d.path()), None);
        std::fs::write(d.path().join(START_CASE_FILE), "Fall/missing.db\n").expect("txt");
        assert_eq!(start_case_in(d.path()), None);
    }
}
