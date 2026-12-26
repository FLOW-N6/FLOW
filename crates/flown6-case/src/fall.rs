//! Case with several exhibits (ADR 0033).
//!
//! A case is a folder:
//!
//! ```text
//! fall/
//!   fall.json                case description: name, reference number, exhibits
//!   fall.index.db            case index: all exhibits in one case file (derived)
//!   fall.index.db.fts        its full-text index, fall.index.db.content its content index
//!                            (files of their own, built in parallel: [`crate::search`], ADR 0083)
//!   fall.notes.db            sidecar of the case: tags, comments, lists, activity
//!   asservate/<id>/case.db   per exhibit the case file from Processing (evidence)
//! ```
//!
//! - The case file of an exhibit stays as Processing wrote it: its own hash,
//!   its own run report, its own verification. It is never changed.
//! - The case index is not a source of evidence. It combines the exhibits into one case file,
//!   so the viewer answers all queries over one index (performance with millions of
//!   records). It can be recreated from the case files at any time.
//! - Building without recomputation: tables and derived structures (conversations, timeline,
//!   map, counters) are copied in blocks via SQL and only renumbered. Only the full-text index
//!   is created anew, and only for the new records, by a thread of its own that reads the
//!   exhibits' case files while the tables are copied. A new exhibit is appended; the
//!   existing content is not recomputed.
//! - Damaged exhibits (ADR 0065): a case file that cannot be read or copied
//!   is salvaged ([`crate::recover::salvage`], derived structures recomputed) and taken in from the
//!   copy; if nothing can be salvaged, the exhibit is missing from the index. Both are recorded in
//!   `meta.sources` (`problem`) and compactly in `fall.errors.jsonl`; the rest of the case still
//!   goes into the index.
//! - Keys as with `flowN6 merge` (ADR 0022): paths under `<id>/…`, `record_key` from the
//!   path with prefix, conversations `<id> · <thread>`. The identifier of an exhibit never
//!   changes; tags and comments in the case's sidecar thus stay valid across every rebuild.

use crate::merge::source_prefix;
use crate::notes::Notes;
use crate::{CaseError, Result, with_suffix};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// File name of the case description.
pub const MANIFEST: &str = "fall.json";
/// File name of the case index.
pub const INDEX: &str = "fall.index.db";
/// New state of the case index while the old one is open (Windows does not replace an open file).
pub const INDEX_NEXT: &str = "fall.index.next.db";
/// Lock file for changes to `fall.json` (held briefly: read, change, write).
pub const LOCK: &str = "fall.lock";
/// Lock file for building the case index: only one build per case at a time, across processes
/// and computers (a build takes minutes for large cases).
pub const BUILD_LOCK: &str = "fall.index.lock";
/// Lock file of the readers of the case index (shared): while FLOW Explore or an export has the
/// index open, a build does not write into it but next to it.
pub const READERS_LOCK: &str = "fall.readers.lock";
/// Marker next to the case index while new exhibits are appended to it in place. It contains the
/// number of exhibits that were complete before; if it is still there without a running build, the
/// append was interrupted and the index is rebuilt.
pub const APPENDING: &str = "fall.index.db.appending";
/// Error log of the case index (format like `errors.jsonl` of a run): damaged exhibits.
pub const INDEX_ERRORS: &str = "fall.errors.jsonl";
/// Folder of the salvaged copies of damaged exhibits during the build.
const RESCUE_DIR: &str = ".fall-rettung";
/// File name of the case's sidecar.
pub const NOTES: &str = "fall.notes.db";
/// Folder of the exhibits in the case.
pub const EXHIBITS: &str = "asservate";
/// Identifier of the format in `fall.json`.
pub const FORMAT: &str = "flown6-fall/1";
/// Version of the index build; if it changes, the index is recreated.
const INDEX_VERSION: i64 = 4;
/// Version before the search indexes moved into files of their own (ADR 0083): such an index is
/// still read and appended to as it is; only a rebuild writes the new form.
const INDEX_VERSION_INSIDE: i64 = 3;
/// Records per transaction when adding to the content index of an existing case index.
const CONTENT_INDEX_CHUNK: i64 = 250_000;
/// Maximum length of an exhibit identifier (folder name, path prefix).
const MAX_ID: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format: String,
    /// Random identifier of the case; the sidecar is bound to it.
    pub id: String,
    pub name: String,
    /// Case reference number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub created_ms: i64,
    #[serde(default)]
    pub exhibits: Vec<Exhibit>,
    /// Network mode (ADR 0034): the computer that alone writes `fall.json`, case index and notes.
    /// If the field is missing, the previous rule applies: whoever edits the case writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_node: Option<CaseNode>,
    /// Content index for the content filter (ADR 0067, [`crate::derived::CONTENT_INDEX`]):
    /// explicitly on or off; missing = automatic, on from
    /// [`crate::derived::CONTENT_INDEX_AUTO_MIN`] records ([`Fall::content_index_wanted`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_index: Option<bool>,
    /// Full-text index folds German spellings (ß/ss, ä/ae, ö/oe, ü/ue; [`crate::fold`]).
    /// Missing = off. A change takes effect with the next build of the case index: the plan
    /// asks for a rebuild while the full-text file folds otherwise ([`Fall::index_plan`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fts_fold: Option<bool>,
    /// Identifiers of removed exhibits (ADR 0033 addendum 2026-11-27). They are never given out
    /// again automatically; an explicit reuse is accepted only for a case file with the same
    /// SHA-256, so that the tags and comments still kept in the sidecar under the identifier never
    /// land on another device's records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<RetiredExhibit>,
}

/// A removed exhibit's identifier ([`Manifest::retired`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RetiredExhibit {
    pub id: String,
    pub name: String,
    /// SHA-256 of its case file when it was removed (`None`: the case file was gone and no run
    /// report recorded it; then the identifier cannot be reused at all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_sha256: Option<String>,
    pub removed_ms: i64,
}

/// Case node of a case (ADR 0034).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaseNode {
    /// Identifier of the node (from the fingerprint of its certificate).
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub since_ms: i64,
}

impl CaseNode {
    pub fn new(id: &str, name: &str) -> CaseNode {
        CaseNode {
            id: id.into(),
            name: if name.trim().is_empty() {
                id.into()
            } else {
                name.trim().into()
            },
            since_ms: now_ms(),
        }
    }
}

/// Pending entry of an exhibit for the case node (ADR 0034): `asservate/<id>/exhibit.pending.json`
/// next to the finished case file. The case node takes in the exhibit and renames the file to
/// `exhibit.done.json`.
pub const PENDING: &str = "exhibit.pending.json";
pub const PENDING_DONE: &str = "exhibit.done.json";
const PENDING_FORMAT: &str = "flown6-exhibit-pending/1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingExhibit {
    pub format: String,
    pub id: String,
    pub name: String,
    /// Image as the Processor saw it (`share:` path if it is on a share).
    pub image: String,
    pub author: String,
    pub created_ms: i64,
    /// Last error while taking it in (entered by the case node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PendingExhibit {
    pub fn new(id: &str, name: &str, image: &str, author: &str) -> PendingExhibit {
        PendingExhibit {
            format: PENDING_FORMAT.into(),
            id: id.into(),
            name: name.into(),
            image: image.into(),
            author: author.into(),
            created_ms: now_ms(),
            error: None,
        }
    }
}

/// Writes the pending entry next to `case` (the exhibit's case file).
pub fn write_pending(case: &Path, p: &PendingExhibit) -> Result<()> {
    let text = serde_json::to_vec_pretty(p).map_err(|e| CaseError::Other(e.to_string()))?;
    write_atomic(&case.with_file_name(PENDING), &text)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Exhibit {
    /// Identifier, e.g. `A1`. Path prefix in the case index and folder name; immutable.
    pub id: String,
    /// Label, e.g. "iPhone of the suspect".
    pub name: String,
    /// Case file, relative to the case folder if it is inside it, otherwise absolute.
    pub case: String,
    /// Image from which the case file was created (raw data, media outside the media store).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    pub added_ms: i64,
    /// Supplement source (ADR 0060): records of new, local descriptions for the exhibit `of`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplement: Option<Supplement>,
}

/// Supplement source of an exhibit (ADR 0060).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Supplement {
    /// Exhibit whose image the supplement has read.
    pub of: String,
    /// Analysis round (`contrib/<round>/`).
    pub round: u32,
}

/// Identifier of the supplement source of a round: `<exhibit>-E<round>`.
pub fn supplement_id(of: &str, round: u32) -> String {
    format!("{of}-E{round}")
}

/// Folder that turns a single case file into a case (ADR 0060): `<name>.fall/` next to it.
pub fn wrap_dir(case: &Path) -> PathBuf {
    let stem = case
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "case".into());
    case.with_file_name(format!("{stem}.fall"))
}

/// What to do when building the case index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexPlan {
    /// The index matches the exhibits.
    Fresh,
    /// The first `n` exhibits are unchanged in the index; the others are appended.
    Append(usize),
    /// Recreate (reason).
    Rebuild(String),
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexReport {
    /// `fresh`, `append`, `rebuild` or `empty` (no exhibits).
    pub mode: String,
    /// Newly added exhibits.
    pub added: Vec<String>,
    pub artifacts: i64,
    pub added_artifacts: i64,
    pub seconds: f64,
    pub warnings: Vec<String>,
    /// Exhibits whose case file is damaged and which were read from a salvage.
    pub salvaged: Vec<String>,
    /// Exhibits whose case file could not be salvaged; they are missing from the index.
    pub skipped: Vec<String>,
}

/// How [`Fall::build_index_opts`] builds the case index.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// The current index stays in place, the new state lands beside it (see
    /// [`Fall::build_index_with`]).
    pub beside: bool,
    /// Rebuild even if the index is up to date (`flowN6 fall index --rebuild`).
    pub force: bool,
    /// Set from another thread to cancel the build. A cancelled rebuild leaves the previous
    /// index as it was; a cancelled in-place append leaves [`APPENDING`] behind, so the index
    /// is rebuilt on the next opening. The build then fails with [`CaseError::Cancelled`].
    pub cancel: Option<Arc<AtomicBool>>,
}

/// Damaged exhibits while building the case index (ADR 0065): salvage first, then skip.
/// The salvaged copies are in [`RESCUE_DIR`] and are deleted at the end.
struct Rescue {
    dir: PathBuf,
    /// Read from a salvage right away.
    forced: HashSet<String>,
    /// Do not take in.
    skipped: HashSet<String>,
    /// Salvaged copies (across retries): path, summary, lossless.
    copies: HashMap<String, std::result::Result<(PathBuf, String, bool), String>>,
    /// Error with which copying an exhibit failed.
    reasons: HashMap<String, String>,
    /// Note (kind, message) of skipped exhibits for further attempts.
    notes: HashMap<String, (&'static str, String)>,
    /// Sort in memory instead of in temporary files (the temporary folder was full).
    sort_in_memory: bool,
    /// Set when the build is cancelled ([`BuildOptions::cancel`]).
    cancel: Option<Arc<AtomicBool>>,
}

impl Rescue {
    fn new(fall: &Path, cancel: Option<Arc<AtomicBool>>) -> Rescue {
        Rescue {
            dir: fall.join(RESCUE_DIR),
            forced: HashSet::new(),
            skipped: HashSet::new(),
            copies: HashMap::new(),
            reasons: HashMap::new(),
            notes: HashMap::new(),
            sort_in_memory: std::env::var_os("FLOWN6_SORT_IN_MEMORY").is_some(),
            cancel,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// [`CaseError::Cancelled`] once the build is cancelled: checked between the steps.
    fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err(CaseError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// An exhibit could not be copied: salvage on the next attempt, skip after that.
    /// `false`: nothing more to do.
    fn escalate(&mut self, id: &str) -> bool {
        if self.forced.insert(id.to_string()) {
            return true;
        }
        self.skipped.insert(id.to_string())
    }

    /// Salvages `case` (once per exhibit) and makes the copy consistent in itself.
    fn salvage(
        &mut self,
        id: &str,
        case: &Path,
    ) -> std::result::Result<(PathBuf, String, bool), String> {
        if let Some(r) = self.copies.get(id) {
            return r.clone();
        }
        let out = self.dir.join(format!("{}.db", self.copies.len()));
        let cancel = self.cancel.clone();
        let stop = move || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
        let r = (|| -> Result<(PathBuf, String, bool)> {
            std::fs::create_dir_all(&self.dir)?;
            let rep = crate::recover::salvage(case, &out, &stop)?;
            let c = Connection::open(&out)?;
            crate::untrusted_schema(&c)?;
            let orphans = crate::derived::rebuild_after_salvage(&c)?;
            let mut summary = rep.summary();
            if orphans.without_source > 0 {
                summary += &format!(
                    ". Kept without source file: {} records",
                    orphans.without_source
                );
            }
            if orphans.records > 0 || orphans.media_links > 0 {
                summary += &format!(
                    ". Discarded because what they belong to is lost: {} records, {} media links",
                    orphans.records, orphans.media_links
                );
            }
            let lossless = rep.lossless() && orphans.is_empty();
            Ok((out.clone(), summary, lossless))
        })()
        .map_err(|e| e.to_string());
        self.copies.insert(id.to_string(), r.clone());
        r
    }
}

impl Drop for Rescue {
    fn drop(&mut self) {
        if self.dir.exists() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Description files of an exhibit: (ID, version, SHA-256, YAML).
type ExhibitDescs = Vec<(String, i64, String, String)>;

/// Reads schema, number of records, description files and key figures of a case file.
fn exhibit_info(case: &Path, e: &Exhibit) -> Result<(i64, ExhibitDescs, J)> {
    let v = crate::check_case(case)?;
    if v < crate::DERIVED_SCHEMA {
        return Err(CaseError::Input(format!(
            "Exhibit {}: case file schema {v}; {} or newer is required",
            e.id,
            crate::DERIVED_SCHEMA
        )));
    }
    let c = crate::open_read_only(case)?;
    let n: i64 = c.query_row(
        "SELECT coalesce(sum(n), 0) FROM description_stats",
        [],
        |r| r.get(0),
    )?;
    let descs: ExhibitDescs = c
        .prepare("SELECT id, version, sha256, yaml FROM descriptions ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let meta = |k: &str| crate::meta(&c, k);
    Ok((
        n,
        descs,
        json!({
            "name": e.name,
            "prefix": e.id,
            "case": e.case,
            "image": e.image,
            "imageKind": meta("image_kind"),
            "imageHash": meta("image_hash"),
            // Hashes stored in the image container (E01/AFF4): ties the exhibit to its acquisition.
            "imageStoredHashes": meta("image_stored_hashes")
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()),
            "engineVersion": meta("engine_version"),
            "catalogCommit": meta("catalog_commit"),
            "catalogContentHash": meta("catalog_content_hash"),
            "createdAt": meta("created_at"),
            "systems": meta("systems"),
            "hashAlgos": meta("hash_algos"),
            // Local descriptions from FLOW Identify (ADR 0060), for labelling.
            "localDescriptions": meta("local_descriptions")
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()),
            // Descriptions the run skipped because they need a newer FLOW (ADR 0078).
            "skippedDescriptions": meta("skipped_descriptions")
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()),
        }),
    ))
}

/// A new exhibit being built: where it is read from (`None` = skipped), description files,
/// entry in `meta.sources`.
struct NewExhibit {
    from: Option<PathBuf>,
    descs: ExhibitDescs,
    info: J,
}

/// `problemKind` of an exhibit whose case file does not match the SHA-256 in its run report.
/// No records are missing because of it ([`write_index_errors`] still logs it).
pub const PROBLEM_INTEGRITY: &str = "integrity";

fn mismatch_sentence(id: &str, sha: &str, expected: &str) -> String {
    format!(
        "Exhibit {id}: the case file does not match its run report: SHA-256 {sha} instead of {expected} (run.json). It was changed or damaged after processing."
    )
}

fn twin_sentence(id: &str, other: &str) -> String {
    format!(
        "Exhibit {id}: its case file is identical to that of exhibit {other} (same SHA-256); its records are in the case twice."
    )
}

/// Findings on the exhibits of a case index from its `meta.sources`, for the case problems shown
/// on every opening: `(true, sentence)` for a case file that did not match its run report when it
/// was taken into the index, `(false, sentence)` for one whose content another exhibit already has.
/// Indexes built before these were recorded are compared with the run report next to the case
/// file now.
pub fn source_findings(fall: &Fall, sources: &[J]) -> Vec<(bool, String)> {
    let mut out = vec![];
    for s in sources {
        let Some(id) = s["prefix"].as_str() else {
            continue;
        };
        if let Some(sha) = s["caseSha256"].as_str() {
            let expected = s["caseSha256Expected"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    let e = fall.exhibit(id)?;
                    crate::store::recorded_sha256_for(&fall.case_path(e), sha)
                });
            if let Some(expected) = expected
                && !sha.eq_ignore_ascii_case(&expected)
            {
                out.push((true, mismatch_sentence(id, sha, &expected)));
            }
        }
        if let Some(other) = s["duplicateOf"].as_str() {
            out.push((false, twin_sentence(id, other)));
        }
    }
    out
}

/// Writes `fall.errors.jsonl` from the notes in `sources` (`problem`, `problemKind`); without
/// a note the file is removed. Errors while writing change nothing in the index.
fn write_index_errors(dir: &Path, sources: &[J]) {
    let path = dir.join(INDEX_ERRORS);
    let mut col = flown6_guard::problems::Collector::new();
    for s in sources {
        if let Some(m) = s["problem"].as_str() {
            col.add(
                flown6_guard::problems::Problem::new(
                    "fall",
                    s["problemKind"].as_str().unwrap_or("format"),
                    m,
                )
                .path(s["case"].as_str().unwrap_or_default())
                .source(format!("Exhibit {}", s["prefix"].as_str().unwrap_or("?"))),
            );
        }
    }
    if col.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        let _ = col.write(&path);
    }
}

pub struct Fall {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

pub(crate) fn now_ms() -> i64 {
    crate::notes::now_ms()
}

fn remove_db_files(p: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let f = with_suffix(p, suffix);
        if f.exists() {
            std::fs::remove_file(&f)?;
        }
    }
    Ok(())
}

/// Removes a case index with its search files ([`crate::search`]).
fn remove_index_files(p: &Path) -> Result<()> {
    remove_db_files(p)?;
    for side in crate::search::all() {
        crate::search::remove(p, side)?;
    }
    Ok(())
}

/// Moves a case index with its search files to `to` (rename). The index file goes first: if it
/// cannot be replaced (open under Windows), nothing has moved.
fn move_index(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)?;
    for side in crate::search::all() {
        crate::search::remove(to, side)?;
        let file = crate::search::path(from, side);
        if file.is_file() {
            std::fs::rename(&file, crate::search::path(to, side))?;
        }
    }
    Ok(())
}

/// Is `path` a case folder or its `fall.json`?
pub fn is_fall(path: &Path) -> bool {
    manifest_path(path).is_some_and(|m| m.is_file())
}

/// A new case goes into a new or empty folder: in a folder that holds something else (e.g. the
/// output folder of an exhibit with its `case.db`), `fall.json` would turn that folder into a case.
pub fn check_new_case_dir(dir: &Path) -> Result<()> {
    let busy = dir.is_dir()
        && std::fs::read_dir(dir)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);
    if busy && !is_fall(dir) {
        return Err(CaseError::Input(format!(
            "The folder {} is not empty; please choose a new or empty folder.",
            dir.display()
        )));
    }
    Ok(())
}

/// `fall.json` for a folder or the file itself.
fn manifest_path(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        Some(path.join(MANIFEST))
    } else if path.file_name().is_some_and(|n| n == MANIFEST) {
        Some(path.to_path_buf())
    } else {
        None
    }
}

/// Checks an exhibit identifier: it becomes folder name and path prefix, so short, without path and
/// control characters and without characters Windows forbids in file names; without `,` (separator
/// of the source filter).
pub fn check_exhibit_id(id: &str) -> Result<()> {
    let bad = |why: &str| Err(CaseError::Input(format!("Identifier “{id}”: {why}")));
    if id.trim() != id || id.is_empty() {
        return bad("empty or with spaces at the ends");
    }
    if id.chars().count() > MAX_ID {
        return bad(&format!("at most {MAX_ID} characters"));
    }
    if id == "." || id == ".." || id.ends_with('.') || id.starts_with('[') {
        return bad("invalid name");
    }
    if let Some(c) = id.chars().find(|c| {
        c.is_control()
            || matches!(
                c,
                '/' | '\\' | ',' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
            )
    }) {
        return bad(&format!("the character “{c}” is not allowed"));
    }
    if id.contains(" · ") {
        return bad("“ · ” is not allowed");
    }
    // Reserved device names under Windows.
    let stem = id.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return bad("name reserved under Windows");
    }
    debug_assert_eq!(source_prefix(id).ok().as_deref(), Some(id));
    Ok(())
}

/// An identifier that stays one plain folder name below the case folder on every platform.
fn path_safe_id(id: &str) -> bool {
    // Windows drops trailing dots and spaces: `.. ` would be `..` there.
    !id.trim_end_matches(['.', ' ']).is_empty()
        && !id
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}

fn random_id() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // Without randomness: time and process (uniqueness only, no secret).
        b[..8].copy_from_slice(&now_ms().to_le_bytes());
        b[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    }
    flown6_catalog::hex(&b)
}

/// Append new exhibits to the case index in place (default). `FLOWN6_FALL_APPEND_COPY=1` copies the
/// index first as before (measurements, or a drive on which in-place writing misbehaves).
fn append_in_place_allowed() -> bool {
    std::env::var("FLOWN6_FALL_APPEND_COPY").as_deref() != Ok("1")
}

/// A held lock on a lock file in the case folder; released when dropped (also when the
/// process dies: the operating system drops it with the file handle).
#[derive(Debug)]
pub struct FallLock {
    _file: Option<std::fs::File>,
}

impl FallLock {
    /// No lock file could be created (write-protected case folder): nobody can write there
    /// either, so there is nothing to coordinate.
    fn none() -> FallLock {
        FallLock { _file: None }
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// An I/O error with the file it concerns (a bare "Permission denied" does not say where).
fn with_path(path: &Path) -> impl FnOnce(std::io::Error) -> std::io::Error + '_ {
    move |e| std::io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// Exclusive lock on `path`, waiting for other holders.
fn lock_exclusive(path: &Path) -> Result<FallLock> {
    let f = open_lock_file(path).map_err(with_path(path))?;
    f.lock().map_err(with_path(path))?;
    Ok(FallLock { _file: Some(f) })
}

/// Exclusive lock on `path` if nobody holds it; `None` otherwise.
fn try_lock_exclusive(path: &Path) -> Result<Option<FallLock>> {
    let f = open_lock_file(path).map_err(with_path(path))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(FallLock { _file: Some(f) })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(with_path(path)(e).into()),
    }
}

/// The case index is being updated in place right now ([`Fall::index_reader`] without waiting).
#[derive(Debug)]
pub struct IndexBusy;

impl std::fmt::Display for IndexBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The case index is being updated right now")
    }
}

/// Writes a file atomically (temporary file next to it, then rename).
/// Sets its flag when dropped (stops a background hasher).
#[derive(Default)]
struct StopOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Writes `path` and makes it durable together with its directory entry. For the
/// [`APPENDING`] marker: the in-place append writes without journal and without sync, so the
/// operating system may put index pages on the disk in any order; if the marker were not
/// on the disk before them, a power failure would leave a half-written index that looks complete.
fn write_durable(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    // The directory entry: only possible (and needed) on Unix; on Windows `FlushFileBuffers`
    // of the file covers its metadata.
    #[cfg(unix)]
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = with_suffix(path, ".tmp");
    {
        // On the disk before the rename: otherwise a power failure right after it can leave an
        // empty `fall.json` (file systems may order the rename before the data), and the case
        // would lose its list of exhibits.
        let mut f = std::fs::File::create(&tmp).map_err(with_path(&tmp))?;
        f.write_all(bytes).map_err(with_path(&tmp))?;
        f.sync_all().map_err(with_path(&tmp))?;
    }
    std::fs::rename(&tmp, path).map_err(with_path(path))?;
    Ok(())
}

/// Size and modification time (ns) of a case file: detects a replaced case file without
/// hashing it (that takes seconds for large cases).
fn fingerprint(p: &Path) -> Result<(i64, i64)> {
    let m = std::fs::metadata(p)?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    Ok((i64::try_from(m.len()).unwrap_or(i64::MAX), mtime))
}

/// SHA-256 of a case file with the fingerprint `fp` ([`fingerprint`]), hashed at most once per
/// process. A copied case on a read-only medium keeps a new modification time that cannot be
/// recorded in its index; without this, every check of the index plan (several per opening)
/// hashed every such exhibit again (seconds per gigabyte).
fn cached_sha256(p: &Path, fp: (i64, i64)) -> Option<String> {
    type Key = (PathBuf, i64, i64);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<Key, String>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (
        std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()),
        fp.0,
        fp.1,
    );
    if let Some(h) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Some(h);
    }
    let h = crate::file_sha256(p).ok()?;
    // Only if the file did not change while it was read.
    if fingerprint(p).ok() == Some(fp) {
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, h.clone());
    }
    Some(h)
}

/// SQLite URI for a case file attached read-only. `immutable=1` saves locking as long as
/// no journal lies next to it (the case file is never changed after the run).
pub(crate) fn read_only_uri(p: &Path) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let journal = ["-wal", "-journal", ".appending"]
        .iter()
        .any(|x| with_suffix(p, x).exists());
    sqlite_uri(&abs, !journal)
}

/// SQLite URI (`mode=ro`, optionally `immutable=1`) for a file path, percent-encoded.
/// Windows paths: `C:\x` → `file:///C:/x`; the verbatim prefix `\\?\` (or `\\?\UNC\`) is dropped,
/// otherwise SQLite would read `?` as authority ("invalid uri authority: %3F"); UNC `\\srv\share\x` →
/// `file:////srv/share/x` (empty authority, SQLite passes the path on to Windows like this).
/// A relative path stays relative (`file:rel/case.db`).
pub fn sqlite_uri(path: &Path, immutable: bool) -> String {
    let raw = path.to_string_lossy();
    let raw = if let Some(r) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{r}")
    } else if let Some(r) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\\.\"))
    {
        r.to_string()
    } else {
        raw.into_owned()
    };
    let s = raw.replace('\\', "/");
    let mut enc = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{b:02X}"));
        }
    }
    let prefix = if enc.starts_with('/') {
        "file://"
    } else if enc.as_bytes().get(1) == Some(&b':') {
        "file:///"
    } else {
        "file:"
    };
    format!(
        "{prefix}{enc}?mode=ro{}",
        if immutable { "&immutable=1" } else { "" }
    )
}

impl Fall {
    /// Creates a new case. The folder must not contain a case yet.
    pub fn create(dir: &Path, name: &str, reference: Option<&str>) -> Result<Fall> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CaseError::Input("The case name is missing".into()));
        }
        if dir.join(MANIFEST).exists() {
            return Err(CaseError::Input(format!(
                "There is already a case in {}",
                dir.display()
            )));
        }
        std::fs::create_dir_all(dir)?;
        // Two runs that create the same case at the same time: only one gets through.
        let _lock = lock_exclusive(&dir.join(LOCK))?;
        if dir.join(MANIFEST).exists() {
            return Err(CaseError::Input(format!(
                "There is already a case in {}",
                dir.display()
            )));
        }
        let f = Fall {
            dir: dir.to_path_buf(),
            manifest: Manifest {
                format: FORMAT.into(),
                id: random_id(),
                name: name.into(),
                reference: reference
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_string),
                created_ms: now_ms(),
                exhibits: vec![],
                case_node: None,
                content_index: None,
                retired: vec![],
                fts_fold: None,
            },
        };
        f.save()?;
        let n = f.notes()?;
        n.log("FLOW", "fall.create", None, Some(&f.manifest.name))?;
        Ok(f)
    }

    /// Opens a case via its folder or `fall.json`.
    pub fn open(path: &Path) -> Result<Fall> {
        let m = manifest_path(path)
            .filter(|m| m.is_file())
            .ok_or_else(|| CaseError::NotACase(format!("not a case: {}", path.display())))?;
        let text = std::fs::read_to_string(&m)?;
        let manifest: Manifest = serde_json::from_str(&text)
            .map_err(|e| CaseError::Other(format!("{}: {e}", m.display())))?;
        if manifest.format != FORMAT {
            return Err(CaseError::Other(format!(
                "{}: unknown format “{}”",
                m.display(),
                manifest.format
            )));
        }
        // `fall.json` may come from someone else (a case passed on, ADR 0032): an identifier
        // names the exhibit's folder (written to, removed with the exhibit) and must not lead
        // out of the case folder. Only what matters for paths: identifiers of older versions
        // that the stricter [`check_exhibit_id`] would refuse today still open.
        for id in manifest.exhibits.iter().flat_map(|e| {
            std::iter::once(e.id.as_str()).chain(e.supplement.as_ref().map(|s| s.of.as_str()))
        }) {
            if !path_safe_id(id) {
                return Err(CaseError::Other(format!(
                    "{}: invalid exhibit identifier “{}”",
                    m.display(),
                    id.escape_debug()
                )));
            }
        }
        let dir = m
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Ok(Fall { dir, manifest })
    }

    /// Runs `change` under the lock of `fall.json` on the state on disk: another process may have
    /// added or removed an exhibit since this one was opened. Read, change and write are one step,
    /// so no change gets lost. `change` saves itself if it changed something.
    fn locked<T>(&mut self, change: impl FnOnce(&mut Fall) -> Result<T>) -> Result<T> {
        let _lock = lock_exclusive(&self.dir.join(LOCK))?;
        self.reload()?;
        change(self)
    }

    /// Reads `fall.json` again (changes of other processes).
    pub fn reload(&mut self) -> Result<()> {
        let fresh = Fall::open(&self.dir)?;
        self.manifest = fresh.manifest;
        Ok(())
    }

    /// Sets or removes the case node (ADR 0034) and saves.
    pub fn set_case_node(&mut self, node: Option<CaseNode>) -> Result<()> {
        self.locked(|f| {
            f.manifest.case_node = node;
            f.save()
        })
    }

    /// Switches the content index (ADR 0067) on, off or to automatic (`None`) and saves;
    /// [`Fall::complete_index`] then builds or removes it.
    pub fn set_content_index(&mut self, on: Option<bool>) -> Result<()> {
        self.locked(|f| {
            f.manifest.content_index = on;
            f.save()
        })
    }

    /// Switches folding of German spellings in the full-text index on or off ([`crate::fold`])
    /// and saves. The index is rebuilt on its next update if it folds otherwise.
    pub fn set_fts_fold(&mut self, on: bool) -> Result<()> {
        self.locked(|f| {
            f.manifest.fts_fold = on.then_some(true);
            f.save()
        })
    }

    /// Should the full-text index of the case index fold German spellings?
    pub fn fts_fold_wanted(&self) -> bool {
        self.manifest.fts_fold.unwrap_or(false)
    }

    /// Reserves the folders of new exhibits under the lock of `fall.json` and returns their
    /// identifiers: given ones are checked, missing ones (`None`) get the next free `A<n>`. All or
    /// none: if one is taken, nothing is reserved. For several exhibits at once (a batch): the
    /// identifiers are fixed before the first run starts.
    pub fn reserve_exhibits(&mut self, wanted: &[Option<String>]) -> Result<Vec<String>> {
        self.locked(|f| {
            let mut out: Vec<String> = vec![];
            for w in wanted {
                let id = match w.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(id) => {
                        f.check_new_id(id)?;
                        if f.exhibit_dir(id).exists() {
                            return Err(CaseError::Input(format!(
                                "The exhibit folder of “{id}” already exists"
                            )));
                        }
                        id.to_string()
                    }
                    None => (1..)
                        .map(|n| format!("A{n}"))
                        .find(|c| {
                            f.check_new_id(c).is_ok()
                                && !f.exhibit_dir(c).exists()
                                && !out.iter().any(|o| o.eq_ignore_ascii_case(c))
                                && !wanted
                                    .iter()
                                    .flatten()
                                    .any(|o| o.trim().eq_ignore_ascii_case(c))
                        })
                        .unwrap_or_else(|| "A".into()),
                };
                if out.iter().any(|o| o.eq_ignore_ascii_case(&id)) {
                    return Err(CaseError::Input(format!(
                        "The identifier “{id}” is given twice"
                    )));
                }
                out.push(id);
            }
            let mut made: Vec<PathBuf> = vec![];
            for id in &out {
                let d = f.exhibit_dir(id);
                let r = std::fs::create_dir_all(d.parent().unwrap_or(&f.dir))
                    .and_then(|_| std::fs::create_dir(&d));
                if let Err(e) = r {
                    for m in &made {
                        let _ = std::fs::remove_dir(m);
                    }
                    return Err(CaseError::Input(format!(
                        "The exhibit folder {} cannot be created: {e}",
                        d.display()
                    )));
                }
                made.push(d);
            }
            Ok(out)
        })
    }

    /// Is the content index wanted for an index with `records` records (setting or automatic)?
    pub fn content_index_wanted(&self, records: i64) -> bool {
        crate::derived::content_index_wanted(self.manifest.content_index, records)
    }

    /// Pending exhibits (`asservate/*/exhibit.pending.json`) that are not yet in the case.
    pub fn pending(&self) -> Vec<(PathBuf, PendingExhibit)> {
        let Ok(rd) = std::fs::read_dir(self.dir.join(EXHIBITS)) else {
            return vec![];
        };
        let mut out: Vec<(PathBuf, PendingExhibit)> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path().join(PENDING))
            .filter(|p| p.is_file())
            .filter_map(|p| {
                let b = std::fs::read(&p).ok()?;
                let v: PendingExhibit = serde_json::from_slice(&b).ok()?;
                (v.format == PENDING_FORMAT).then_some((p, v))
            })
            .filter(|(_, v)| self.exhibit(&v.id).is_none())
            .collect();
        out.sort_by(|a, b| {
            a.1.created_ms
                .cmp(&b.1.created_ms)
                .then(a.1.id.cmp(&b.1.id))
        });
        out
    }

    pub fn save(&self) -> Result<()> {
        let text = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|e| CaseError::Other(e.to_string()))?;
        write_atomic(&self.dir.join(MANIFEST), &text)
    }

    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX)
    }

    /// The current case index: the new state (`fall.index.next.db`) if one is ready beside the
    /// previous index, otherwise `fall.index.db`. Changes nothing on disk: inspecting a case (the
    /// case list, `flowN6 fall show`, an export) must not swap the index files under a viewer
    /// that has the previous one open. Only opening the case ([`Fall::take_next_index`]) and a
    /// build swap them.
    pub fn current_index(&self) -> PathBuf {
        let next = self.dir.join(INDEX_NEXT);
        if next.is_file() {
            next
        } else {
            self.index_path()
        }
    }

    /// The current case index for opening or building it. If a new state is ready
    /// (`fall.index.next.db`), it first replaces the old one; if the old one is still open
    /// (Windows), the new one applies under its own name.
    ///
    /// Annotations whose record keys changed with the new state move along now, not when it was
    /// built: the view open until then still shows (and writes) the old keys.
    pub fn take_next_index(&self) -> PathBuf {
        let index = self.index_path();
        let next = self.dir.join(INDEX_NEXT);
        if next.is_file() {
            // Annotations added since the build are not in its plan: decide it again while the
            // previous index still exists. On an error the plan of the build stays.
            let _ = self.replan_key_moves(&index, &next);
        }
        let current = self.swap_next_index(index, &next);
        // Also after a program that ended between replacing the index and moving the keys. On an
        // error the plan stays for the next opening.
        let _ = self.finish_key_moves(&current);
        current
    }

    /// Before a program without a view of its own reads or writes annotations together with the
    /// index: annotations may still wait on the record keys of the previous index while a new one
    /// lies beside it. If nobody has the index open, the new one is taken over now, as on opening
    /// the case. `false`: a view still shows the previous index, so the annotations do not match
    /// [`Fall::current_index`] yet. Call it before [`Fall::index_reader`].
    pub fn settle_annotations(&self) -> bool {
        let sidecar = self.notes_path();
        if !crate::notes::has_pending(&sidecar) {
            return true;
        }
        if let Ok(Some(_build)) = try_lock_exclusive(&self.dir.join(BUILD_LOCK))
            && let Ok(Some(_readers)) = try_lock_exclusive(&self.dir.join(READERS_LOCK))
        {
            self.take_next_index();
        }
        !crate::notes::has_pending(&sidecar)
    }

    /// Before the sidecar and the new index are copied while the previous one is still open:
    /// brings the stored plan up to date with the annotations made since the build, so that they
    /// move along in the copy too.
    pub fn refresh_key_moves(&self) -> Result<()> {
        self.replan_key_moves(&self.index_path(), &self.dir.join(INDEX_NEXT))
    }

    fn replan_key_moves(&self, index: &Path, next: &Path) -> Result<()> {
        let sidecar = self.notes_path();
        if !index.is_file() || !next.is_file() || !crate::notes::has_pending(&sidecar) {
            return Ok(());
        }
        let Some((old_state, new_state)) = Notes::open_unbound(&sidecar)?.pending_states()? else {
            return Ok(());
        };
        if self.index_state(index).as_ref() == Some(&old_state)
            && self.index_state(next).as_ref() == Some(&new_state)
        {
            self.plan_key_moves(index, next)?;
        }
        Ok(())
    }

    fn finish_key_moves(&self, current: &Path) -> Result<()> {
        let sidecar = self.notes_path();
        if current.is_file() && crate::notes::has_pending(&sidecar) {
            Notes::open_unbound(&sidecar)?.resume_key_moves(&crate::open_read_only(current)?)?;
        }
        Ok(())
    }

    /// Identifies the state of the case index at `index` for [`crate::notes::keys_moved_from`].
    pub fn index_state(&self, index: &Path) -> Option<String> {
        let c = crate::open_read_only(index).ok()?;
        Some(crate::notes::case_state(&c))
    }

    fn swap_next_index(&self, index: PathBuf, next: &Path) -> PathBuf {
        if !next.is_file() {
            return index;
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(with_suffix(&index, suffix));
        }
        match move_index(next, &index) {
            Ok(()) => index,
            // Not replaced: the next state applies under its own name. (If only a search file
            // could not follow, the index is found stale and rebuilt.)
            Err(_) if next.is_file() => next.to_path_buf(),
            Err(_) => index,
        }
    }

    /// Removes the case index (with a pending next state and journal files), e.g. before a
    /// forced rebuild. The exhibits and the sidecar stay.
    pub fn remove_index(&self) -> Result<()> {
        remove_index_files(&self.index_path())?;
        remove_index_files(&self.dir.join(INDEX_NEXT))
    }

    /// Shared lock of a reader of the case index (FLOW Explore, export, copy): as long as it is
    /// held, no build writes into the index in place. `wait`: wait for a running in-place
    /// append; otherwise [`IndexBusy`] while one runs. Without a lock file (write-protected case
    /// folder) nobody can write there, the reader gets an empty lock.
    pub fn index_reader(&self, wait: bool) -> std::result::Result<FallLock, IndexBusy> {
        let Ok(f) = open_lock_file(&self.dir.join(READERS_LOCK)) else {
            return Ok(FallLock::none());
        };
        if wait {
            return Ok(match f.lock_shared() {
                Ok(()) => FallLock { _file: Some(f) },
                Err(_) => FallLock::none(),
            });
        }
        match f.try_lock_shared() {
            Ok(()) => Ok(FallLock { _file: Some(f) }),
            Err(std::fs::TryLockError::WouldBlock) => Err(IndexBusy),
            Err(std::fs::TryLockError::Error(_)) => Ok(FallLock::none()),
        }
    }

    /// Can files be created in the case folder (lock files, the index)? `false` for a case folder
    /// on read-only media (write-blocked drive, optical disc, share mounted read-only): FLOW
    /// Explore then opens the index the folder has instead of updating it. A probe file is
    /// created and removed at once.
    pub fn writable(&self) -> bool {
        let probe = self
            .dir
            .join(format!(".flown6-write-probe-{}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(f) => {
                drop(f);
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(e) => e.kind() == std::io::ErrorKind::AlreadyExists,
        }
    }

    /// Is new content being appended to the case index in place right now? Then it must not be
    /// read (see [`Fall::index_reader`]).
    pub fn appending(&self) -> bool {
        self.dir.join(APPENDING).is_file()
            && matches!(try_lock_exclusive(&self.dir.join(BUILD_LOCK)), Ok(None))
    }

    /// Why opening the case would replace its existing index: a rebuild the user confirms first,
    /// as it takes hours for large cases. `None` if the index is up to date or only appended to,
    /// if there is none (or only a half-written one, [`Fall::append_interrupted`]) to replace, and
    /// for a read-only case folder (its index is opened as it is).
    pub fn rebuild_needs_confirmation(&self) -> Option<String> {
        if !self.current_index().is_file() || self.append_interrupted() || !self.writable() {
            return None;
        }
        match self.index_plan() {
            IndexPlan::Rebuild(why) => Some(why),
            _ => None,
        }
    }

    /// Was an in-place append interrupted ([`APPENDING`] left behind, no build running)? Then the
    /// index file is half written: it is not a usable previous state, only a rebuild helps.
    pub fn append_interrupted(&self) -> bool {
        self.dir.join(APPENDING).is_file()
            && !matches!(try_lock_exclusive(&self.dir.join(BUILD_LOCK)), Ok(None))
    }

    pub fn notes_path(&self) -> PathBuf {
        self.dir.join(NOTES)
    }

    /// Binding of the sidecar: to the case, not to the hash of the index (which changes with
    /// every exhibit).
    pub fn binding(&self) -> String {
        format!("fall:{}", self.manifest.id)
    }

    pub fn notes(&self) -> Result<Notes> {
        Notes::open(&self.notes_path(), &self.binding())
    }

    /// Folder into which Processing writes the case file of a new exhibit.
    pub fn exhibit_dir(&self, id: &str) -> PathBuf {
        self.dir.join(EXHIBITS).join(id)
    }

    pub fn exhibit(&self, id: &str) -> Option<&Exhibit> {
        self.manifest.exhibits.iter().find(|e| e.id == id)
    }

    pub fn case_path(&self, e: &Exhibit) -> PathBuf {
        resolve_stored(&self.dir, &e.case)
    }

    pub fn image_path(&self, e: &Exhibit) -> Option<PathBuf> {
        e.image.as_ref().map(|i| resolve_stored(&self.dir, i))
    }

    /// Path as in `fall.json`: relative if it is inside the case folder.
    fn stored_path(&self, p: &Path) -> String {
        let abs = |x: &Path| std::path::absolute(x).unwrap_or_else(|_| x.to_path_buf());
        let (p, dir) = (abs(p), abs(&self.dir));
        match p.strip_prefix(&dir) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
            _ => p.to_string_lossy().into_owned(),
        }
    }

    /// Checks a new identifier against the existing ones (case-insensitive, because of
    /// file systems that do not distinguish case) and the retired ones of removed exhibits
    /// ([`Manifest::retired`]; only the same case file may be added again under such an
    /// identifier, [`Fall::add_exhibit`]).
    pub fn check_new_id(&self, id: &str) -> Result<()> {
        self.check_id_unused(id)?;
        if let Some(r) = self.retired(id) {
            return Err(CaseError::Input(format!(
                "The identifier “{id}” belonged to the removed exhibit “{}”; identifiers of removed exhibits are not given out again (its tags and comments are still kept under it). Choose another identifier – only the same case file may be added again under “{id}”.",
                r.name
            )));
        }
        Ok(())
    }

    /// The retired identifier `id` of a removed exhibit (case-insensitive).
    pub fn retired(&self, id: &str) -> Option<&RetiredExhibit> {
        self.manifest
            .retired
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(id))
    }

    /// [`Fall::check_new_id`] without the retired identifiers.
    fn check_id_unused(&self, id: &str) -> Result<()> {
        check_exhibit_id(id)?;
        if self
            .manifest
            .exhibits
            .iter()
            .any(|e| e.id.to_lowercase() == id.to_lowercase())
        {
            return Err(CaseError::Input(format!(
                "The identifier “{id}” already exists in the case"
            )));
        }
        Ok(())
    }

    /// Like [`Fall::next_id`], but also skips identifiers whose folder already exists
    /// (a run on another computer has reserved them, ADR 0034).
    pub fn next_free_id(&self) -> String {
        (1..)
            .map(|n| format!("A{n}"))
            .find(|c| self.check_new_id(c).is_ok() && !self.exhibit_dir(c).exists())
            .unwrap_or_else(|| "A".into())
    }

    /// Next free identifier `A1`, `A2`, …
    pub fn next_id(&self) -> String {
        (1..)
            .map(|n| format!("A{n}"))
            .find(|c| self.check_new_id(c).is_ok())
            .unwrap_or_else(|| "A".into())
    }

    /// Adds a finished case file as an exhibit. Tags, comments and bookmarks from its
    /// sidecar (`case.notes.db`) move into the case's sidecar. The case index is not
    /// touched; [`Fall::build_index`] appends the exhibit.
    /// Under the lock of `fall.json`, on its state on disk (another run may have added an exhibit
    /// meanwhile).
    pub fn add_exhibit(
        &mut self,
        id: &str,
        name: &str,
        case: &Path,
        image: Option<&Path>,
        author: &str,
    ) -> Result<Exhibit> {
        self.locked(|f| f.add_exhibit_unlocked(id, name, case, image, author))
    }

    /// [`Fall::add_exhibit`]; without an identifier the next free `A<n>` is chosen under the lock
    /// of `fall.json`, so several processes adding at the same time each get their own. A folder
    /// reserved for another exhibit (ADR 0034) is skipped, unless the case file lies in it.
    pub fn add_exhibit_as(
        &mut self,
        id: Option<&str>,
        name: &str,
        case: &Path,
        image: Option<&Path>,
        author: &str,
    ) -> Result<Exhibit> {
        self.locked(|f| {
            let id = match id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => id.to_string(),
                None => {
                    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
                    let case = abs(case);
                    (1..)
                        .map(|n| format!("A{n}"))
                        .find(|c| {
                            f.check_new_id(c).is_ok() && {
                                let d = f.exhibit_dir(c);
                                !d.exists() || case.starts_with(abs(&d))
                            }
                        })
                        .unwrap_or_else(|| "A".into())
                }
            };
            f.add_exhibit_unlocked(&id, name, case, image, author)
        })
    }

    fn add_exhibit_unlocked(
        &mut self,
        id: &str,
        name: &str,
        case: &Path,
        image: Option<&Path>,
        author: &str,
    ) -> Result<Exhibit> {
        // A retired identifier: only for the case file that was removed under it (same SHA-256),
        // otherwise its kept tags and comments would land on another device's records.
        let reused = match self.retired(id).cloned() {
            Some(r) => {
                self.check_id_unused(id)?;
                let sha = crate::file_sha256(case)?;
                if !r
                    .case_sha256
                    .as_deref()
                    .is_some_and(|old| old.eq_ignore_ascii_case(&sha))
                {
                    return Err(CaseError::Input(format!(
                        "The identifier “{id}” belonged to the removed exhibit “{}” with another case file (SHA-256 {}, this one {sha}); identifiers of removed exhibits are only reused for the same case file. Choose another identifier.",
                        r.name,
                        r.case_sha256.as_deref().unwrap_or("unknown")
                    )));
                }
                true
            }
            None => {
                self.check_new_id(id)?;
                false
            }
        };
        let v = crate::check_case(case)?;
        if v < crate::DERIVED_SCHEMA {
            return Err(CaseError::Input(format!(
                "{}: case file schema {v}; a case needs schema {} or newer. Please process the image again with the current FLOW Process.",
                case.display(),
                crate::DERIVED_SCHEMA
            )));
        }
        {
            let c = crate::open_read_only(case)?;
            if let Some(k) = crate::meta(&c, "image_kind").filter(|k| k == "merge" || k == "fall") {
                return Err(CaseError::Input(format!(
                    "{}: already merged ({k}); add exhibits individually",
                    case.display()
                )));
            }
        }
        let e = Exhibit {
            id: id.into(),
            name: if name.trim().is_empty() {
                id.into()
            } else {
                name.trim().into()
            },
            case: self.stored_path(case),
            image: image.map(|i| self.stored_path(i)),
            added_ms: now_ms(),
            supplement: None,
        };
        if self
            .manifest
            .exhibits
            .iter()
            .any(|x| self.case_path(x) == self.case_path(&e))
        {
            return Err(CaseError::Input(format!(
                "{} already belongs to the case",
                case.display()
            )));
        }
        let notes = self.notes()?;
        let sidecar = crate::store::default_notes(case);
        if sidecar.is_file() {
            let keys = key_map(case, id, &sidecar)?;
            notes.import_annotations(&sidecar, &keys, id)?;
        }
        self.manifest.exhibits.push(e.clone());
        if reused {
            self.manifest
                .retired
                .retain(|r| !r.id.eq_ignore_ascii_case(id));
        }
        self.save()?;
        notes.log(
            author,
            "fall.exhibit.add",
            Some(id),
            Some(&format!("{} ({})", e.name, e.case)),
        )?;
        Ok(e)
    }

    /// Adds a supplement source (ADR 0060) for the exhibit `of`: identifier `<of>-E<round>`,
    /// same image. The case index appends it like an exhibit.
    pub fn add_supplement(
        &mut self,
        of: &str,
        round: u32,
        case: &Path,
        author: &str,
    ) -> Result<Exhibit> {
        self.locked(|f| f.add_supplement_unlocked(of, round, case, author))
    }

    fn add_supplement_unlocked(
        &mut self,
        of: &str,
        round: u32,
        case: &Path,
        author: &str,
    ) -> Result<Exhibit> {
        let base = self
            .exhibit(of)
            .cloned()
            .ok_or_else(|| CaseError::Input(format!("The exhibit “{of}” does not exist")))?;
        if base.supplement.is_some() {
            return Err(CaseError::Input(format!(
                "“{of}” is itself a supplement; please choose the exhibit"
            )));
        }
        let id = supplement_id(of, round);
        let image = self.image_path(&base);
        let name = format!("{} · supplement {round}", base.name);
        self.add_exhibit_unlocked(&id, &name, case, image.as_deref(), author)?;
        let sup = Supplement {
            of: of.into(),
            round,
        };
        let e = self
            .manifest
            .exhibits
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| CaseError::Other("Supplement disappeared".into()))?;
        e.supplement = Some(sup);
        let e = e.clone();
        self.save()?;
        self.notes()?.log(
            author,
            "contrib.supplement.add",
            Some(&id),
            Some(&format!("Round {round} for {of}")),
        )?;
        Ok(e)
    }

    /// Turns a single case file into a case (ADR 0060): `<name>.fall/` next to it with the
    /// case file as exhibit `A1` (not moved, not changed). If the folder already exists as a
    /// case with this case file, it is opened.
    pub fn wrap_case(case: &Path, author: &str) -> Result<Fall> {
        let dir = wrap_dir(case);
        if is_fall(&dir) {
            let f = Fall::open(&dir)?;
            if f.manifest
                .exhibits
                .iter()
                .any(|e| crate::merge::same_file(&f.case_path(e), case))
            {
                return Ok(f);
            }
            return Err(CaseError::Input(format!(
                "{} is already a different case",
                dir.display()
            )));
        }
        let name = case
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Case".into());
        // Only the report of this case file (another case file in the same folder has its own).
        let image = crate::store::run_report_of(case)
            .and_then(|r| r.image_path())
            .map(PathBuf::from);
        let mut f = Fall::create(&dir, &name, None)?;
        f.add_exhibit("A1", &name, case, image.as_deref(), author)?;
        f.notes()?.log(
            author,
            "fall.wrap",
            Some("A1"),
            Some(&case.display().to_string()),
        )?;
        Ok(f)
    }

    /// Removes an exhibit from the case. Its case file is kept; tags and comments stay
    /// in the sidecar and apply again if the same case file is added again under the same
    /// identifier. The identifier is retired ([`Manifest::retired`]) with the case file's SHA-256.
    pub fn remove_exhibit(&mut self, id: &str, author: &str) -> Result<Exhibit> {
        // Hashed before the lock of `fall.json` is taken (a case file may have many GB).
        let sha = self.exhibit(id).and_then(|e| {
            let case = self.case_path(e);
            crate::file_sha256(&case)
                .ok()
                .or_else(|| crate::store::run_report_sha256(&case))
        });
        self.locked(|f| f.remove_exhibit_unlocked(id, sha.clone(), author))
    }

    fn remove_exhibit_unlocked(
        &mut self,
        id: &str,
        sha: Option<String>,
        author: &str,
    ) -> Result<Exhibit> {
        let i = self
            .manifest
            .exhibits
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| CaseError::Input(format!("The exhibit “{id}” does not exist")))?;
        let e = self.manifest.exhibits.remove(i);
        // Hashed before the lock: if another process changed the exhibit's case file meanwhile,
        // the hash is of the file that was there then (the one the annotations belonged to).
        self.manifest
            .retired
            .retain(|r| !r.id.eq_ignore_ascii_case(&e.id));
        self.manifest.retired.push(RetiredExhibit {
            id: e.id.clone(),
            name: e.name.clone(),
            case_sha256: sha,
            removed_ms: now_ms(),
        });
        self.save()?;
        self.notes()?
            .log(author, "fall.exhibit.remove", Some(id), Some(&e.name))?;
        Ok(e)
    }

    /// Compares the index with the exhibits (identifier, path, size and time of the case file).
    pub fn index_plan(&self) -> IndexPlan {
        self.index_plan_with(false)
    }

    /// [`Fall::index_plan`]; `building`: the caller holds [`BUILD_LOCK`].
    fn index_plan_with(&self, building: bool) -> IndexPlan {
        // New exhibits are being appended in place (or were, until the process died).
        let marker = self.dir.join(APPENDING);
        if marker.is_file() {
            let running =
                !building && matches!(try_lock_exclusive(&self.dir.join(BUILD_LOCK)), Ok(None));
            if !running {
                return IndexPlan::Rebuild(
                    "an earlier update of the case index was interrupted".into(),
                );
            }
            // Meanwhile the index must not be read (no consistent state); it is appended.
            let keep = std::fs::read_to_string(&marker)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(0)
                .min(self.manifest.exhibits.len());
            return IndexPlan::Append(keep);
        }
        let path = self.current_index();
        if self.manifest.exhibits.is_empty() {
            return if path.exists() {
                IndexPlan::Rebuild("no exhibits".into())
            } else {
                IndexPlan::Fresh
            };
        }
        if !path.is_file() {
            return IndexPlan::Rebuild("index missing".into());
        }
        // Fall name, sources, search-file token, full text inside the index folds.
        type Info = (Option<String>, Vec<J>, Option<String>, bool);
        let info = (|| -> Result<Info> {
            // Without a journal next to it nobody is writing the index: `immutable=1` skips the
            // file locks, which cost seconds on network and pass-through drives.
            let c = Connection::open_with_flags(
                read_only_uri(&path),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_URI
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            crate::untrusted_schema(&c)?;
            let fall = crate::meta(&c, "fall");
            let sources = crate::meta(&c, "sources")
                .and_then(|s| serde_json::from_str::<Vec<J>>(&s).ok())
                .unwrap_or_default();
            if crate::schema_version(&c)? != crate::SCHEMA_VERSION {
                return Err(CaseError::Other("Schema".into()));
            }
            let token = crate::search::token(&c);
            // Search tables inside the index (older version): does its full text fold?
            let folds_inside =
                token.is_none() && crate::fold::table_folds(&c, "main", "artifacts_fts");
            Ok((fall, sources, token, folds_inside))
        })();
        let Ok((Some(fall), sources, token, folds_inside)) = info else {
            return IndexPlan::Rebuild("index not readable".into());
        };
        let fall: J = serde_json::from_str(&fall).unwrap_or(J::Null);
        // With a token the search indexes are in files of their own (ADR 0083); without, inside
        // the index as an older version wrote it.
        let version = if token.is_some() {
            INDEX_VERSION
        } else {
            INDEX_VERSION_INSIDE
        };
        if fall["version"].as_i64() != Some(version)
            || fall["id"].as_str() != Some(self.manifest.id.as_str())
        {
            return IndexPlan::Rebuild("index from a different version".into());
        }
        if let Some(token) = &token
            && crate::search::state(&path, crate::search::Kind::Fts)
                .is_none_or(|(t, _, _)| t != *token)
        {
            return IndexPlan::Rebuild("full-text index missing".into());
        }
        // Folding of German spellings switched on or off (`fts_fold`): only a new full-text
        // index applies it.
        let folds = if token.is_some() {
            crate::search::fts_folds(&path).unwrap_or(false)
        } else {
            folds_inside
        };
        if folds != self.fts_fold_wanted() {
            return IndexPlan::Rebuild(if folds {
                "full-text folding switched off".into()
            } else {
                "full-text folding switched on".into()
            });
        }
        if sources.len() > self.manifest.exhibits.len() {
            return IndexPlan::Rebuild("exhibit removed".into());
        }
        // Exhibits whose case file only has a new modification time (copied or unpacked
        // case, ADR 0032): equal if the SHA-256 matches; the new time is recorded.
        let mut touched: Vec<(usize, i64)> = vec![];
        for (i, (s, e)) in sources.iter().zip(&self.manifest.exhibits).enumerate() {
            let case = self.case_path(e);
            let fp = fingerprint(&case).ok();
            let size = s["caseSize"].as_i64().unwrap_or(-1);
            let same_meta = s["prefix"].as_str() == Some(e.id.as_str())
                && s["name"].as_str() == Some(e.name.as_str())
                && s["case"].as_str() == Some(e.case.as_str());
            if same_meta && fp == Some((size, s["caseMtimeNs"].as_i64().unwrap_or(-1))) {
                continue;
            }
            let same_content = same_meta
                && fp.is_some_and(|(n, _)| n == size)
                && s["caseSha256"].as_str().is_some_and(|h| {
                    fp.and_then(|fp| cached_sha256(&case, fp))
                        .is_some_and(|got| got == h)
                });
            match fp {
                Some((_, mtime)) if same_content => touched.push((i, mtime)),
                None => {
                    return IndexPlan::Rebuild(format!(
                        "case file of exhibit {} not found ({})",
                        e.id, e.case
                    ));
                }
                _ => return IndexPlan::Rebuild(format!("exhibit {} changed", e.id)),
            }
        }
        // Only with the build lock: another process may be appending or rebuilding right now, and
        // two writers on one index file would race. Without it (or without write permission,
        // e.g. a write-protected medium) the case files are hashed again on the next open; the
        // index stays valid anyway.
        let lock = if building || touched.is_empty() {
            None
        } else {
            match try_lock_exclusive(&self.dir.join(BUILD_LOCK)) {
                Ok(Some(l)) => Some(l),
                _ => {
                    touched.clear();
                    None
                }
            }
        };
        if !touched.is_empty() {
            let mut sources = sources.clone();
            for (i, mtime) in touched {
                sources[i]["caseMtimeNs"] = json!(mtime);
            }
            // Held: the build lock taken above (or the caller's, when building).
            let _ = Connection::open(&path).and_then(|c| {
                crate::untrusted_schema(&c)?;
                c.execute(
                    "INSERT OR REPLACE INTO meta(key, value) VALUES ('sources', ?1)",
                    [serde_json::to_string(&sources).unwrap_or_default()],
                )
            });
        }
        drop(lock);
        if sources.len() == self.manifest.exhibits.len() {
            IndexPlan::Fresh
        } else {
            IndexPlan::Append(sources.len())
        }
    }

    /// Adds optional derived structures that an up-to-date index of an older version lacks
    /// (`path_ranks`), without rebuilding it. `true` if something was added. Not done on every
    /// open (the viewer): with millions of files it takes a while.
    pub fn complete_index(&self, progress: &mut dyn FnMut(&str)) -> Result<bool> {
        self.complete_index_with(progress, &|| false)
    }

    /// [`Fall::complete_index`] with cancellation (between chunks of the content index; what is
    /// built so far stays and the next call continues).
    pub fn complete_index_with(
        &self,
        progress: &mut dyn FnMut(&str),
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        if !self.current_index().is_file() {
            return Ok(false);
        }
        // Writes into the index: not while another build copies or appends to it.
        let _build = match try_lock_exclusive(&self.dir.join(BUILD_LOCK))? {
            Some(l) => l,
            None => {
                progress("Waiting for another update of the case index …");
                lock_exclusive(&self.dir.join(BUILD_LOCK))?
            }
        };
        let path = self.take_next_index();
        if !path.is_file() {
            return Ok(false);
        }
        let conn = Connection::open(&path)?;
        crate::untrusted_schema(&conn)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        let has: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'path_ranks'",
            [],
            |r| r.get(0),
        )?;
        let mut changed = false;
        if has == 0 {
            progress("Path order …");
            conn.execute_batch("BEGIN IMMEDIATE")?;
            crate::derived::path_ranks(&conn)?;
            conn.execute_batch("COMMIT")?;
            changed = true;
        }
        if let Some(token) = crate::search::token(&conn) {
            // Content index in its own file (ADR 0083): built from the index, which stays as
            // it is.
            let records = crate::derived::record_count(&conn)?;
            let state = crate::search::state(&path, crate::search::Kind::Content)
                .filter(|(t, _, _)| *t == token);
            if self.content_index_wanted(records) {
                if state.is_none_or(|(_, upto, _)| upto < records) {
                    progress("Content index …");
                    let page: u32 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
                    changed |= crate::search::complete(
                        &path,
                        &token,
                        page,
                        CONTENT_INDEX_CHUNK,
                        &mut |done, total| {
                            progress(&format!(
                                "Content index … {} %",
                                if total > 0 { done * 100 / total } else { 100 }
                            ))
                        },
                        stop,
                    )?;
                }
            } else if crate::search::all().into_iter().any(|s| {
                s.kind == crate::search::Kind::Content && crate::search::path(&path, s).is_file()
            }) {
                progress("Removing the content index …");
                changed |= crate::search::remove_content(&path)?;
            }
        } else if self.content_index_wanted(crate::derived::record_count(&conn)?) {
            if !crate::derived::content_index_complete(&conn) {
                progress("Content index …");
                // Chunks with their own transaction: a viewer reading the index waits at most
                // for one chunk, a cancelled build continues on the next call.
                changed |= crate::derived::content_index(
                    &conn,
                    CONTENT_INDEX_CHUNK,
                    &mut |done, total| {
                        progress(&format!(
                            "Content index … {} %",
                            if total > 0 { done * 100 / total } else { 100 }
                        ))
                    },
                    stop,
                )?;
            }
        } else if crate::derived::content_index_state(&conn)?.is_some() {
            progress("Removing the content index …");
            crate::derived::drop_content_index(&conn)?;
            // No VACUUM here: it rewrote the whole index (tens of GB of temporary space next to
            // a large case, readers blocked for the duration) only to return the freed pages to
            // the file system. The free pages stay in the file and the next append reuses them;
            // `flowN6 fall index --compact` ([`Fall::compact_index`]) gives the space back on
            // request.
            changed = true;
        }
        Ok(changed)
    }

    /// Gives the free pages of the case index back to the file system (SQLite `VACUUM`), e.g.
    /// after removing the content index. Needs about the size of the index as temporary space
    /// and keeps every other writer and reader of the index waiting until it is done. `false`
    /// if there is no index.
    pub fn compact_index(&self, progress: &mut dyn FnMut(&str)) -> Result<bool> {
        if !self.current_index().is_file() {
            return Ok(false);
        }
        let _build = match try_lock_exclusive(&self.dir.join(BUILD_LOCK))? {
            Some(l) => l,
            None => {
                progress("Waiting for another update of the case index …");
                lock_exclusive(&self.dir.join(BUILD_LOCK))?
            }
        };
        // Rewriting the file under an open reader would fail half-way or stall it.
        let _readers = match try_lock_exclusive(&self.dir.join(READERS_LOCK))? {
            Some(l) => l,
            None => {
                progress("Waiting until the case index is no longer open …");
                lock_exclusive(&self.dir.join(READERS_LOCK))?
            }
        };
        let path = self.take_next_index();
        if !path.is_file() {
            return Ok(false);
        }
        progress("Compacting the case index …");
        let conn = Connection::open(&path)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute_batch("VACUUM")?;
        Ok(true)
    }

    /// Brings the case index up to date with the exhibits: do nothing, append or recreate.
    /// Written to `fall.index.db.partial`; only the finished index replaces the old one by
    /// rename, a cancellation leaves the old one unchanged.
    pub fn build_index(&self, progress: &mut dyn FnMut(&str)) -> Result<IndexReport> {
        self.build_index_with(progress, false)
    }

    /// [`Fall::build_index`]; `beside`: the current index stays in place even if it could be
    /// replaced, the new state lands in `fall.index.next.db` and applies on the next
    /// [`Fall::current_index`]. For a viewer that keeps showing the previous index while the
    /// new one is built in the background: its connections never switch to the new file.
    ///
    /// Only one build per case at a time ([`BUILD_LOCK`]); a second one waits and then usually
    /// finds the index up to date. The build works on `fall.json` as it is on disk, not on the
    /// state this `Fall` was opened with: an exhibit added meanwhile by another process is taken
    /// in, and one known here but removed meanwhile is not.
    ///
    /// New exhibits are appended to the index in place if nobody has it open
    /// ([`READERS_LOCK`]): copying the whole index first would cost as much as the index is
    /// large, for every exhibit. While appending, [`APPENDING`] lies next to it; if the build is
    /// interrupted, the index is rebuilt from the exhibits' case files on the next call.
    pub fn build_index_with(
        &self,
        progress: &mut dyn FnMut(&str),
        beside: bool,
    ) -> Result<IndexReport> {
        self.build_index_opts(
            progress,
            &BuildOptions {
                beside,
                ..Default::default()
            },
        )
    }

    /// [`Fall::build_index_with`] with all options ([`BuildOptions`]): also a forced rebuild
    /// (`flowN6 fall index --rebuild`) and cancellation. A forced rebuild is written beside the
    /// index like every other rebuild and replaces it only when it is complete; until then the
    /// previous index stays readable, and an interruption leaves it as it was.
    pub fn build_index_opts(
        &self,
        progress: &mut dyn FnMut(&str),
        opts: &BuildOptions,
    ) -> Result<IndexReport> {
        // Nothing to do: no lock needed (works on write-protected media too).
        if !opts.force && matches!(self.index_plan(), IndexPlan::Fresh) {
            let mode = if self.manifest.exhibits.is_empty() {
                "empty"
            } else {
                "fresh"
            };
            return Ok(IndexReport {
                mode: mode.into(),
                ..Default::default()
            });
        }
        let cancelled = || {
            opts.cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
        };
        let _build = match try_lock_exclusive(&self.dir.join(BUILD_LOCK))? {
            Some(l) => l,
            None => {
                progress("Waiting for another update of the case index …");
                // Polling instead of a blocking wait: a cancellation must not wait for the other
                // build to end (that can take hours).
                loop {
                    if cancelled() {
                        return Err(CaseError::Cancelled);
                    }
                    if let Some(l) = try_lock_exclusive(&self.dir.join(BUILD_LOCK))? {
                        break l;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        };
        let fresh = Fall::open(&self.dir).unwrap_or_else(|_| Fall {
            dir: self.dir.clone(),
            manifest: self.manifest.clone(),
        });
        fresh.build_index_locked(progress, opts)
    }

    /// [`Fall::build_index_opts`] while holding [`BUILD_LOCK`].
    fn build_index_locked(
        &self,
        progress: &mut dyn FnMut(&str),
        opts: &BuildOptions,
    ) -> Result<IndexReport> {
        let started = Instant::now();
        let beside = opts.beside;
        let plan = if opts.force {
            IndexPlan::Rebuild("rebuild requested".into())
        } else {
            self.index_plan_with(true)
        };
        let index = self.take_next_index();
        let mut report = IndexReport::default();
        let mut keep = match &plan {
            IndexPlan::Fresh => {
                report.mode = if self.manifest.exhibits.is_empty() {
                    "empty"
                } else {
                    "fresh"
                }
                .into();
                return Ok(report);
            }
            IndexPlan::Append(n) => *n,
            IndexPlan::Rebuild(_) => 0,
        };
        if self.manifest.exhibits.is_empty() {
            remove_index_files(&self.index_path())?;
            remove_index_files(&self.dir.join(INDEX_NEXT))?;
            report.mode = "empty".into();
            return Ok(report);
        }
        // A case file that cannot be found (drive not connected, case opened on another
        // system, folder moved) is not damaged: building without it would replace a good
        // index with one that lacks the exhibit. Keep the old index and say what is missing.
        let missing: Vec<String> = self
            .manifest
            .exhibits
            .iter()
            .filter(|e| !self.case_path(e).is_file())
            .map(|e| format!("{} ({})", e.id, e.case))
            .collect();
        if !missing.is_empty() {
            let n = missing.len();
            let mut list = missing;
            list.truncate(5);
            return Err(CaseError::Other(format!(
                "Case index not updated: {n} case file(s) not found, e.g. {}. Is the drive connected and the case folder in its place?",
                list.join(", ")
            )));
        }
        let marker = self.dir.join(APPENDING);
        let mut append_failed: Option<String> = None;
        if keep > 0 && !beside && index == self.index_path() && append_in_place_allowed() {
            // Nobody may have the index open while it is written in place; the lock stays held
            // until the end, so no reader opens it meanwhile.
            if let Some(_readers) = try_lock_exclusive(&self.dir.join(READERS_LOCK))? {
                let mut rescue = Rescue::new(&self.dir, opts.cancel.clone());
                // Cancelled before anything was written: the index stays as it is.
                rescue.check()?;
                write_durable(&marker, keep.to_string().as_bytes())?;
                let mut attempt = IndexReport::default();
                let mut failed = None;
                let r = self
                    .build_into(
                        &index,
                        &index,
                        keep,
                        &mut attempt,
                        progress,
                        &mut rescue,
                        &mut failed,
                        false,
                        true,
                    )
                    .and_then(|()| {
                        // Written without journal and without sync: on disk before the marker goes.
                        std::fs::OpenOptions::new()
                            .write(true)
                            .open(&index)?
                            .sync_all()?;
                        std::fs::remove_file(&marker)?;
                        Ok(())
                    });
                match r {
                    Ok(()) => {
                        attempt.mode = "append".into();
                        attempt.seconds = started.elapsed().as_secs_f64();
                        return Ok(attempt);
                    }
                    // Cancelled: the index is half written and the marker stays, so the next
                    // opening or build rebuilds it (nobody reads it meanwhile).
                    Err(_) if rescue.cancelled() => return Err(CaseError::Cancelled),
                    Err(e) => {
                        // The index is half written now: rebuild it from the case files.
                        progress(&format!(
                            "Appending to the case index failed ({e}); rebuilding the case index …"
                        ));
                        append_failed = Some(e.to_string());
                        keep = 0;
                    }
                }
            }
        }
        let tmp = with_suffix(&self.index_path(), ".partial");
        // A damaged exhibit often shows only while copying: then the build starts anew
        // and reads it from a salvage or leaves it out (ADR 0065).
        let mut rescue = Rescue::new(&self.dir, opts.cancel.clone());
        loop {
            remove_index_files(&tmp)?;
            rescue.check()?;
            let mut attempt = IndexReport::default();
            let mut failed = None;
            let r = self.build_into(
                &index,
                &tmp,
                keep,
                &mut attempt,
                progress,
                &mut rescue,
                &mut failed,
                beside,
                false,
            );
            match r {
                Ok(()) => {
                    report = attempt;
                    break;
                }
                Err(e) => {
                    let _ = remove_index_files(&tmp);
                    // Cancelled: the previous index stays as it was.
                    if rescue.cancelled() {
                        return Err(CaseError::Cancelled);
                    }
                    match failed {
                        Some(id) if rescue.escalate(&id) => {
                            progress(&format!(
                                "Exhibit {id}: case file damaged ({e}); rebuilding the case index …"
                            ));
                            rescue.reasons.entry(id).or_insert_with(|| e.to_string());
                        }
                        // No room for the temporary files of the sorts (or on the target
                        // drive: then the second attempt fails the same way).
                        None if !rescue.sort_in_memory && crate::derived::storage_full(&e) => {
                            progress(&format!(
                                "No room for temporary files ({e}); rebuilding the case index, sorting in memory …"
                            ));
                            rescue.sort_in_memory = true;
                        }
                        _ => return Err(e),
                    }
                }
            }
        }
        // A complete index replaced an interrupted append.
        if marker.exists() {
            std::fs::remove_file(&marker)?;
        }
        if let Some(e) = append_failed {
            report.warnings.insert(
                0,
                format!("Appending in place failed ({e}); the case index was rebuilt."),
            );
        }
        report.mode = if keep > 0 { "append" } else { "rebuild" }.into();
        report.seconds = started.elapsed().as_secs_f64();
        Ok(report)
    }

    /// Case files of the exhibits kept in the index, with the amount their record IDs are shifted
    /// by (each exhibit starts after the highest ID before it). `None` if one of them was read from
    /// a salvage (its records are not those of its case file) or the ranges do not add up to
    /// `existing`, the highest record ID of the kept content.
    fn kept_sources(&self, sources: &[J], existing: i64) -> Option<Vec<(PathBuf, i64)>> {
        let mut at = 0i64;
        let mut out = vec![];
        for (s, e) in sources.iter().zip(&self.manifest.exhibits) {
            if s["prefix"].as_str() != Some(e.id.as_str()) {
                return None;
            }
            let ids = serde_json::from_value::<[i64; 2]>(s["artifactIds"].clone()).ok();
            if s.get("problem").is_some()
                && ids.is_some()
                && s["problemKind"].as_str() != Some(PROBLEM_INTEGRITY)
            {
                return None;
            }
            if let Some([_, hi]) = ids {
                out.push((self.case_path(e), at));
                at = hi;
            }
        }
        (sources.len() <= self.manifest.exhibits.len() && at == existing).then_some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_into(
        &self,
        index: &Path,
        tmp: &Path,
        keep: usize,
        report: &mut IndexReport,
        progress: &mut dyn FnMut(&str),
        rescue: &mut Rescue,
        failed: &mut Option<String>,
        beside: bool,
        in_place: bool,
    ) -> Result<()> {
        let new: Vec<&Exhibit> = self.manifest.exhibits[keep..].iter().collect();
        // Hash of the new case files on the side (display, verification); seconds for large cases.
        // One after another in one thread: many simultaneous readers (one thread per exhibit) slow down
        // a USB or network drive and the copying, which reads the same files.
        let paths: Vec<PathBuf> = new.iter().map(|e| self.case_path(e)).collect();
        // Stopped when the build ends early (error, salvage and restart): otherwise it would go
        // on reading tens of gigabytes next to the next attempt, which starts its own hasher.
        let stop_hashing = StopOnDrop::default();
        let stop = std::sync::Arc::clone(&stop_hashing.0);
        let hasher = std::thread::spawn(move || {
            paths
                .iter()
                .map(|p| {
                    let stop = || stop.load(std::sync::atomic::Ordering::Relaxed);
                    crate::file_sha256_until(p, &stop)?
                        .ok_or_else(|| CaseError::Other("cancelled".into()))
                })
                .collect::<Vec<_>>()
        });
        let mut sources: Vec<J> = vec![];
        if keep > 0 {
            if !in_place {
                progress("Taking over the case index …");
                std::fs::copy(index, tmp)?;
            }
            let c = Connection::open(tmp)?;
            crate::untrusted_schema(&c)?;
            sources = crate::meta(&c, "sources")
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            sources.truncate(keep);
        }
        rescue.check()?;
        let mut conn = Connection::open(tmp)?;
        crate::untrusted_schema(&conn)?;
        // Cancellation inside long statements too (copying an exhibit, building an index over
        // millions of rows): SQLite interrupts the running statement.
        if let Some(c) = rescue.cancel.clone() {
            conn.progress_handler(10_000, Some(move || c.load(Ordering::Relaxed)))?;
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        // `temp_store = FILE`: with `MEMORY` SQLite's sorter has no size limit and never spills
        // (vdbesort.c: no PMA size when temp files live in memory), so every large sort (the
        // indexes over all records, the timeline in time order, the window of the path order)
        // was held in RAM as a whole: memory grew with the case (4.6 GB at 26.7 M records). On
        // files, runs of at most the cache size are sorted in memory and merged from
        // temporary files; memory stays bounded, the temporary files (in the system's temp folder,
        // `SQLITE_TMPDIR` on Unix) are about as large as the largest sort.
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF; \
             PRAGMA locking_mode = EXCLUSIVE; PRAGMA cache_size = -{cache}; PRAGMA temp_store = {temp}; \
             PRAGMA threads = {threads};",
            cache = index_cache_kib(),
            // Sorts in temporary files: only then SQLite sorts with helper threads
            // ([`crate::derived::SORT_RUN_KIB`]).
            temp = if rescue.sort_in_memory { "MEMORY" } else { "FILE" },
        ))?;
        // Memory mapping while reading: a drive with high latency (USB, network) then reads larger
        // blocks ahead instead of single pages.
        conn.execute_batch("PRAGMA mmap_size = 68719476736;")?;
        if keep == 0 {
            conn.execute_batch(&format!("PRAGMA page_size = {};", index_page_size()))?;
            for m in crate::MIGRATIONS {
                conn.execute_batch(m)?;
            }
            conn.execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
                [crate::SCHEMA_VERSION.to_string()],
            )?;
            // The full text of a case index lives in a file of its own (ADR 0083).
            conn.execute_batch("DROP TABLE artifacts_fts;")?;
        }
        // Search indexes in files of their own, written by threads of their own straight from
        // the exhibits' case files; an index of an older version keeps them inside.
        let split = keep == 0 || crate::search::token(&conn).is_some();
        register_key_fn(&conn)?;
        // Media types per exhibit (`media_sets`): an older index without the table gets it
        // computed for the taken-over exhibits from their ID ranges.
        let had_media_sets = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'media_sets'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        conn.execute_batch(crate::derived::MEDIA_SETS_DDL)?;
        if keep > 0 && !had_media_sets {
            for s in &sources {
                let (Some(prefix), Some([lo, hi])) = (
                    s["prefix"].as_str(),
                    serde_json::from_value::<[i64; 2]>(s["artifactIds"].clone()).ok(),
                ) else {
                    continue;
                };
                crate::derived::media_sets(&conn, "main", prefix, Some((lo, hi)), None)?;
            }
        }
        // Only in the case index: sections of the time fields per exhibit.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS event_field_parts (f INTEGER NOT NULL, n INTEGER NOT NULL, min_id INTEGER, max_id INTEGER);",
        )?;

        // New case files: schema, description files, size. If a case file cannot be
        // read (damaged, ADR 0065), it is salvaged and read from the copy; if nothing can be
        // salvaged, the exhibit is missing from the index. A schema too old or too new stays an error.
        let mut infos: Vec<NewExhibit> = vec![];
        let mut new_rows = 0i64;
        for e in &new {
            let case = self.case_path(e);
            let mut first_error = None;
            let mut got = None;
            if !rescue.skipped.contains(&e.id) && !rescue.forced.contains(&e.id) {
                match exhibit_info(&case, e) {
                    Ok(x) => got = Some((case.clone(), x)),
                    Err(err @ (CaseError::Input(_) | CaseError::TooNew { .. })) => return Err(err),
                    Err(err) => {
                        first_error = Some(err.to_string());
                        rescue.forced.insert(e.id.clone());
                    }
                }
            }
            if first_error.is_none() {
                first_error = rescue.reasons.get(&e.id).cloned();
            }
            let mut problem: Option<(&'static str, String)> = None;
            if got.is_none() && !rescue.skipped.contains(&e.id) {
                match rescue.salvage(&e.id, &case) {
                    Ok((copy, summary, lossless)) => match exhibit_info(&copy, e) {
                        Ok(x) => {
                            got = Some((copy, x));
                            report.salvaged.push(e.id.clone());
                            problem = Some((
                                if lossless { "warning" } else { "format" },
                                format!("Case file damaged, read from a salvage: {summary}"),
                            ));
                        }
                        Err(err) => {
                            problem = Some((
                                "format",
                                format!("Case file damaged, salvage not readable: {err}"),
                            ));
                        }
                    },
                    Err(err) => {
                        problem = Some((
                            "format",
                            format!("Case file damaged, cannot be salvaged: {err}"),
                        ));
                    }
                }
            }
            if let (Some((_, m)), Some(first)) = (&mut problem, &first_error) {
                m.push_str(&format!(" (error while reading: {first})"));
            }
            let entry = match got {
                Some((from, (n, descs, info))) => {
                    new_rows += n;
                    NewExhibit {
                        from: Some(from),
                        descs,
                        info,
                    }
                }
                None => {
                    rescue.skipped.insert(e.id.clone());
                    report.skipped.push(e.id.clone());
                    if problem.is_none() {
                        problem = Some(rescue.notes.get(&e.id).cloned().unwrap_or_else(|| {
                            (
                                "format",
                                first_error.unwrap_or_else(|| "Case file damaged".into()),
                            )
                        }));
                    }
                    if let Some(p) = &problem {
                        rescue.notes.insert(e.id.clone(), p.clone());
                    }
                    NewExhibit {
                        from: None,
                        descs: vec![],
                        info: json!({
                            "name": e.name,
                            "prefix": e.id,
                            "case": e.case,
                            "image": e.image,
                            "skipped": true,
                        }),
                    }
                }
            };
            let mut entry = entry;
            if let Some((kind, m)) = problem {
                let missing = if entry.from.is_none() {
                    "missing from the case index"
                } else {
                    "in the case index from the salvage"
                };
                report
                    .warnings
                    .push(format!("Exhibit {} ({missing}): {m}", e.id));
                entry.info["problem"] = json!(m);
                entry.info["problemKind"] = json!(kind);
            }
            infos.push(entry);
        }
        let existing: i64 =
            conn.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
                r.get(0)
            })?;
        // Token of the search files of the existing content (before the build sets a new one).
        let old_token = (keep > 0).then(|| crate::search::token(&conn)).flatten();
        // With an empty or small existing content it is faster to build the indexes once sorted at the
        // end than to update them on every row.
        let rebuild_indexes = keep == 0 || new_rows > existing;
        // Record IDs are consecutive per exhibit: each one is shifted by the highest ID before
        // it. Known in advance, so the search indexes need not wait for the copying.
        let mut planned: Vec<Option<i64>> = vec![];
        let mut upto = existing;
        for (x, e) in infos.iter().zip(&new) {
            planned.push(x.from.as_ref().map(|_| upto));
            if let Some(from) = &x.from {
                let max = Connection::open_with_flags(
                    read_only_uri(from),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                        | rusqlite::OpenFlags::SQLITE_OPEN_URI
                        | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .and_then(|c| {
                    crate::untrusted_schema(&c)?;
                    c.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
                        r.get::<_, i64>(0)
                    })
                });
                match max {
                    Ok(max) => upto += max,
                    Err(err) => {
                        *failed = Some(e.id.clone());
                        return Err(err.into());
                    }
                }
            }
        }
        let token = crate::search::new_token();
        let content_wanted = self.content_index_wanted(upto);
        let job_ids: Vec<String> = infos
            .iter()
            .zip(&new)
            .filter(|(x, _)| x.from.is_some())
            .map(|(_, e)| e.id.clone())
            .collect();
        // Parts of the content index: as the existing one has them, otherwise by the cores.
        let existing_content = (keep > 0)
            .then(|| crate::search::state(index, crate::search::Kind::Content))
            .flatten();
        let content_parts = existing_content
            .as_ref()
            .map_or_else(crate::search::content_parts, |(_, _, parts)| *parts);
        // The existing index has no complete content index, but one is wanted after the append
        // (the automatic threshold is crossed): the content index is written from the case files
        // of all exhibits, in parallel with the rest as in a rebuild. Otherwise it would be
        // completed from the finished index only afterwards, one pass over every record that
        // made an append slower than a rebuild.
        let content_from_all = (keep > 0
            && split
            && content_wanted
            && !existing_content
                .as_ref()
                .is_some_and(|(t, up, _)| Some(t) == old_token.as_ref() && *up == existing))
        .then(|| self.kept_sources(&sources, existing))
        .flatten();
        let new_sources: Vec<(PathBuf, i64)> = infos
            .iter()
            .zip(&planned)
            .filter_map(|(x, at)| Some((x.from.clone()?, (*at)?)))
            .collect();
        let jobs = split.then(|| {
            let job = |side: crate::search::Side, parts: usize| crate::search::Job {
                side,
                parts,
                index: tmp.to_path_buf(),
                copy_from: (keep > 0 && !in_place).then(|| index.to_path_buf()),
                base: existing,
                sources: new_sources.clone(),
                upto,
                token: token.clone(),
                page_size: index_page_size(),
                fold: self.fts_fold_wanted(),
            };
            let mut list = vec![job(crate::search::Side::FTS, 1)];
            if content_wanted {
                for k in 0..content_parts {
                    let mut j = job(crate::search::Side::content(k), content_parts);
                    if let Some(kept) = &content_from_all {
                        j.copy_from = None;
                        j.base = 0;
                        j.sources = kept.iter().chain(&new_sources).cloned().collect();
                    }
                    list.push(j);
                }
            }
            crate::search::Jobs::start(list, rescue.cancel.clone())
        });
        let mut steps = crate::derived::Steps::new();
        let mut dropped: Vec<String> = vec![];
        // Measurements (docs/performance.md): indexes named in `FLOWN6_FALL_LIVE_INDEXES`
        // (comma-separated) are kept up to date while inserting instead of built at the end.
        let live = std::env::var("FLOWN6_FALL_LIVE_INDEXES").unwrap_or_default();
        if rebuild_indexes {
            for name in crate::writer::DEFERRED_INDEXES
                .iter()
                .chain(crate::derived::INDEXES.iter())
                .filter(|n| !live.split(',').any(|l| l.trim() == **n))
            {
                let sql: Option<String> = conn
                    .query_row(
                        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                        [name],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(sql) = sql {
                    conn.execute_batch(&format!("DROP INDEX {name};"))?;
                    dropped.push(sql);
                }
            }
        }
        conn.execute_batch("BEGIN")?;
        // Description files: highest version per ID (as in `flowN6 merge`).
        let mut descs: BTreeMap<String, (i64, String)> = conn
            .prepare("SELECT id, version, sha256 FROM descriptions")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<std::result::Result<_, _>>()?;
        for x in &infos {
            for (id, v, sha, yaml) in &x.descs {
                let replace = match descs.get(id) {
                    Some((_, osha)) if osha == sha => false,
                    Some((ov, _)) if *ov >= *v => {
                        report
                            .warnings
                            .push(format!("{id}: different versions, v{ov} applies"));
                        false
                    }
                    Some((ov, _)) => {
                        report
                            .warnings
                            .push(format!("{id}: different versions, v{v} instead of v{ov}"));
                        true
                    }
                    None => true,
                };
                if replace {
                    conn.execute(
                        "INSERT OR REPLACE INTO descriptions(id, version, sha256, yaml) VALUES (?1, ?2, ?3, ?4)",
                        params![id, v, sha, yaml],
                    )?;
                    descs.insert(id.clone(), (*v, sha.clone()));
                }
            }
        }
        // Ranking "Each file once" from the case's current description files.
        let ranked: Vec<(String, u8)> = {
            let yamls: Vec<String> = conn
                .prepare("SELECT yaml FROM descriptions ORDER BY id")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<_, _>>()?;
            let parsed: Vec<flown6_catalog::Description> = yamls
                .iter()
                .filter_map(|y| flown6_catalog::parse_yaml(y).ok())
                .collect();
            let refs: Vec<&flown6_catalog::Description> = parsed.iter().collect();
            crate::derived::file_ranks(&refs)
        };
        // `file_once` when appending to an older index without the table: compute it for the taken-over
        // exhibits from their ID ranges (like `media_sets`).
        let had_file_once = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'file_once'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        conn.execute_batch(crate::derived::FILE_ONCE_DDL)?;
        if keep > 0 && !had_file_once {
            for s in &sources {
                if let Ok([lo, hi]) = serde_json::from_value::<[i64; 2]>(s["artifactIds"].clone()) {
                    crate::derived::file_once(&conn, "main", &ranked, 0, Some((lo, hi)))?;
                }
            }
        }
        // One row per description, also without records (like the writer), in ID order.
        conn.execute_batch(
            "INSERT OR IGNORE INTO description_stats(description_id, n, timed, errors, deleted) \
             SELECT id, 0, 0, 0, 0 FROM descriptions ORDER BY id;",
        )?;
        // Counters in `meta` (source files, media): carried forward as long as the existing content has them.
        let stored = |k: &str| -> Option<i64> {
            if keep == 0 {
                return Some(0);
            }
            crate::meta(&conn, k).and_then(|v| v.parse().ok())
        };
        let base_sf = stored(crate::META_SOURCE_FILES_COUNT);
        let base_media = stored(crate::META_MEDIA_COUNT);
        let (mut added_sf, mut added_media) = (0i64, 0i64);
        for ((x, e), at) in infos.into_iter().zip(&new).zip(&planned) {
            let mut info = x.info;
            match &x.from {
                Some(from) => {
                    rescue.check()?;
                    progress(&format!("Exhibit {} ({}) …", e.id, e.name));
                    let before: i64 =
                        conn.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
                            r.get(0)
                        })?;
                    if split && *at != Some(before) {
                        return Err(CaseError::Other(format!(
                            "Exhibit {}: record IDs do not continue as planned ({before}, expected {at:?})",
                            e.id
                        )));
                    }
                    let c = match copy_source(&conn, from, &e.id, rebuild_indexes, &ranked) {
                        Ok(c) => c,
                        Err(err) => {
                            // Damage noticed only while copying: rebuild (see
                            // `build_index`).
                            *failed = Some(e.id.clone());
                            return Err(err);
                        }
                    };
                    report.added_artifacts += c.artifacts;
                    added_sf += c.source_files;
                    added_media += c.media;
                    info["artifacts"] = json!(c.artifacts);
                    info["artifactIds"] = json!(c.artifact_ids.map(|(a, b)| [a, b]));
                    info["threadIds"] = json!(c.thread_ids.map(|(a, b)| [a, b]));
                    report.added.push(e.id.clone());
                }
                // Skipped: no records, empty range for the "Sources" filter.
                None => {
                    info["artifacts"] = json!(0);
                    info["artifactIds"] = J::Null;
                    info["threadIds"] = J::Null;
                }
            }
            // Fingerprint of the original: if it is replaced, the next call rebuilds.
            let (size, mtime) = fingerprint(&self.case_path(e)).unwrap_or((-1, -1));
            info["caseSize"] = json!(size);
            info["caseMtimeNs"] = json!(mtime);
            sources.push(info);
        }
        steps.done("fall: copy");
        if rebuild_indexes {
            // Insert the events of all new exhibits once sorted: the primary key starts
            // with the time; inserted exhibit by exhibit, the rows would spread across the
            // whole tree (random writes across gigabytes).
            progress("Timeline …");
            conn.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS fall_events_stage (t INTEGER, artifact_id INTEGER, f INTEGER); \
                 INSERT INTO main.events(t, artifact_id, f) \
                   SELECT t, artifact_id, f FROM temp.fall_events_stage ORDER BY t, artifact_id, f DESC;",
            )?;
            steps.done("fall: timeline, sorted insert");
            conn.execute_batch("DROP TABLE temp.fall_events_stage;")?;
        }
        steps.done("fall: timeline");
        if !split {
            progress("Full-text index of the new records …");
            conn.execute(
                "INSERT INTO artifacts_fts(rowid, data) SELECT id, data FROM main.artifacts WHERE id > ?1",
                [existing],
            )?;
            steps.done("fall: full text");
        }
        // From here on only index builds and the path order: small sort runs, sorted by the
        // helper threads. First the commit: it writes the changed pages in file order. Shrinking
        // the page cache while it still holds them writes them out one by one in no order,
        // which took half a minute on a USB drive (measured, docs/performance.md).
        if !rescue.sort_in_memory {
            conn.execute_batch(&format!(
                "COMMIT; PRAGMA cache_size = -{}; BEGIN;",
                crate::derived::SORT_RUN_KIB
            ))?;
            steps.done("fall: commit before the indexes");
        }
        rescue.check()?;
        if !dropped.is_empty() {
            progress("Indexes …");
            let mut each = crate::derived::Steps::new();
            for sql in &dropped {
                conn.execute_batch(sql).map_err(|e| {
                    if sql.contains("artifacts_record_key") {
                        CaseError::Other(format!("Record key not unique: {e}"))
                    } else {
                        e.into()
                    }
                })?;
                each.done(&format!(
                    "fall: {}",
                    sql.split(" ON ").next().unwrap_or(sql).to_lowercase()
                ));
            }
        }
        conn.execute_batch(crate::derived::MEDIA_FILES_INDEX)?;
        steps.done("fall: indexes");
        // Path order over all exhibits (sorting by path in the viewer).
        rescue.check()?;
        progress("Path order …");
        crate::derived::path_ranks(&conn)?;
        steps.done("fall: path order");
        // Content index (ADR 0067; by default from 1,000,000 records): appended like the
        // full-text index; a copied index that still has one although it is off loses it.
        if split {
            // In its own file, see below.
        } else if content_wanted {
            progress("Content index …");
            crate::derived::content_index(&conn, 0, &mut |_, _| {}, &|| false)?;
            steps.done("fall: content index");
        } else {
            crate::derived::drop_content_index(&conn)?;
        }
        // Typed views from the current description files.
        let views: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'view'")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for v in views {
            conn.execute_batch(&format!("DROP VIEW \"{}\";", v.replace('"', "\"\"")))?;
        }
        let mut parsed = vec![];
        for (id, yaml) in conn
            .prepare("SELECT id, yaml FROM descriptions ORDER BY id")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
        {
            match flown6_catalog::parse_yaml(&yaml) {
                Ok(d) => parsed.push(d),
                Err(_) => report.warnings.push(format!(
                    "{id}: embedded description file does not parse; without typed view"
                )),
            }
        }
        let refs: Vec<&flown6_catalog::Description> = parsed.iter().collect();
        for (d, name) in crate::writer::view_names(&refs) {
            conn.execute_batch(&crate::writer::view_sql_named(d, &name))?;
        }
        // Meta
        let hashes = hasher
            .join()
            .map_err(|_| CaseError::Other("hash thread cancelled".into()))?;
        for (i, (h, e)) in hashes.into_iter().zip(&new).enumerate() {
            let at = keep + i;
            let sha = match h {
                Ok(sha) => sha,
                // Unreadable case file (ADR 0065): without hash, the note says why.
                Err(_) if sources[at].get("problem").is_some() => continue,
                Err(e) => return Err(e),
            };
            // The same case file content as an exhibit before it (a copy added again): its
            // records would be counted twice.
            let twin = sources[..at]
                .iter()
                .find(|o| o["caseSha256"].as_str() == Some(sha.as_str()))
                .and_then(|o| o["prefix"].as_str())
                .map(str::to_string);
            let s = &mut sources[at];
            s["caseSha256"] = json!(sha);
            // Integrity: the case file as Processing recorded it in its run report. A difference
            // does not stop the build (the case file is what there is), but it is recorded for
            // every opening and reported now.
            if let Some(expected) = crate::store::recorded_sha256_for(&self.case_path(e), &sha) {
                s["caseSha256Expected"] = json!(expected);
                if !sha.eq_ignore_ascii_case(&expected) {
                    report
                        .warnings
                        .push(mismatch_sentence(&e.id, &sha, &expected));
                    if s.get("problem").is_none() {
                        s["problem"] = json!(format!(
                            "The case file does not match its run report: SHA-256 {sha} instead of {expected} (run.json). It was changed or damaged after processing."
                        ));
                        s["problemKind"] = json!(PROBLEM_INTEGRITY);
                    }
                }
            }
            if let Some(other) = twin {
                report.warnings.push(twin_sentence(&e.id, &other));
                s["duplicateOf"] = json!(other);
            }
        }
        let set = |k: &str, v: &str| -> Result<()> {
            conn.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
                params![k, v],
            )?;
            Ok(())
        };
        // Also when appending: a new exhibit may have more algorithms than those before it.
        set(
            "hash_algos",
            &crate::merge::union_algos(sources.iter().filter_map(|s| s["hashAlgos"].as_str())),
        )?;
        if keep == 0 {
            set("perceptual_version", crate::pdq::VERSION)?;
            set("image_kind", "fall")?;
        }
        set("engine_version", env!("CARGO_PKG_VERSION"))?;
        if split {
            set(crate::search::META_TOKEN, &token)?;
        }
        if let Some(b) = base_sf {
            set(crate::META_SOURCE_FILES_COUNT, &(b + added_sf).to_string())?;
        }
        if let Some(b) = base_media {
            set(crate::META_MEDIA_COUNT, &(b + added_media).to_string())?;
        }
        set(
            "sources",
            &serde_json::to_string(&sources).unwrap_or_default(),
        )?;
        set(
            "fall",
            &json!({
                "version": if split { INDEX_VERSION } else { INDEX_VERSION_INSIDE },
                "id": self.manifest.id,
                "name": self.manifest.name,
                "reference": self.manifest.reference,
            })
            .to_string(),
        )?;
        report.artifacts = conn.query_row("SELECT count(*) FROM artifacts", [], |r| r.get(0))?;
        conn.execute_batch("COMMIT")?;
        steps.done("fall: views, meta");
        let broken: i64 =
            conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })?;
        if broken > 0 {
            return Err(CaseError::Other(format!(
                "{broken} row(s) in the case index violate foreign keys"
            )));
        }
        conn.execute_batch("PRAGMA journal_mode = DELETE;")?;
        conn.close().map_err(|(_, e)| CaseError::Sql(e))?;
        steps.done("fall: foreign-key check");
        if let Some(jobs) = jobs {
            progress(if content_wanted {
                "Full-text index, content index …"
            } else {
                "Full-text index …"
            });
            let (fts, content) = match jobs.finish() {
                Ok(c) => c,
                Err(e) => {
                    // Case file of an exhibit not readable: rebuild (see `build_index`).
                    if let Some(id) = e.source.and_then(|i| job_ids.get(i)) {
                        *failed = Some(id.clone());
                    }
                    return Err(e.error);
                }
            };
            steps.done("fall: waiting for the search indexes");
            if fts != Some(upto) {
                return Err(CaseError::Other(
                    "The full-text file of the case index does not match its content".into(),
                ));
            }
            if !content_wanted {
                crate::search::remove_content(tmp)?;
            } else if content != Some(upto) {
                // The existing content index was missing or incomplete: the rest comes from
                // the finished index.
                progress("Content index …");
                crate::search::complete(
                    tmp,
                    &token,
                    index_page_size(),
                    0,
                    &mut |_, _| {},
                    &|| rescue.cancelled(),
                )?;
                rescue.check()?;
                steps.done("fall: content index completed");
            }
        }
        if in_place {
            write_index_errors(&self.dir, &sources);
            return Ok(());
        }
        // Written without journal and without sync: on the disk before it replaces the index,
        // otherwise a power failure after the rename could leave an index that looks complete
        // but lacks pages (nothing would rebuild it).
        std::fs::OpenOptions::new()
            .write(true)
            .open(tmp)?
            .sync_all()?;
        // Annotations whose record keys changed with a re-processed exhibit (ADR 0012 addendum
        // 2026-11-27): planned on the previous index while it is still there, applied after the
        // new one is in place; if it only waits beside the open one, when it is taken over
        // ([`Fall::take_next_index`]).
        let key_plan = self.plan_key_moves(index, tmp).unwrap_or_else(|e| {
            report
                .warnings
                .push(format!("Record keys of the annotations not checked: {e}"));
            None
        });
        let target = self.index_path();
        let next = self.dir.join(INDEX_NEXT);
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(with_suffix(&target, suffix));
        }
        let mut in_use = true;
        if beside && target.is_file() {
            remove_index_files(&next)?;
            move_index(tmp, &next)?;
            in_use = false;
        } else if move_index(tmp, &target).is_ok() {
            // The index is in place. An earlier "next state" that is still open (Windows) cannot
            // be deleted: not an error of the build; `index_plan` later recognises it as
            // stale and brings it up to date with the exhibits.
            if let Err(e) = remove_index_files(&next) {
                report.warnings.push(format!(
                    "Stale state {} could not be removed ({e}).",
                    next.display()
                ));
            }
        } else {
            // The old index is open (viewer under Windows): new state next to it.
            remove_index_files(&next)?;
            move_index(tmp, &next)?;
            in_use = false;
            report.warnings.push(
                "The previous case index is open; the new state applies the next time the case is opened.".into(),
            );
        }
        let unassigned = |n: usize| {
            format!(
                "{n} annotated records of re-processed exhibits were not found in the new case index; their annotations stay unassigned (activity log)."
            )
        };
        if let Some((_, plan, _)) = key_plan.as_ref().filter(|_| !in_use) {
            if !plan.unmatched.is_empty() {
                report.warnings.push(unassigned(plan.unmatched.len()));
            }
        } else if let Some((notes, plan, to)) = key_plan {
            match notes.apply_key_moves(&plan, &to) {
                Ok(k) if k.moved + k.unmatched + k.kept > 0 => {
                    let (moved, kept, unmatched) = (k.moved, k.kept, k.unmatched);
                    progress(&format!(
                        "Annotations: {moved} records moved to their new record key, {kept} kept, {unmatched} not found (activity log)"
                    ));
                    if unmatched > 0 {
                        report.warnings.push(unassigned(unmatched));
                    }
                }
                Ok(_) => {}
                Err(e) => report
                    .warnings
                    .push(format!("Record keys of the annotations not moved: {e}")),
            }
        }
        write_index_errors(&self.dir, &sources);
        Ok(())
    }

    /// Plans the move of the case sidecar's annotations from the record keys of the previous
    /// index `old` to those of the new one `new`, for the exhibits whose case file changed.
    /// `None` if there is nothing to do (no previous index, no sidecar, no exhibit changed).
    fn plan_key_moves(
        &self,
        old: &Path,
        new: &Path,
    ) -> Result<Option<(Notes, crate::notes::KeyPlan, String)>> {
        let sidecar = self.notes_path();
        if !old.is_file() || !sidecar.is_file() || old == new {
            return Ok(None);
        }
        let o = crate::open_read_only(old)?;
        let n = crate::open_read_only(new)?;
        let sources = |c: &Connection| -> (String, HashMap<String, String>) {
            let raw = crate::meta(c, "sources").unwrap_or_default();
            let list: Vec<J> = serde_json::from_str(&raw).unwrap_or_default();
            let shas = list
                .iter()
                .filter_map(|s| {
                    Some((
                        s["prefix"].as_str()?.to_string(),
                        s["caseSha256"].as_str().unwrap_or_default().to_string(),
                    ))
                })
                .collect();
            (raw, shas)
        };
        let (old_raw, old_shas) = sources(&o);
        let (new_raw, new_shas) = sources(&n);
        // Exhibits whose records may have other keys now: case file changed (re-processed).
        let changed: Vec<String> = old_shas
            .iter()
            .filter(|(p, sha)| new_shas.get(*p).is_some_and(|n| n != *sha))
            .map(|(p, _)| format!("{p}/"))
            .collect();
        if changed.is_empty() {
            return Ok(None);
        }
        let id = |raw: &str| {
            use sha2::{Digest, Sha256};
            format!(
                "index:{}",
                flown6_catalog::hex(&Sha256::digest(raw.as_bytes()))
            )
        };
        let notes = Notes::open_unbound(&sidecar)?;
        let plan = crate::notes::plan_key_moves(&notes, &o, &n, &id(&old_raw), Some(&changed))?;
        Ok(Some((notes, plan, id(&new_raw))))
    }
}

/// Page size of a newly created case index. 16 KiB instead of the SQLite default 4 KiB: the index
/// is large (gigabytes) and often lies on USB or network drives, where every read costs
/// latency; larger pages halve tree depth and accesses. `FLOWN6_FALL_PAGE_SIZE` overrides
/// (measurements).
fn index_page_size() -> u32 {
    std::env::var("FLOWN6_FALL_PAGE_SIZE")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| v.is_power_of_two() && (512..=65536).contains(v))
        .unwrap_or(16384)
}

/// Page cache while building the case index, in KiB. `FLOWN6_FALL_CACHE_KIB` overrides
/// (measurements).
fn index_cache_kib() -> u64 {
    std::env::var("FLOWN6_FALL_CACHE_KIB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v >= 1024)
        .unwrap_or(524_288)
}

/// Registers `fall_record_key(description, path with prefix, source_ref, old key)`: key as
/// the writer computes it for the path with prefix; the number of equal keys (`.2`, …) comes
/// from the old key, it depends only on the order within the exhibit.
fn register_key_fn(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "fall_record_key",
        4,
        // Pure function of its arguments; allowed with `trusted_schema = OFF`.
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            let d = ctx
                .get_raw(0)
                .as_str()
                .map_err(|e| rusqlite::Error::UserFunctionError(e.into()))?;
            let p = ctx
                .get_raw(1)
                .as_str()
                .map_err(|e| rusqlite::Error::UserFunctionError(e.into()))?;
            let r = ctx
                .get_raw(2)
                .as_str()
                .map_err(|e| rusqlite::Error::UserFunctionError(e.into()))?;
            let old: Option<String> = ctx.get(3)?;
            Ok(fall_key(d, p, r, old.as_deref()))
        },
    )?;
    Ok(())
}

fn fall_key(description_id: &str, path: &str, source_ref: &str, old: Option<&str>) -> String {
    let base = crate::record_key(description_id, path, source_ref);
    match old.and_then(|o| o.split_once('.')).map(|(_, n)| n) {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("{base}.{n}"),
        _ => base,
    }
}

/// Old → new key for all records the annotations of an exhibit sidecar point to (also by the text
/// references of the AI enrichment and by old targets `a:<id>`).
fn key_map(case: &Path, prefix: &str, sidecar: &Path) -> Result<HashMap<String, String>> {
    let wanted = crate::merge::annotated(sidecar)?;
    let c = crate::open_read_only(case)?;
    const RECORD: &str = "SELECT a.description_id, s.path, a.source_ref, a.record_key FROM artifacts a \
         JOIN source_files s ON s.id = a.source_file_id";
    type Row = (String, String, String, Option<String>);
    let row = |r: &rusqlite::Row| -> rusqlite::Result<Row> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    };
    let new_key = |(d, p, r, old): Row| fall_key(&d, &format!("{prefix}/{p}"), &r, old.as_deref());
    let mut out = HashMap::new();
    if !wanted.keys.is_empty() {
        let mut st = c.prepare(&format!("{RECORD} WHERE a.record_key = ?1"))?;
        for k in &wanted.keys {
            if let Some(x) = st.query_row([k], row).optional()? {
                out.insert(k.clone(), new_key(x));
            }
        }
    }
    // Row numbers mean a record only in the case file the sidecar belongs to.
    if !wanted.rows.is_empty()
        && let Some(sha) = &wanted.rows_case
        && *sha == crate::file_sha256(case)?
    {
        let mut st = c.prepare(&format!("{RECORD} WHERE a.id = ?1"))?;
        for id in &wanted.rows {
            if let Some(x) = st.query_row([id], row).optional()? {
                out.insert(crate::merge::row_target(*id), new_key(x));
            }
        }
    }
    Ok(out)
}

fn src_has_table(c: &Connection, t: &str) -> Result<bool> {
    crate::table_exists(c, "src", t)
}

/// Counters per exhibit in the case index (`exhibit_stats`, `exhibit_time_counts`); adds the
/// time columns to an `exhibit_stats` written before them.
fn exhibit_tables(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS main.exhibit_stats(prefix TEXT NOT NULL, description_id TEXT NOT NULL, \
           n INTEGER NOT NULL, deleted INTEGER NOT NULL, duplicates INTEGER NOT NULL, \
           duplicates_deleted INTEGER NOT NULL, timed INTEGER, min_ts INTEGER, max_ts INTEGER, \
           PRIMARY KEY (prefix, description_id)) WITHOUT ROWID; \
         CREATE TABLE IF NOT EXISTS main.exhibit_time_counts(prefix TEXT NOT NULL, level INTEGER NOT NULL, \
           slot INTEGER NOT NULL, series INTEGER NOT NULL, n INTEGER NOT NULL, \
           PRIMARY KEY (prefix, level, slot, series)) WITHOUT ROWID;",
    )?;
    let timed = c
        .query_row(
            "SELECT 1 FROM pragma_table_info('exhibit_stats', 'main') WHERE name = 'timed'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !timed {
        c.execute_batch(
            "ALTER TABLE main.exhibit_stats ADD COLUMN timed INTEGER; \
             ALTER TABLE main.exhibit_stats ADD COLUMN min_ts INTEGER; \
             ALTER TABLE main.exhibit_stats ADD COLUMN max_ts INTEGER;",
        )?;
    }
    Ok(())
}

fn src_has_column(c: &Connection, t: &str, col: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM pragma_table_info(?1, 'src') WHERE name = ?2",
        [t, col],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

/// Rows of an exhibit in the index: number of records, ID ranges of the records and
/// conversations (contiguous per exhibit; the viewer filters "Sources" by them).
struct Copied {
    artifacts: i64,
    /// Inserted source files or media (media that an earlier exhibit already had are not).
    source_files: i64,
    media: i64,
    artifact_ids: Option<(i64, i64)>,
    thread_ids: Option<(i64, i64)>,
}

/// Appends a case file to the index: row IDs shifted, paths and conversations with
/// prefix, counters and time series summed up.
fn copy_source(
    conn: &Connection,
    case: &Path,
    prefix: &str,
    stage_events: bool,
    ranked: &[(String, u8)],
) -> Result<Copied> {
    // ATTACH and DETACH only work outside a transaction; copying is done per exhibit in one.
    conn.execute_batch("COMMIT")?;
    conn.execute("ATTACH DATABASE ?1 AS src", [read_only_uri(case)])?;
    conn.execute_batch("PRAGMA src.mmap_size = 68719476736; BEGIN")?;
    let r = copy_attached(conn, prefix, stage_events, ranked);
    // Also after an error: no ROLLBACK, the index runs with `journal_mode = OFF` (ROLLBACK is
    // undefined there). A failed copy is never kept: the caller deletes the `.partial` file or
    // rebuilds an index appended in place (`APPENDING` marker stays).
    let d = conn
        .execute_batch("COMMIT; DETACH DATABASE src; BEGIN;")
        .map_err(CaseError::from);
    let n = r?;
    d?;
    Ok(n)
}

fn copy_attached(
    conn: &Connection,
    prefix: &str,
    stage_events: bool,
    ranked: &[(String, u8)],
) -> Result<Copied> {
    let max = |t: &str| -> Result<i64> {
        Ok(conn.query_row(
            &format!("SELECT coalesce(max(id), 0) FROM main.{t}"),
            [],
            |r| r.get(0),
        )?)
    };
    let sf = max("source_files")?;
    let a = max("artifacts")?;
    let th = max("threads")?;
    let sha1 = if src_has_column(conn, "source_files", "sha1")? {
        "sha1"
    } else {
        "NULL"
    };
    // Schema 11 (ADR 0088): local file-system times, raw values, WAL origin.
    let local = if src_has_column(conn, "source_files", "local_times")? {
        "local_times"
    } else {
        "NULL"
    };
    let raw = if src_has_column(conn, "artifacts", "raw_values")? {
        "x.raw_values, x.origin"
    } else {
        "NULL, NULL"
    };
    // Schema 12 (ADR 0088 addendum): milliseconds, `$FILE_NAME` times, hash notes; local field
    // times and the fallback time field of records.
    let file12 = if src_has_column(conn, "source_files", "hash_note")? {
        "mtime_ms, ctime_ms, atime_ms, btime_ms, fn_mtime, fn_ctime, fn_atime, fn_btime, hash_note, hashed_bytes"
    } else {
        "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL"
    };
    let art12 = if src_has_column(conn, "artifacts", "ts_field")? {
        "x.local_times, x.ts_field"
    } else {
        "NULL, NULL"
    };
    let n_sf = conn.execute(
        &format!(
            "INSERT INTO main.source_files(id, path, size, sha256, md5, sha1, mtime, ctime, atime, btime, inode, local_times, \
               mtime_ms, ctime_ms, atime_ms, btime_ms, fn_mtime, fn_ctime, fn_atime, fn_btime, hash_note, hashed_bytes) \
             SELECT id + ?2, ?1 || '/' || path, size, sha256, md5, {sha1}, mtime, ctime, atime, btime, inode, {local}, {file12} \
             FROM src.source_files ORDER BY id"
        ),
        params![prefix, sf],
    )?;
    let msha1 = if src_has_column(conn, "media", "sha1")? {
        "sha1"
    } else {
        "NULL"
    };
    let had_media: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM main.media)", [], |r| r.get(0))?;
    let n_media = conn.execute(
        &format!(
            "INSERT OR IGNORE INTO main.media(sha256, md5, sha1, mime, size, source_file_id, offset, length, thumb) \
             SELECT sha256, md5, {msha1}, mime, size, source_file_id + ?1, offset, length, thumb FROM src.media ORDER BY sha256"
        ),
        [sf],
    )?;
    // A medium an exhibit before this one already gave: only what is empty there is filled (that
    // exhibit may have been processed without MD5/SHA-1 or thumbnails), as in
    // [`crate::writer::CaseWriter::fill_media`].
    if had_media {
        let ssha1 = if msha1 == "sha1" { "s.sha1" } else { "NULL" };
        conn.execute_batch(&format!(
            "UPDATE main.media AS m SET md5 = CASE WHEN m.md5 = '' THEN s.md5 ELSE m.md5 END, \
               sha1 = coalesce(m.sha1, {ssha1}), mime = coalesce(m.mime, s.mime), thumb = coalesce(m.thumb, s.thumb) \
             FROM src.media AS s WHERE s.sha256 = m.sha256 AND ((m.md5 = '' AND s.md5 != '') \
               OR (m.sha1 IS NULL AND {ssha1} IS NOT NULL) OR (m.mime IS NULL AND s.mime IS NOT NULL) \
               OR (m.thumb IS NULL AND s.thumb IS NOT NULL));"
        ))?;
    }
    if src_has_table(conn, "video_frames")? {
        // Never single stills of another filmstrip between those of the first one.
        conn.execute_batch(
            "INSERT OR IGNORE INTO main.video_frames(sha256, idx, t_ms, jpeg) \
             SELECT sha256, idx, t_ms, jpeg FROM src.video_frames \
             WHERE sha256 NOT IN (SELECT sha256 FROM main.video_frames) ORDER BY sha256, idx;",
        )?;
    }
    if src_has_table(conn, "perceptual")? {
        conn.execute_batch(
            "INSERT OR IGNORE INTO main.perceptual(sha256, pdq, dihedral, quality, color) \
             SELECT sha256, pdq, dihedral, quality, color FROM src.perceptual ORDER BY sha256;",
        )?;
    }
    let n = conn.execute(
        &format!(
            "INSERT INTO main.artifacts(id, description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw, raw_values, origin, local_times, ts_field) \
             SELECT x.id + ?3, x.description_id, x.source_file_id + ?2, x.source_ref, x.ts, x.data, x.error, \
               fall_record_key(x.description_id, ?1 || '/' || s.path, x.source_ref, x.record_key), x.time_raw, {raw}, {art12} \
             FROM src.artifacts x CROSS JOIN src.source_files s ON s.id = x.source_file_id ORDER BY x.id"
        ),
        params![prefix, sf, a],
    )?;
    conn.execute(
        "INSERT INTO main.artifact_media(artifact_id, media_sha256, field, match_method, match_candidates) \
         SELECT artifact_id + ?1, media_sha256, field, match_method, match_candidates FROM src.artifact_media ORDER BY rowid",
        [a],
    )?;
    if src_has_table(conn, "description_files")? {
        conn.execute(
            "INSERT OR REPLACE INTO main.description_files(description_id, source_file_id, variant, uncovered, detail) \
             SELECT description_id, source_file_id + ?1, variant, uncovered, detail FROM src.description_files ORDER BY rowid",
            [sf],
        )?;
    }
    // Derived structures (schema 5): copy instead of recompute.
    conn.execute(
        "INSERT INTO main.segments(description_id, source_file_id, n, min_id, max_id) \
         SELECT description_id, source_file_id + ?1, n, min_id + ?2, max_id + ?2 FROM src.segments",
        params![sf, a],
    )?;
    // Duplicate groups (schema 10, ADR 0072) per exhibit: copy; for older case files compute
    // them here from the copied rows (then also the duplicates, with the same rule).
    let groups = crate::derived::has_dup_groups(conn, "main")?;
    let files: Vec<String> = ranked.iter().map(|(id, _)| id.clone()).collect();
    if groups && src_has_table(conn, "dup_groups")? {
        conn.execute(
            "INSERT INTO main.dup_groups(artifact_id, rep, ord, n, by_hash) \
             SELECT artifact_id + ?1, rep + ?1, ord, n, by_hash FROM src.dup_groups ORDER BY 1",
            [a],
        )?;
        conn.execute(
            "INSERT INTO main.duplicates(artifact_id) SELECT artifact_id + ?1 FROM src.duplicates ORDER BY 1",
            [a],
        )?;
    } else if groups {
        let (lo, hi): (Option<i64>, Option<i64>) =
            conn.query_row("SELECT min(id), max(id) FROM src.artifacts", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        if let (Some(lo), Some(hi)) = (lo, hi) {
            crate::derived::dup_groups(conn, "main", &files, 0, Some((lo + a, hi + a)))?;
            conn.execute(
                "INSERT INTO main.duplicates(artifact_id) SELECT artifact_id FROM main.dup_groups \
                 WHERE ord > 0 AND artifact_id BETWEEN ?1 AND ?2 ORDER BY 1",
                [lo + a, hi + a],
            )?;
        }
    } else if src_has_table(conn, "duplicates")? {
        conn.execute(
            "INSERT INTO main.duplicates(artifact_id) SELECT artifact_id + ?1 FROM src.duplicates ORDER BY 1",
            [a],
        )?;
    } else {
        conn.execute(
            &format!(
                "INSERT INTO main.duplicates(artifact_id) SELECT id + ?1 FROM (SELECT id FROM src.artifacts EXCEPT \
                 SELECT {} FROM src.artifacts NOT INDEXED GROUP BY description_id, data) ORDER BY 1",
                crate::derived::DEDUPE_KEEP
            ),
            [a],
        )?;
    }
    // "Each file once" precomputed, with the case's ranking (duplicates from the exhibit).
    if src_has_table(conn, "duplicates")? && (!groups || src_has_table(conn, "dup_groups")?) {
        crate::derived::file_once(conn, "src", ranked, a, None)?;
    } else {
        // Older case files: the duplicates are only in the index (computed above), so from its
        // rows of this exhibit.
        let (lo, hi): (Option<i64>, Option<i64>) =
            conn.query_row("SELECT min(id), max(id) FROM src.artifacts", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        if let (Some(lo), Some(hi)) = (lo, hi) {
            crate::derived::file_once(conn, "main", ranked, 0, Some((lo + a, hi + a)))?;
        }
    }
    let deleted = if src_has_column(conn, "description_stats", "deleted")? {
        "s.deleted"
    } else {
        "(SELECT count(*) FROM src.artifacts x WHERE x.description_id = s.description_id AND x.source_ref LIKE 'recovered:%')"
    };
    // Counters per exhibit and description (table `exhibit_stats`): the navigation filtered to
    // exhibits is answered from them instead of counting millions of records.
    let prefix_sql = format!("'{}'", prefix.replace('\'', "''"));
    // Time span per exhibit and description (`timed`, `min_ts`, `max_ts`) and the time series of
    // the records per exhibit (`exhibit_time_counts`, like `time_counts` kind 0): the histogram
    // of the list filtered to exhibits comes from them. An index written before these columns
    // gets them here; its older exhibits keep NULL there and are counted live until a rebuild.
    exhibit_tables(conn)?;
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.fall_dup; \
         CREATE TEMP TABLE fall_dup AS SELECT x.description_id AS d, count(*) AS n, \
           total(x.source_ref LIKE 'recovered:%') AS del \
           FROM main.duplicates u JOIN main.artifacts x ON x.id = u.artifact_id WHERE u.artifact_id > {a} GROUP BY 1; \
         UPDATE main.description_stats AS m SET n = m.n + s.n, timed = m.timed + s.timed, \
           errors = m.errors + s.errors, deleted = m.deleted + {deleted}, \
           duplicates = m.duplicates + coalesce((SELECT n FROM temp.fall_dup WHERE d = s.description_id), 0), \
           duplicates_deleted = m.duplicates_deleted + coalesce((SELECT del FROM temp.fall_dup WHERE d = s.description_id), 0), \
           min_ts = CASE WHEN m.min_ts IS NULL THEN s.min_ts WHEN s.min_ts IS NULL THEN m.min_ts ELSE min(m.min_ts, s.min_ts) END, \
           max_ts = CASE WHEN m.max_ts IS NULL THEN s.max_ts WHEN s.max_ts IS NULL THEN m.max_ts ELSE max(m.max_ts, s.max_ts) END \
         FROM src.description_stats AS s WHERE s.description_id = m.description_id; \
         INSERT OR REPLACE INTO main.exhibit_stats(prefix, description_id, n, deleted, duplicates, \
           duplicates_deleted, timed, min_ts, max_ts) \
           SELECT {prefix_sql}, s.description_id, s.n, {deleted}, \
             coalesce((SELECT n FROM temp.fall_dup WHERE d = s.description_id), 0), \
             coalesce((SELECT del FROM temp.fall_dup WHERE d = s.description_id), 0), \
             s.timed, s.min_ts, s.max_ts \
           FROM src.description_stats AS s WHERE s.n > 0; \
         DELETE FROM main.exhibit_time_counts WHERE prefix = {prefix_sql}; \
         INSERT INTO main.exhibit_time_counts(prefix, level, slot, series, n) \
           SELECT {prefix_sql}, tc.level, tc.slot, m.id, tc.n FROM src.time_counts tc \
           JOIN src.description_stats s ON s.id = tc.series JOIN main.description_stats m ON m.description_id = s.description_id \
           WHERE tc.kind = 0 ORDER BY 2, 3, 4; \
         INSERT INTO main.time_counts(kind, level, slot, series, n) \
           SELECT tc.kind, tc.level, tc.slot, m.id, tc.n FROM src.time_counts tc \
           JOIN src.description_stats s ON s.id = tc.series JOIN main.description_stats m ON m.description_id = s.description_id \
           WHERE tc.kind = 0 \
           ON CONFLICT(kind, level, slot, series) DO UPDATE SET n = n + excluded.n;"
    ))?;
    conn.execute(
        "INSERT INTO main.event_fields(description_id, field, label, is_primary, n, min_id, max_id) \
         SELECT description_id, field, label, is_primary, n, min_id + ?1, max_id + ?1 FROM src.event_fields WHERE true ORDER BY id \
         ON CONFLICT(description_id, field) DO UPDATE SET n = n + excluded.n, \
           min_id = CASE WHEN min_id IS NULL THEN excluded.min_id WHEN excluded.min_id IS NULL THEN min_id ELSE min(min_id, excluded.min_id) END, \
           max_id = CASE WHEN max_id IS NULL THEN excluded.max_id WHEN excluded.max_id IS NULL THEN max_id ELSE max(max_id, excluded.max_id) END",
        [a],
    )?;
    conn.execute_batch(
        "CREATE TEMP TABLE fall_fmap(old INTEGER PRIMARY KEY, new INTEGER NOT NULL); \
         INSERT INTO temp.fall_fmap SELECT s.id, m.id FROM src.event_fields s \
           JOIN main.event_fields m ON m.description_id = s.description_id AND m.field = s.field; \
         INSERT INTO main.time_counts(kind, level, slot, series, n) \
           SELECT tc.kind, tc.level, tc.slot, f.new, tc.n FROM src.time_counts tc JOIN temp.fall_fmap f ON f.old = tc.series \
           WHERE tc.kind = 1 \
           ON CONFLICT(kind, level, slot, series) DO UPDATE SET n = n + excluded.n;",
    )?;
    // Sections of the time fields per exhibit (sorting of the timeline by time field in the viewer).
    conn.execute(
        "INSERT INTO main.event_field_parts(f, n, min_id, max_id) \
         SELECT m.new, s.n, s.min_id + ?1, s.max_id + ?1 FROM src.event_fields s JOIN temp.fall_fmap m ON m.old = s.id \
         WHERE s.n > 0 ORDER BY s.id",
        [a],
    )?;
    // Read events in the order of the source's primary key (CROSS JOIN fixes the
    // order of the loops): almost sorted inserts.
    // When rebuilding, first into a staging table, at the end once sorted (see `build_into`).
    let events_target = if stage_events {
        // A temporary table (a temporary file, see `build_into`): dropping it costs nothing,
        // in the index file its pages would have to be freed one by one.
        conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS fall_events_stage (t INTEGER, artifact_id INTEGER, f INTEGER);",
        )?;
        "temp.fall_events_stage"
    } else {
        "main.events"
    };
    conn.execute(
        &format!(
            "INSERT INTO {events_target}(t, artifact_id, f) \
             SELECT e.t, e.artifact_id + ?1, f.new FROM src.events e CROSS JOIN temp.fall_fmap f ON f.old = e.f"
        ),
        [a],
    )?;
    conn.execute_batch("DROP TABLE temp.fall_fmap;")?;
    conn.execute(
        &format!(
            "INSERT INTO main.threads(id, description_id, thread, last_ts, n, att, first_id, path, sha256, ps, ps2, pr, pr2, participants) \
             SELECT id + ?2, description_id, ?1 || '{sep}' || thread, last_ts, n, att, first_id + ?3, \
               CASE WHEN path IS NULL THEN NULL ELSE ?1 || '/' || path END, sha256, ps, ps2, pr, pr2, participants \
             FROM src.threads ORDER BY id",
            sep = crate::derived::merged_thread("", "")
        ),
        params![prefix, th, a],
    )?;
    conn.execute(
        "INSERT INTO main.thread_messages(artifact_id, thread_id) \
         SELECT artifact_id + ?1, thread_id + ?2 FROM src.thread_messages ORDER BY artifact_id",
        params![a, th],
    )?;
    conn.execute(
        "INSERT INTO main.thread_participants(thread_id, name) \
         SELECT thread_id + ?1, name FROM src.thread_participants",
        [th],
    )?;
    conn.execute(
        "INSERT INTO main.locations(artifact_id, description_id, lat, lon, t, label) \
         SELECT artifact_id + ?1, description_id, lat, lon, t, label FROM src.locations ORDER BY artifact_id",
        [a],
    )?;
    // Media types per description (tree without filters): take over from the exhibit or compute
    // (also if the duplicates were recomputed above with the groups of ADR 0072).
    if src_has_table(conn, "media_sets")? && (!groups || src_has_table(conn, "dup_groups")?) {
        conn.execute(
            "INSERT INTO main.media_sets(source, description_id, dup, mimes, n) \
             SELECT ?1, description_id, dup, mimes, n FROM src.media_sets ORDER BY description_id, dup, mimes",
            [prefix],
        )?;
    } else {
        crate::derived::media_sets(conn, "src", prefix, None, Some(a))?;
    }
    let range = |t: &str, off: i64| -> Result<Option<(i64, i64)>> {
        let (lo, hi): (Option<i64>, Option<i64>) =
            conn.query_row(&format!("SELECT min(id), max(id) FROM src.{t}"), [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        Ok(lo.zip(hi).map(|(lo, hi)| (lo + off, hi + off)))
    };
    Ok(Copied {
        artifacts: i64::try_from(n).unwrap_or(i64::MAX),
        source_files: i64::try_from(n_sf).unwrap_or(i64::MAX),
        media: i64::try_from(n_media).unwrap_or(i64::MAX),
        artifact_ids: range("artifacts", a)?,
        thread_ids: range("threads", th)?,
    })
}

/// Resolves a path from `fall.json` against the case folder.
///
/// Absolute paths are stored as written by the machine that added the exhibit, so a
/// case created on Windows (`F:\\x\\case.db`) may be opened on Linux/WSL, macOS or
/// with a different drive letter. If the path does not exist as written, try in order:
/// the WSL mount (`/mnt/f/x/case.db`), the reverse mapping on Windows, and finally the
/// longest trailing part of the path below an ancestor of the case folder (covers a
/// moved or re-lettered drive). Falls back to the path as written so error messages
/// show what `fall.json` says.
pub fn resolve_stored(dir: &Path, stored: &str) -> PathBuf {
    let direct = dir.join(stored);
    if direct.exists() {
        return direct;
    }
    let bytes = stored.as_bytes();
    let win_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let parts: Vec<&str> = stored
        .split(['\\', '/'])
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    if win_drive && !cfg!(windows) {
        let mut p = PathBuf::from("/mnt").join(parts[0][..1].to_ascii_lowercase());
        p.extend(&parts[1..]);
        if p.exists() {
            return p;
        }
    }
    if cfg!(windows) && parts.len() > 2 && stored.starts_with("/mnt/") && parts[1].len() == 1 {
        let mut p = PathBuf::from(format!("{}:\\", parts[1].to_ascii_uppercase()));
        p.extend(&parts[2..]);
        if p.exists() {
            return p;
        }
    }
    let abs_dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let skip = usize::from(win_drive);
    // At least file + parent folder, so a bare `case.db` never matches by accident.
    for k in (2..=parts.len().saturating_sub(skip)).rev() {
        let tail = &parts[parts.len() - k..];
        if tail.contains(&"..") {
            continue;
        }
        for anc in abs_dir.ancestors() {
            let mut p = anc.to_path_buf();
            p.extend(tail);
            if p.exists() {
                return p;
            }
        }
    }
    direct
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn foreign_absolute_paths_resolve_below_case_folder() {
        let root = tempfile::tempdir().unwrap();
        let fall = root.path().join("CaseData/FLOW/all");
        let case = root.path().join("CaseData/FLOW/00001/case.db");
        std::fs::create_dir_all(&fall).unwrap();
        std::fs::create_dir_all(case.parent().unwrap()).unwrap();
        std::fs::write(&case, b"x").unwrap();
        let got = resolve_stored(&fall, r"Q:\10_x\CaseData\FLOW\00001\case.db");
        assert_eq!(
            std::fs::canonicalize(got).unwrap(),
            std::fs::canonicalize(&case).unwrap()
        );
        // Unknown paths stay as written (for the error message).
        let miss = resolve_stored(&fall, r"Q:\nowhere\99999\case.db");
        assert!(!miss.exists());
    }

    /// A `fall.json` from someone else cannot name folders outside the case folder.
    #[test]
    fn open_refuses_identifiers_that_leave_the_case_folder() {
        for bad in ["..", "../x", "..\\x", "C:x", ".. ", "...", "a\u{0}b", ""] {
            assert!(!path_safe_id(bad), "{bad:?}");
        }
        for ok in ["A1", "a,b", "a · b", "Ä-3", "CON"] {
            assert!(path_safe_id(ok), "{ok}");
        }
        let d = tempfile::tempdir().unwrap();
        let f = Fall::create(d.path(), "t", None).unwrap();
        let path = manifest_path(&f.dir).unwrap();
        let mut v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        v["exhibits"] = serde_json::json!([{
            "id": "../outside", "name": "x", "case": "x/case.db", "addedMs": 0
        }]);
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        let err = Fall::open(d.path()).err().unwrap().to_string();
        assert!(err.contains("invalid exhibit identifier"), "{err}");
    }

    #[test]
    fn exhibit_ids() {
        for ok in ["A1", "Asservat 7", "iPhone_2", "Ä-3"] {
            assert!(check_exhibit_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            " A",
            "A/B",
            "a,b",
            "..",
            "CON",
            "com1",
            "x:y",
            "[deleted]",
            "a · b",
        ] {
            assert!(check_exhibit_id(bad).is_err(), "{bad}");
        }
    }

    const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id, 2 AS ts" }
fields:
  id: { from: id, type: string, key: true }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

    /// A case file with records `(source_ref, data)` of one file.
    fn case_file(path: &Path, records: &[(&str, &str)]) {
        let d = flown6_catalog::parse_yaml(YAML).unwrap();
        let _ = std::fs::remove_file(path);
        let w = crate::CaseWriter::create(path).unwrap();
        w.add_description(&d.id, 1, "abc", YAML).unwrap();
        let sf = w
            .add_source_file(&crate::writer::SourceFileRow {
                path: "data/a.db".into(),
                size: 1,
                sha256: "s".into(),
                ..Default::default()
            })
            .unwrap();
        for (source_ref, data) in records {
            w.add_artifact(&crate::writer::ArtifactRow {
                description_id: d.id.clone(),
                source_file_id: sf,
                source_ref: (*source_ref).into(),
                data: (*data).into(),
                ..Default::default()
            })
            .unwrap();
        }
        w.finish(&[&d]).unwrap();
    }

    fn target(case: &Path, data: &str) -> String {
        let c = crate::open_read_only(case).unwrap();
        c.query_row(
            "SELECT 'r:' || record_key FROM artifacts WHERE data = ?1",
            [data],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn texts(n: &Notes, target: &str) -> Vec<String> {
        let notes = n.notes(target).unwrap();
        notes.into_iter().map(|n| n.text).collect()
    }

    const ONE: &str = r#"{"id":"1"}"#;
    const TWO: &str = r#"{"id":"2"}"#;

    /// A new index built beside the open one: the annotations stay on the keys the open view shows
    /// until the new one is taken over, and one added meanwhile moves along.
    #[test]
    fn annotations_move_when_the_next_index_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let case = dir.path().join("a.db");
        case_file(&case, &[("row:0", ONE), ("row:1", TWO)]);
        let mut f = Fall::create(&dir.path().join("fall"), "t", None).unwrap();
        f.add_exhibit("A", "A", &case, None, "ann").unwrap();
        f.build_index(&mut |_| {}).unwrap();
        let (old1, old2) = (target(&f.index_path(), ONE), target(&f.index_path(), TWO));
        let state = f.index_state(&f.index_path()).unwrap();
        let n = f.notes().unwrap();
        n.add_note(&old1, "before", "ann").unwrap();
        case_file(&case, &[("rowid:7", ONE), ("rowid:8", TWO)]);
        let opts = BuildOptions {
            beside: true,
            ..Default::default()
        };
        assert_eq!(
            f.build_index_opts(&mut |_| {}, &opts).unwrap().mode,
            "rebuild"
        );
        let next = f.dir.join(INDEX_NEXT);
        assert!(next.is_file());
        assert_eq!(texts(&n, &old1), ["before"]);
        // Opening the sidecar again (another program) does not move them either.
        assert_eq!(texts(&f.notes().unwrap(), &old1), ["before"]);
        assert_eq!(crate::notes::keys_moved_from(&f.notes_path(), &state), None);
        n.add_note(&old2, "meanwhile", "ann").unwrap();
        let (new1, new2) = (target(&next, ONE), target(&next, TWO));
        assert_ne!(old1, new1);

        // While a view has the previous index open, nothing is taken over; a copy of sidecar and
        // new index has the annotation made meanwhile on its new key.
        let view = f.index_reader(true).unwrap();
        assert!(!f.settle_annotations());
        assert!(next.is_file());
        f.refresh_key_moves().unwrap();
        let copy = dir.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        std::fs::copy(&next, copy.join(INDEX)).unwrap();
        let sidecar = rusqlite::Connection::open(f.notes_path()).unwrap();
        sidecar
            .execute(
                "VACUUM INTO ?1",
                [copy.join(NOTES).to_string_lossy().as_ref()],
            )
            .unwrap();
        drop(sidecar);
        let copied = Notes::open_unbound(&copy.join(NOTES)).unwrap();
        assert_eq!(texts(&copied, &new2), ["meanwhile"]);
        assert_eq!(texts(&n, &old2), ["meanwhile"]);
        drop(view);

        assert_eq!(f.take_next_index(), f.index_path());
        assert_eq!(texts(&n, &new1), ["before"]);
        assert_eq!(texts(&n, &new2), ["meanwhile"]);
        assert!(texts(&n, &old1).is_empty() && texts(&n, &old2).is_empty());
        // A view that still shows the previous index can see it.
        assert!(crate::notes::keys_moved_from(&f.notes_path(), &state).is_some());
        // Once only.
        f.take_next_index();
        assert_eq!(texts(&n, &new1), ["before"]);
        assert!(f.settle_annotations());
    }

    /// The program ends between replacing a case file and moving the annotations: the next opening
    /// of the sidecar makes up for it and binds it to the new case file. If it ends before the
    /// replacement, nothing moves.
    #[test]
    fn interrupted_key_move_is_made_up_for() {
        let dir = tempfile::tempdir().unwrap();
        let (case, new) = (dir.path().join("case.db"), dir.path().join("new.db"));
        case_file(&case, &[("row:0", ONE)]);
        case_file(&new, &[("rowid:7", ONE)]);
        let sidecar = crate::store::default_notes(&case);
        let sha = crate::file_sha256(&case).unwrap();
        let (old_t, new_t) = (target(&case, ONE), target(&new, ONE));
        let n = Notes::open(&sidecar, &sha).unwrap();
        n.add_note(&old_t, "x", "ann").unwrap();
        let plan = |n: &Notes| {
            let (o, w) = (
                crate::open_read_only(&case).unwrap(),
                crate::open_read_only(&new).unwrap(),
            );
            crate::notes::plan_key_moves(n, &o, &w, &sha, None).unwrap()
        };
        assert_eq!(plan(&n).moves.len(), 1);
        drop(n);
        // Ended before the replacement.
        let n = Notes::open_unbound(&sidecar).unwrap();
        assert_eq!(texts(&n, &old_t), ["x"]);
        assert_eq!(plan(&n).moves.len(), 1);
        drop(n);
        // Ended after it.
        std::fs::rename(&new, &case).unwrap();
        let n = Notes::open_unbound(&sidecar).unwrap();
        assert_eq!(texts(&n, &new_t), ["x"]);
        assert!(texts(&n, &old_t).is_empty());
        assert_eq!(n.bound_case(), Some(crate::file_sha256(&case).unwrap()));
    }

    /// The search files of the case index are written through to the disk like the index.
    #[test]
    fn search_files_of_the_index_are_synced() {
        let dir = tempfile::tempdir().unwrap();
        let case = dir.path().join("a.db");
        case_file(&case, &[("row:0", ONE)]);
        let mut f = Fall::create(&dir.path().join("fall"), "t", None).unwrap();
        f.add_exhibit("A", "A", &case, None, "ann").unwrap();
        f.build_index(&mut |_| {}).unwrap();
        let synced = crate::writer::SYNCED.lock().unwrap().clone();
        let tmp = with_suffix(&f.index_path(), ".partial");
        let mut files = 0;
        for side in crate::search::all() {
            if crate::search::path(&f.index_path(), side).is_file() {
                files += 1;
                assert!(
                    synced.contains(&crate::search::path(&tmp, side)),
                    "{synced:?}"
                );
            }
        }
        assert!(files > 0);
    }

    /// Readable records whose source file is lost are kept and named, those whose description is
    /// lost go and are named, as are tables lost as a whole; such a salvage is not lossless.
    #[test]
    fn salvage_reports_orphans_and_lost_tables() {
        let dir = tempfile::tempdir().unwrap();
        let salvage = |sql: &str| {
            let case = dir.path().join("a.db");
            case_file(&case, &[("row:0", ONE), ("row:1", TWO)]);
            let c = Connection::open(&case).unwrap();
            c.execute_batch(&format!("PRAGMA foreign_keys = OFF; {sql}"))
                .unwrap();
            drop(c);
            let mut rescue = Rescue::new(&dir.path().join("fall"), None);
            let (_, summary, lossless) = rescue.salvage("A", &case).unwrap();
            (summary, lossless)
        };
        let (summary, lossless) = salvage("");
        assert!(lossless, "{summary}");
        let (summary, lossless) = salvage("DELETE FROM source_files;");
        assert!(!lossless);
        assert!(
            summary.ends_with(". Kept without source file: 2 records"),
            "{summary}"
        );
        let (summary, lossless) = salvage("DELETE FROM descriptions;");
        assert!(!lossless);
        assert!(
            summary.ends_with(
                "Discarded because what they belong to is lost: 2 records, 0 media links"
            ),
            "{summary}"
        );
        let (summary, lossless) = salvage("DROP TABLE artifact_media;");
        assert!(!lossless, "{summary}");
    }

    /// Case file with two files that each gave a record with the same reference; both source file
    /// rows are lost.
    fn case_without_sources(path: &Path) -> Vec<String> {
        let d = flown6_catalog::parse_yaml(YAML).unwrap();
        let w = crate::CaseWriter::create(path).unwrap();
        w.add_description(&d.id, 1, "abc", YAML).unwrap();
        for (name, data) in [("a", ONE), ("b", TWO)] {
            let sf = w
                .add_source_file(&crate::writer::SourceFileRow {
                    path: format!("data/{name}.db"),
                    size: 1,
                    sha256: name.repeat(64),
                    ..Default::default()
                })
                .unwrap();
            w.add_artifact(&crate::writer::ArtifactRow {
                description_id: d.id.clone(),
                source_file_id: sf,
                source_ref: "row:0".into(),
                data: data.into(),
                ..Default::default()
            })
            .unwrap();
        }
        w.finish(&[&d]).unwrap();
        let c = Connection::open(path).unwrap();
        let keys = record_keys(&c);
        c.execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM source_files;")
            .unwrap();
        keys
    }

    fn record_keys(c: &Connection) -> Vec<String> {
        c.prepare("SELECT record_key FROM artifacts ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    }

    /// (path, sha256, md5, size, hash note, data) of the records with their source file.
    fn with_source(c: &Connection) -> Vec<(String, String, String, i64, String, String)> {
        c.prepare(
            "SELECT s.path, s.sha256, s.md5, s.size, coalesce(s.hash_note, ''), a.data FROM artifacts a \
             JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
    }

    /// Records whose source file is lost stay in the salvaged copy, in the case index and in a
    /// merged case file: one marked placeholder per lost file, no hash, keys that are stable and
    /// do not collide.
    #[test]
    fn records_without_source_file_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let case = dir.path().join("a.db");
        let keys = case_without_sources(&case);
        let mut rescue = Rescue::new(&dir.path().join("rescue"), None);
        let (copy, summary, _) = rescue.salvage("A", &case).unwrap();
        assert!(
            summary.ends_with(". Kept without source file: 2 records"),
            "{summary}"
        );
        let row = |path: &str, data: &str| {
            assert!(crate::is_unknown_source(path, ""));
            (
                path.to_string(),
                String::new(),
                String::new(),
                0,
                crate::UNKNOWN_SOURCE_NOTE.to_string(),
                data.to_string(),
            )
        };
        let c = crate::open_read_only(&copy).unwrap();
        assert_eq!(
            with_source(&c),
            [
                row("[source file unknown]/1", ONE),
                row("[source file unknown]/2", TWO)
            ]
        );
        // In the exhibit itself the records keep their keys, and with them their annotations.
        assert_eq!(record_keys(&c), keys);
        let n: i64 = c
            .query_row("SELECT sum(n) FROM description_stats", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
        drop(c);

        let below = [
            row("A/[source file unknown]/1", ONE),
            row("A/[source file unknown]/2", TWO),
        ];
        let mut index_keys = vec![];
        for round in ["1", "2"] {
            let mut f = Fall::create(&dir.path().join(round), "t", None).unwrap();
            f.add_exhibit("A", "A", &copy, None, "ann").unwrap();
            f.build_index(&mut |_| {}).unwrap();
            let c = crate::open_read_only(&f.index_path()).unwrap();
            assert_eq!(with_source(&c), below);
            let k = record_keys(&c);
            assert_ne!(k[0], k[1]);
            index_keys.push(k);
        }
        assert_eq!(index_keys[0], index_keys[1]);

        // Merging reads the damaged case file directly.
        let out = dir.path().join("merged.db");
        let other = dir.path().join("b.db");
        case_file(&other, &[("row:0", ONE)]);
        let sources = [("A", &case), ("B", &other)].map(|(name, case)| crate::merge::Source {
            name: name.into(),
            case: case.clone(),
        });
        let r = crate::merge::merge(&sources, &out, &mut |_| {}).unwrap();
        assert_eq!(r.artifacts, 3);
        assert!(
            r.warnings
                .iter()
                .any(|w| w.starts_with("A: kept without source file: 2 records")),
            "{:?}",
            r.warnings
        );
        let c = crate::open_read_only(&out).unwrap();
        assert_eq!(with_source(&c)[..2], below);
        assert_eq!(record_keys(&c)[..2], index_keys[0]);
    }

    /// The placeholder never takes a path that exists, and an older schema without hash notes
    /// takes it too.
    #[test]
    fn placeholder_of_an_older_case_file() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE source_files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, \
               size INTEGER NOT NULL, sha256 TEXT NOT NULL, md5 TEXT NOT NULL); \
             CREATE TABLE artifacts (id INTEGER PRIMARY KEY, source_file_id INTEGER NOT NULL); \
             CREATE TABLE media (sha256 TEXT PRIMARY KEY, source_file_id INTEGER); \
             INSERT INTO source_files VALUES (1, '[source file unknown]/7', 3, 'h', ''); \
             INSERT INTO artifacts VALUES (1, 7), (2, 7), (3, 1);",
        )
        .unwrap();
        assert_eq!(crate::derived::keep_without_source(&c).unwrap(), 2);
        assert_eq!(crate::derived::keep_without_source(&c).unwrap(), 0);
        let path: String = c
            .query_row("SELECT path FROM source_files WHERE id = 7", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(path, "[source file unknown]/7.2");
        assert!(crate::is_unknown_source(&path, ""));
        assert!(!crate::is_unknown_source("[source file unknown]/7", "h"));
        assert!(!crate::is_unknown_source("x[source file unknown]/7", ""));
        assert!(!crate::is_unknown_source("[source file unknown]", ""));
    }

    #[test]
    fn key_keeps_number() {
        let base = crate::record_key("d", "A/p", "r");
        assert_eq!(fall_key("d", "A/p", "r", Some("x")), base);
        assert_eq!(
            fall_key("d", "A/p", "r", Some("abc.3")),
            format!("{base}.3")
        );
    }
}
