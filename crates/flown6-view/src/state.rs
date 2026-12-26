//! Runtime state of the viewer: case file (read-only, pool of connections, sidecar attached
//! read-only as `notes`), sidecar writer, catalog, derived structures, media store,
//! optional image and hash set. The case file's SHA-256 is computed in the background.

use crate::cache::Lru;
use crate::catalog::CaseCatalog;
use crate::derived::Derived;
use crate::pool::Pool;
use crate::{ViewError, ViewOptions};
use flown6_case::fall::IndexPlan;
use flown6_case::notes::Notes;
use flown6_image::ImageSource;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

pub struct NotesState {
    pub path: PathBuf,
    /// false: the sidecar could not be created; notes live in a temporary file.
    pub persistent: bool,
    /// Binding and warning are only settled once the case file's hash is computed.
    pub status: RwLock<NotesStatus>,
}

#[derive(Clone, Default)]
pub struct NotesStatus {
    pub bound_case: Option<String>,
    pub warning: Option<String>,
}

/// SHA-256 of the case file. It is computed in the background on opening (for large cases this takes
/// seconds); the UI shows it as soon as it is settled. Only the real hash of the file is shown,
/// never a cached one.
#[derive(Default)]
pub struct CaseHash {
    state: Mutex<HashState>,
    ready: Condvar,
}

#[derive(Clone, Default)]
pub enum HashState {
    #[default]
    Pending,
    Ready(String),
    Failed(String),
}

impl CaseHash {
    pub fn get(&self) -> HashState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, s: HashState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = s;
        self.ready.notify_all();
    }

    /// Waits until the hash is settled (reports, tests).
    pub fn wait(&self) -> Result<String, String> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match &*g {
                HashState::Ready(h) => return Ok(h.clone()),
                HashState::Failed(e) => return Err(e.clone()),
                HashState::Pending => {
                    g = self.ready.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

/// State of the case file on opening (hardening): damaged, salvaged, only partly readable.
/// The UI shows `problems` and `notes` as a notice; data stays read-only.
#[derive(Clone, Default, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseHealth {
    /// Restricted mode: parts are missing or not readable.
    pub degraded: bool,
    /// A salvaged copy is open (everything readable from the damaged case file).
    pub salvaged: bool,
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

impl CaseHealth {
    /// One sentence for the notice in the UI; `None` without findings.
    pub fn message(&self) -> Option<String> {
        if self.problems.is_empty() && self.notes.is_empty() {
            return None;
        }
        let mut parts = vec![];
        if self.salvaged {
            parts.push(
                "Case file damaged: a salvaged copy is open (read-only, incomplete).".to_string(),
            );
        } else if self.degraded {
            parts.push("The case file is only partly readable.".to_string());
        }
        parts.extend(self.problems.iter().take(6).cloned());
        parts.extend(self.notes.iter().take(6).cloned());
        Some(parts.join(" "))
    }
}

const CORRUPT_NOTE: &str = "Damaged pages were found in the case file while reading";

/// Case files for which a query hit a damaged page: on the next opening in the
/// same process they are salvaged right away.
static KNOWN_DAMAGED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Remembers `case` as damaged (see [`KNOWN_DAMAGED`]).
pub fn mark_damaged(case: &Path) {
    let mut g = KNOWN_DAMAGED.lock().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|p| p == case) {
        g.push(case.to_path_buf());
    }
}

fn known_damaged(case: &Path) -> bool {
    KNOWN_DAMAGED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|p| p == case)
}

/// Marks the lost source files in the salvaged copy `db`; number of records kept by it.
fn keep_without_source(db: &Path) -> flown6_case::Result<usize> {
    let c = rusqlite::Connection::open(db)?;
    flown6_case::untrusted_schema(&c)?;
    let tx = c.unchecked_transaction()?;
    let n = flown6_case::derived::keep_without_source(&tx)?;
    tx.commit()?;
    Ok(n)
}

/// Checks the case file and salvages it into a temporary copy if needed. Returns the path that
/// is read from, the copy (keeps it alive) and the findings. Not readable (no SQLite,
/// nothing to salvage): error as before.
fn prepare_case_db(
    case: &Path,
) -> Result<(PathBuf, Option<tempfile::TempDir>, CaseHealth), ViewError> {
    use flown6_case::recover;
    let checked = flown6_case::check_case(case);
    if let Err(flown6_case::CaseError::NotACase(m)) = &checked
        && !case.is_file()
    {
        return Err(ViewError::Case(flown6_case::CaseError::NotACase(m.clone())));
    }
    let d = recover::diagnose(case);
    let mut h = CaseHealth {
        degraded: d.immutable || d.schema.is_some_and(|v| v > flown6_case::SCHEMA_VERSION),
        salvaged: false,
        problems: d.problems.clone(),
        notes: d.notes.clone(),
    };
    let damaged = known_damaged(case);
    if !d.needs_salvage() && !damaged {
        if let Err(e) = checked
            && !matches!(e, flown6_case::CaseError::TooNew { .. })
        {
            return Err(e.into());
        }
        return Ok((case.to_path_buf(), None, h));
    }
    if damaged && h.problems.is_empty() {
        h.problems
            .push("Damaged pages were found while reading.".into());
    }
    let tmp = tempfile::Builder::new()
        .prefix("flown6-salvage-")
        .tempdir()?;
    let out = tmp.path().join("case.db");
    match recover::salvage(case, &out, &|| false) {
        Ok(rep) => {
            h.degraded = true;
            h.salvaged = true;
            h.notes.insert(0, format!("Salvage: {}.", rep.summary()));
            // Records whose source file is lost stay visible (ADR 0065).
            match keep_without_source(&out) {
                Ok(0) => {}
                Ok(n) => h
                    .notes
                    .insert(1, format!("Kept without source file: {n} records.")),
                Err(e) => h.notes.insert(
                    1,
                    format!(
                        "Records whose source file is lost could not be kept and are missing: {e}"
                    ),
                ),
            }
            Ok((out, Some(tmp), h))
        }
        Err(e) => {
            let base = match checked {
                Err(c) => c.to_string(),
                Ok(_) => "Case file damaged".to_string(),
            };
            Err(ViewError::Input(format!(
                "{base}. {} Salvage not possible: {e}",
                d.problems.join(" ")
            )))
        }
    }
}

/// Case with several exhibits (ADR 0033): folder and description. `case_path` is then the
/// case index.
pub struct FallInfo {
    pub dir: PathBuf,
    pub manifest: flown6_case::fall::Manifest,
    /// Binding of the sidecar (`fall:<id>`).
    pub binding: String,
    /// Changes to the case by another program while it is open ([`AppState::case_changed`]).
    pub watch: FallWatch,
}

/// Identity of a file: device and inode on Unix (a file renamed over it is another file),
/// creation time elsewhere. Size and modification time are not used for the index: recording a
/// new modification time of an exhibit writes into the index without changing its content.
fn file_identity(p: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(p).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let t = m
            .created()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((t.as_secs(), u64::from(t.subsec_nanos())))
    }
}

/// Size and modification time of a file (has `fall.json` been written?).
fn file_stamp(p: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// The case folder as it was opened: another program (FLOW's case list, `flowN6 fall add` or
/// `remove`, a second viewer) may add or remove exhibits or replace the case index meanwhile.
/// Then the open view no longer matches the case on disk: record IDs and exhibit identifiers may
/// mean something else, and annotations written now could land on the wrong record.
pub struct FallWatch {
    manifest_stamp: Option<(u64, std::time::SystemTime)>,
    /// Exhibits as opened: identifier and case file.
    exhibits: Vec<(String, String)>,
    /// The index file opened and its identity.
    index: PathBuf,
    index_id: Option<(u64, u64)>,
    /// State of the opened index, the sidecar, and whether the annotations had moved on from this
    /// state before ([`flown6_case::notes::keys_moved_from`]).
    index_state: Option<String>,
    sidecar: PathBuf,
    moved_before: Option<String>,
    /// A background build of this program writes the next state beside the open index: that is
    /// no change by another program (its banner offers to load it).
    pub own_build: AtomicBool,
    /// The index file that build has finished ([`FallWatch::built`]).
    own_next: Mutex<Option<(u64, u64)>>,
    /// Last check (checks are cheap but may hit a slow drive) and its finding, which sticks.
    last: Mutex<(Option<std::time::Instant>, Option<String>)>,
}

impl FallWatch {
    fn new(f: &flown6_case::fall::Fall, index: &Path) -> FallWatch {
        let index_state = f.index_state(index);
        let sidecar = f.notes_path();
        FallWatch {
            moved_before: index_state
                .as_deref()
                .and_then(|s| flown6_case::notes::keys_moved_from(&sidecar, s)),
            index_state,
            sidecar,
            own_next: Mutex::new(None),
            manifest_stamp: file_stamp(&f.dir.join(flown6_case::fall::MANIFEST)),
            exhibits: f
                .manifest
                .exhibits
                .iter()
                .map(|e| (e.id.clone(), e.case.clone()))
                .collect(),
            index: index.to_path_buf(),
            index_id: file_identity(index),
            own_build: AtomicBool::new(false),
            last: Mutex::new((None, None)),
        }
    }

    /// The background build of this program is done: `index` is its next state. Any other index is
    /// from now on again a change by another program.
    pub fn built(&self, index: &Path) {
        *self.own_next.lock().unwrap_or_else(|e| e.into_inner()) = file_identity(index);
        self.own_build.store(false, Ordering::Relaxed);
    }

    /// Have the annotations moved to the record keys of another index? One written from this view
    /// now would keep a key that means nothing there, or another record.
    fn keys_moved(&self) -> bool {
        self.index_state.as_deref().is_some_and(|s| {
            flown6_case::notes::keys_moved_from(&self.sidecar, s) != self.moved_before
        })
    }

    /// `Some(reason)` once the case on disk differs from the opened one.
    fn check(&self, dir: &Path) -> Option<String> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.1.is_some()
            || last
                .0
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(2))
        {
            return last.1.clone();
        }
        last.0 = Some(std::time::Instant::now());
        let manifest = dir.join(flown6_case::fall::MANIFEST);
        let mut why = None;
        if file_stamp(&manifest) != self.manifest_stamp
            && let Ok(f) = flown6_case::fall::Fall::open(dir)
        {
            let now: Vec<(String, String)> = f
                .manifest
                .exhibits
                .iter()
                .map(|e| (e.id.clone(), e.case.clone()))
                .collect();
            if now != self.exhibits {
                why = Some("exhibits were added or removed".to_string());
            }
        }
        if why.is_none() && !self.own_build.load(Ordering::Relaxed) {
            let current = flown6_case::fall::Fall::open(dir)
                .map(|f| f.current_index())
                .unwrap_or_else(|_| self.index.clone());
            let id = file_identity(&current);
            let own = *self.own_next.lock().unwrap_or_else(|e| e.into_inner());
            if (current != self.index || id != self.index_id) && (own.is_none() || id != own) {
                why = Some("its case index was replaced".to_string());
            }
        }
        // Also when it is this program's own next state, once it was taken over.
        if why.is_none() && self.keys_moved() {
            why = Some("its case index was replaced".to_string());
        }
        last.1 = why.clone();
        why
    }
}

pub struct AppState {
    pub case_path: PathBuf,
    /// The file actually opened: the case file or, if it is missing, its `.partial`. Its hash
    /// is shown.
    pub source_path: PathBuf,
    /// What is read from: `source_path` or its salvaged copy ([`CaseHealth::salvaged`]).
    pub db_path: PathBuf,
    /// Findings on opening and later (queries hitting damaged pages).
    pub health: RwLock<CaseHealth>,
    /// Keeps the salvaged copy alive.
    pub _salvage_tmp: Option<tempfile::TempDir>,
    /// Set if a case folder is open.
    pub fall: Option<FallInfo>,
    /// Reader lock of the case index: while it is open here, no build writes into it in place.
    pub _index_reader: Option<flown6_case::fall::FallLock>,
    pub hash: Arc<CaseHash>,
    /// SHA-256 of the case file as recorded in the run report (`run.json` › `case.sha256`) when the
    /// case file was written. Compared with [`AppState::hash`] once that is computed: a mismatch
    /// means the file was changed or damaged after processing. `None` without a matching run report
    /// (case folder, `.partial`, run report of a different file).
    pub expected_sha256: Option<String>,
    /// `expected_sha256` comes from a legacy folder-wide `run.json` (case file not named
    /// `case.db`): it counts only if it records the very hash of the case file; otherwise it is the
    /// report of another case file of the same name ([`AppState::expected_case_sha256`]).
    pub expected_legacy: bool,
    pub pool: Pool,
    pub notes: Arc<Mutex<Notes>>,
    pub notes_state: Arc<NotesState>,
    /// Keeps the temporary sidecar file alive if the case directory is write-protected.
    pub _notes_tmp: Option<tempfile::TempDir>,
    pub catalog: CaseCatalog,
    /// Derived structures (schema ≥ 5); `None` = compute live.
    pub derived: Option<Derived>,
    pub store: PathBuf,
    /// All media stores (for a case one per exhibit); `store` is the first.
    pub stores: Vec<PathBuf>,
    /// The same stores for reading: folder or ZIP (ADR 0036).
    pub media_stores: Vec<flown6_case::store::MediaStore>,
    pub image: Option<Box<dyn ImageSource>>,
    pub image_path: Option<PathBuf>,
    pub catalog_root: Option<PathBuf>,
    pub hashset: HashSet<String>,
    pub hashset_sources: Vec<PathBuf>,
    /// Random value per server start: "show for this session" applies only until restart.
    pub session: String,
    /// Author when the request names nobody ([`crate::api::Actor`]): the user of this machine.
    /// Handlers take the author from the request, never from here.
    pub default_author: String,
    /// Configuration folder (reviewer, outbox and snapshot of the verification, ADR 0024).
    pub config_dir: Option<PathBuf>,
    /// Increases with every change that changes responses (sidecar, case hash); ETags and caches.
    revision: Arc<AtomicU64>,
    /// Raised by every change except annotations (tags, comments, bookmarks): the key of a
    /// cached query whose SQL does not read the sidecar ([`AppState::cache_key`]). Tagging a
    /// record then keeps counts, histograms, sort orders and seek anchors of queries that do not
    /// filter by annotations.
    data_revision: AtomicU64,
    pub cache: Lru,
    /// `descriptions` of `/api/meta` (descriptions with counters): immutable while the
    /// case is open, and with hundreds of descriptions the largest part of the response.
    pub meta_descriptions: std::sync::OnceLock<Arc<Vec<u8>>>,
    pub id_lists: crate::cache::IdLists,
    /// Seek anchors for deep pages of time-sorted lists.
    pub anchors: crate::anchors::AnchorCache,
    /// Full order of a data-field sort computed in the background ([`crate::full_sort`]).
    pub full_sorts: crate::full_sort::FullSorts,
    /// The shared state itself (set by [`AppState::open_shared`]): background work started from
    /// a request holds it only while it runs.
    pub me: std::sync::OnceLock<std::sync::Weak<AppState>>,
    /// Files hit by a list with the effect "Block" (ADR 0019).
    pub list_blocked: RwLock<HashSet<String>>,
    /// Running matchings of list matching.
    pub list_jobs: crate::lists_api::Jobs,
    /// Tagging all hits of a query (`/api/annotate/query`).
    pub annotate_jobs: crate::api::QueryJobs,
    /// Similarity index (PDQ, ADR 0019).
    pub sim: crate::similarity_api::SimState,
    /// File list for the file system view.
    pub files: crate::files::FilesState,
    /// Relations: facts and graphs of the last queries (ADR 0030).
    pub relations: crate::relations::RelState,
    /// Verification jobs started from the viewer and their findings ([`crate::verify_jobs`]).
    pub verify: crate::verify_jobs::VerifyState,
    /// Database copies and answers of the source panel (`/api/artifacts/{id}/raw`), kept between
    /// clicks: a click through the rows of one database copies it once.
    pub raw_cache: flown6_engine::raw::RawCache,
    /// Ends the background work when the case is closed.
    pub(crate) stop: Arc<AtomicBool>,
}

/// Whether `sidecar` lies in a handed-over package: a `SHA256SUMS.txt` in one of the three
/// folders above it ([`crate::portable::MANIFEST_FILE`]) that lists files of the sidecar's folder
/// (the case it belongs to). A checksum file of something else (e.g. of evidence lying next to
/// the case) does not count.
fn in_handover_package(sidecar: &Path) -> bool {
    let abs = std::path::absolute(sidecar).unwrap_or_else(|_| sidecar.to_path_buf());
    let Some(folder) = abs.parent() else {
        return false;
    };
    folder.ancestors().take(3).any(|d| {
        let manifest = d.join(crate::portable::MANIFEST_FILE);
        let small = std::fs::metadata(&manifest).is_ok_and(|m| m.is_file() && m.len() <= 64 << 20);
        let (true, Ok(rel)) = (small, folder.strip_prefix(d)) else {
            return false;
        };
        let prefix = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            return false;
        };
        text.lines().any(|l| match l.split_once("  ") {
            Some((_, file)) if prefix.is_empty() => !file.contains('/'),
            Some((_, file)) => file
                .strip_prefix(prefix.as_str())
                .and_then(|r| r.strip_prefix('/'))
                .is_some_and(|r| !r.contains('/')),
            None => false,
        })
    })
}

/// Every case opened in this process ([`AppState::open_shared`]), for [`settle_for_exit`].
static OPEN_STATES: Mutex<Vec<std::sync::Weak<AppState>>> = Mutex::new(Vec::new());

/// Before the program ends (Ctrl+C, SIGTERM, closing the window): ends the background work of
/// every open case, closes its idle query connections and returns its sidecar to one plain
/// file ([`Notes::settle`]). Background threads may still hold a case at that moment, so
/// dropping it is not enough: the tags written last would stay in `*.notes.db-wal`, and a
/// handed-over case would show as changed although nobody touched it (ADR 0079). Waits up to
/// `wait` for query connections still in use.
pub fn settle_for_exit(wait: std::time::Duration) {
    let states: Vec<Arc<AppState>> = OPEN_STATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect();
    let until = std::time::Instant::now() + wait;
    for st in states {
        st.stop.store(true, Ordering::SeqCst);
        st.verify.cancel_all();
        loop {
            st.pool.close_idle();
            let done = match st.notes.try_lock() {
                Ok(mut n) => n.settle(),
                Err(_) => false,
            };
            if done || std::time::Instant::now() >= until {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.verify.cancel_all();
    }
}

impl AppState {
    pub fn open(opts: &ViewOptions) -> Result<AppState, ViewError> {
        // Before the process's first connection (otherwise without effect).
        crate::pool::tune_sqlite();
        // Case folder (ADR 0033): update the index, then open like a case file.
        let fall = if flown6_case::fall::is_fall(&opts.case) {
            let f = flown6_case::fall::Fall::open(&opts.case)?;
            if f.manifest.exhibits.is_empty() {
                return Err(ViewError::Input(format!(
                    "The case “{}” has no exhibits yet",
                    f.manifest.name
                )));
            }
            // Case folder on read-only media: nothing can be updated there. The index the folder
            // has is opened as it is, with a notice, instead of failing.
            let mut read_only: Option<String> = None;
            // The plan is computed once here (it may hash copied exhibits, seconds each).
            let plan = f.index_plan();
            let has_index = f.current_index().is_file();
            let stale_ok = |f: &flown6_case::fall::Fall| {
                f.current_index().is_file()
                    && !matches!(f.index_plan(), flown6_case::fall::IndexPlan::Fresh)
            };
            let writable = f.writable();
            if !opts.stale_index && has_index && !writable && plan != IndexPlan::Fresh {
                read_only = Some(match &plan {
                    IndexPlan::Rebuild(why) => why.clone(),
                    _ => "exhibits were added".into(),
                });
            }
            if !has_index && !writable {
                return Err(ViewError::Input(format!(
                    "The case “{}” has no case index, and its folder is read-only, so none can be built. Copy the case folder to a writable drive to open it.",
                    f.manifest.name
                )));
            }
            // Never replace an existing index unasked: for large cases the rebuild takes hours
            // (and a build of another version would rebuild a newer index for an older one).
            // A half-appended index (interrupted update) is no previous state worth keeping:
            // it is rebuilt without asking.
            if opts.stale_index || read_only.is_some() {
                if !has_index {
                    return Err(ViewError::Input(format!(
                        "The case “{}” has no case index yet",
                        f.manifest.name
                    )));
                }
            } else if let IndexPlan::Rebuild(why) = &plan
                && has_index
                && !f.append_interrupted()
                && !opts.rebuild_index
                && std::env::var(crate::REBUILD_INDEX_ENV).as_deref() != Ok("1")
            {
                let (name, index) = (&f.manifest.name, f.current_index());
                let path = index.display();
                return Err(ViewError::Input(format!(
                    "The case index of “{name}” must be rebuilt ({why}). For large cases this \
                     takes hours and replaces {path}. Confirm it when opening the case, or run \
                     `flowN6 view --rebuild-index` or `flowN6 fall index`."
                )));
            }
            let warnings = if opts.stale_index || read_only.is_some() {
                vec![]
            } else {
                match f.build_index(&mut |_| {}) {
                    Ok(r) => r.warnings,
                    // Became read-only meanwhile, or the drive refuses writes the probe did not
                    // hit (locks, journal): show the index that is there.
                    Err(e) if stale_ok(&f) && !f.writable() => {
                        read_only = Some(e.to_string());
                        vec![]
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            Some((f, warnings, read_only))
        } else {
            None
        };
        // Registered as reader before the index is opened. The previous index shown during a
        // background build does not wait for an append running in place (it cannot be read
        // meanwhile); the case is then shown once the build is done.
        let index_reader = match &fall {
            Some((f, _, ro)) => Some(
                f.index_reader(!opts.stale_index && ro.is_none())
                    .map_err(|e| ViewError::Input(e.to_string()))?,
            ),
            None => None,
        };
        let case_path = match &fall {
            // Opening applies a new state that is ready beside the previous index.
            Some((f, _, _)) => f.take_next_index(),
            None => opts.case.clone(),
        };
        let notes_path = match &fall {
            Some((f, _, _)) => f.notes_path(),
            None => opts
                .notes
                .clone()
                .unwrap_or_else(|| flown6_case::store::default_notes(&case_path)),
        };
        // `.partial`: interrupted writing; if the case file is missing, the partial file is opened.
        let partial = {
            let mut p = case_path.as_os_str().to_owned();
            p.push(".partial");
            PathBuf::from(p)
        };
        let read_from = if !case_path.exists() && partial.is_file() {
            partial.clone()
        } else {
            case_path.clone()
        };
        let (db_path, salvage_tmp, mut health) = if let Some((_, _, ro)) = &fall {
            flown6_case::check_case(&case_path)?;
            let mut h = CaseHealth::default();
            if let Some(why) = ro {
                h.notes.push(format!(
                    "The case folder is read-only and its case index could not be updated ({why}); the existing case index is shown as it is and may lack exhibits or changes. Copy the case folder to a writable drive to update it."
                ));
            }
            // Shown only where it cannot be rebuilt (read-only folder) or while it is.
            if let Some((f, _, _)) = &fall
                && f.append_interrupted()
            {
                h.degraded = true;
                h.problems.push(
                    "The case index is incomplete: an earlier update of it was interrupted. Records of the exhibits added last may be missing or partly there until it is rebuilt.".into(),
                );
            }
            (case_path.clone(), None, h)
        } else {
            prepare_case_db(&read_from)?
        };
        if read_from == partial {
            health.degraded = true;
            health.problems.insert(
                0,
                format!(
                    "Only the unfinished {} exists (writing was interrupted).",
                    partial.display()
                ),
            );
        }
        // Sidecar before the connections: they attach it. It is bound as soon as the hash
        // is settled.
        let (notes, path, persistent, tmp, mut open_warning) = match open_sidecar_waiting(
            &notes_path,
        ) {
            Ok(n) => (n, notes_path, true, None, None),
            Err(e) => {
                let dir = tempfile::tempdir()?;
                let p = dir.path().join("case.notes.db");
                // An existing sidecar that cannot be written (read-only medium, write-protected
                // folder or file): a copy of it is opened, so the tags, comments, lists and the
                // activity log already there stay visible. New ones go into the copy.
                let from_copy = (notes_path.is_file() && copy_sidecar(&notes_path, &p).is_ok())
                    .then(|| Notes::open_unbound(&p).ok())
                    .flatten();
                let copied = from_copy.is_some();
                let n = match from_copy {
                    Some(n) => n,
                    None => {
                        for s in ["", "-wal", "-shm"] {
                            let _ = std::fs::remove_file(suffixed(&p, s));
                        }
                        Notes::open_unbound(&p)?
                    }
                };
                let warning = if copied {
                    format!(
                        "The sidecar {} cannot be written ({e}); the existing tags, comments and activity are shown, new ones last only until the program is closed.",
                        notes_path.display()
                    )
                } else {
                    format!(
                        "The sidecar {} cannot be created ({e}); tags and notes last only until the program is closed.",
                        notes_path.display()
                    )
                };
                (n, p, false, Some(dir), Some(warning))
            }
        };
        // Several people may tag at once (case node, server): write-ahead log where the drive
        // allows it.
        // Not in a handed-over package (ADR 0032): switching the journal mode alone rewrites
        // the file header, and the package check would report the sidecar as changed by the
        // recipient although nobody tagged anything. One viewer per package needs no log.
        let mut notes = notes;
        notes.concurrent(
            flown6_engine::resources::on_local_disk(&path) && !in_handover_package(&path),
        );
        let (pool, conn) = Pool::new(db_path.clone(), path.clone(), crate::pool::default_size())?;
        // Exhibits whose case file did not match its run report when it was taken into the case
        // index, or that are in it twice: on every opening, not only after "Verify exhibits".
        if let Some((f, _, _)) = &fall {
            let sources = flown6_case::meta(&conn, "sources")
                .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
                .unwrap_or_default();
            for (problem, s) in flown6_case::fall::source_findings(f, &sources) {
                if problem {
                    health.problems.push(s);
                } else {
                    health.notes.push(s);
                }
            }
        }
        // Catalog and derived structures: errors (damaged tables) restrict instead of
        // preventing the opening.
        let mut catalog = match CaseCatalog::load(&conn) {
            Ok(c) => c,
            Err(e) => {
                health.degraded = true;
                health
                    .problems
                    .push(format!("Descriptions not readable ({e})."));
                CaseCatalog::load_lenient(&conn)
            }
        };
        let derived = if opts.live {
            catalog.derived = false;
            catalog.used = None;
            catalog.desc_counts = None;
            catalog.file_once_table = false;
            // The content filter as a scan with `LIKE` over every record, too.
            catalog.content_index = None;
            None
        } else {
            match Derived::load(&conn) {
                Ok(d) => d,
                Err(e) => {
                    // Without counters and timeline from the run: compute live.
                    health.degraded = true;
                    health.notes.push(format!(
                        "Derived structures not readable ({e}); counters are computed live."
                    ));
                    catalog.derived = false;
                    catalog.used = None;
                    catalog.desc_counts = None;
                    catalog.file_once_table = false;
                    None
                }
            }
        };
        pool.put(conn);

        if let Some((_, w, _)) = &fall
            && !w.is_empty()
        {
            open_warning = Some(join_warning(open_warning, &w.join(" ")));
        }
        let stores: Vec<PathBuf> = match &fall {
            Some((f, _, _)) => f
                .manifest
                .exhibits
                .iter()
                .map(|e| flown6_case::store::default_store(&f.case_path(e)))
                .collect(),
            None => vec![
                opts.store
                    .clone()
                    .unwrap_or_else(|| flown6_case::store::default_store(&case_path)),
            ],
        };
        let store = stores.first().cloned().unwrap_or_default();
        let fall_images: Vec<(String, PathBuf)> = match &fall {
            Some((f, _, _)) => f
                .manifest
                .exhibits
                .iter()
                .filter_map(|e| f.image_path(e).map(|p| (e.id.clone(), p)))
                .collect(),
            None => vec![],
        };
        let image = if fall.is_some() {
            (!fall_images.is_empty()).then(|| {
                Box::new(flown6_image::prefixed::PrefixedImages::new(
                    fall_images,
                    opts.keys.clone(),
                )) as Box<dyn ImageSource>
            })
        } else {
            match &opts.image {
                Some(p) => match flown6_image::open_image_with(p, &opts.keys) {
                    Ok(i) => Some(i),
                    // Encrypted image without a matching key: open the case anyway, just without
                    // raw data from the image (ADR 0023).
                    Err(
                        e @ (flown6_image::ImageError::Encrypted(_)
                        | flown6_image::ImageError::KeyRejected(_)),
                    ) => {
                        let w = format!("Image not opened: {e}");
                        open_warning = Some(join_warning(open_warning, &w));
                        None
                    }
                    Err(e) => return Err(ViewError::Image(e.to_string())),
                },
                None => None,
            }
        };
        let (hashset, hashset_sources) = match &fall {
            // Hash sets of the case (`fall.hashset.txt`) and of all exhibits.
            Some((f, _, _)) => {
                let mut set = HashSet::new();
                let mut sources = vec![];
                let (s, p) = load_hashsets(&f.dir.join("fall.db"), opts.hashset.as_deref())?;
                set.extend(s);
                sources.extend(p);
                for e in &f.manifest.exhibits {
                    let (s, p) = load_hashsets(&f.case_path(e), None)?;
                    set.extend(s);
                    sources.extend(p);
                }
                (set, sources)
            }
            None => load_hashsets(&case_path, opts.hashset.as_deref())?,
        };
        let author = opts
            .author
            .clone()
            .or_else(|| std::env::var("USER").ok())
            .or_else(|| std::env::var("USERNAME").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Examiner".into());
        // Case: the sidecar belongs to the case and is bound immediately (without waiting for the hash).
        let initial = match &fall {
            Some((f, _, _)) => {
                let s = bind_fall_notes(&notes, &path, &f.binding());
                NotesStatus {
                    bound_case: s.bound_case,
                    warning: match (open_warning, s.warning) {
                        (Some(a), Some(b)) => Some(format!("{a} {b}")),
                        (a, b) => a.or(b),
                    },
                }
            }
            None => NotesStatus {
                bound_case: None,
                warning: open_warning,
            },
        };
        let notes_state = Arc::new(NotesState {
            path,
            persistent,
            status: RwLock::new(initial),
        });
        let fall = fall.map(|(f, _, _)| FallInfo {
            binding: f.binding(),
            watch: FallWatch::new(&f, &case_path),
            dir: f.dir,
            manifest: f.manifest,
        });
        // Only a single case file read as such: a case index is rebuilt and has no run report, a
        // `.partial` was never finished.
        let (expected_sha256, expected_legacy) = if fall.is_none() && read_from == case_path {
            match flown6_case::store::run_report_sha256_with_origin(&case_path) {
                Some((sha, legacy)) => (Some(sha), legacy),
                None => (None, false),
            }
        } else {
            (None, false)
        };
        let st = AppState {
            case_path,
            source_path: read_from,
            db_path,
            health: RwLock::new(health),
            _salvage_tmp: salvage_tmp,
            fall,
            _index_reader: index_reader,
            hash: Arc::default(),
            expected_sha256,
            expected_legacy,
            pool,
            notes: Arc::new(Mutex::new(notes)),
            notes_state,
            _notes_tmp: tmp,
            catalog,
            derived,
            store,
            media_stores: stores
                .iter()
                .map(|s| flown6_case::store::MediaStore::new(s))
                .collect(),
            stores,
            image,
            image_path: if fall_is_open(&opts.case) {
                None
            } else {
                opts.image.clone()
            },
            catalog_root: opts.catalog.clone(),
            hashset,
            hashset_sources,
            session: session_id(),
            default_author: author,
            config_dir: crate::launcher::config_dir(opts),
            revision: Arc::new(AtomicU64::new(1)),
            data_revision: AtomicU64::new(1),
            cache: Lru::default(),
            meta_descriptions: Default::default(),
            id_lists: Default::default(),
            anchors: Default::default(),
            full_sorts: Default::default(),
            me: Default::default(),
            list_blocked: RwLock::default(),
            list_jobs: Default::default(),
            annotate_jobs: Default::default(),
            sim: Default::default(),
            files: Default::default(),
            relations: Default::default(),
            verify: Default::default(),
            raw_cache: Default::default(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        st.refresh_list_blocked();
        // Findings of the last "Verify exhibits" (kept in the sidecar) as long as they still apply.
        // The same for "Verify media" (damaged copies in the media store).
        {
            let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(f) = &st.fall {
                st.verify.restore_exhibits(&n, &f.dir);
            }
            st.verify.restore_media(&n);
        }
        st.start_hashing();
        Ok(st)
    }

    /// Like [`AppState::open`], shared; opens the pool's remaining connections in the background.
    pub fn open_shared(opts: &ViewOptions) -> Result<Arc<AppState>, ViewError> {
        let st = Arc::new(AppState::open(opts)?);
        crate::folders::bind(&st);
        let _ = st.me.set(Arc::downgrade(&st));
        {
            let mut open = OPEN_STATES.lock().unwrap_or_else(|e| e.into_inner());
            open.retain(|w| w.strong_count() > 0);
            open.push(Arc::downgrade(&st));
        }
        st.start_background();
        Ok(st)
    }

    /// Background work after opening that needs an `Arc`: open connections in advance.
    fn start_background(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("pool-warm-up".into())
            .spawn(move || {
                if let Some(st) = weak.upgrade() {
                    st.pool.warm_up();
                }
                // Jobs and path order (sort by type or path) in advance: with millions of
                // source files this takes seconds to a minute the first time, which the first
                // sort would otherwise have to wait for.
                // Path order only after the start has settled: the first requests (and the file
                // view index) get the drive and the pool first.
                // Each step only once the user has not been waiting for a request for a moment
                // (`activity`): on a slow drive the first requests get it first.
                use std::time::Duration;
                let gone = || weak.upgrade().is_none_or(|st| st.stopped());
                let c = match weak.upgrade() {
                    Some(st) if st.derived.is_some() => st.pool.connect().ok(),
                    _ => None,
                };
                let Some(c) = c else { return };
                type Step = fn(&AppState, &crate::derived::Derived, &rusqlite::Connection);
                // (quiet seconds, after the case hash, name, step)
                let steps: [(u64, bool, &str, Step); 5] = [
                    (1, false, "segments", |_, d, c| {
                        let _ = d.segments(c);
                    }),
                    (3, false, "duplicates", |_, d, c| {
                        let _ = d.dup_times(c);
                        let _ = d.dup_events(c);
                    }),
                    // The facts of the relations view as it opens (a pass over every message
                    // of the case: seconds on a large one, which the first click waited for).
                    (4, false, "relations", |st, _, c| {
                        crate::relations::warm_up(c, st)
                    }),
                    (5, false, "path order", |_, d, c| {
                        let _ = d.path_order(c);
                    }),
                    // Its graph again once the case hash is known: binding the sidecar then
                    // raises the revision the graph is kept under (tags, curation); the facts
                    // stay, only the graph is assembled again (half a second on a large case).
                    (1, true, "relations graph", |st, _, c| {
                        crate::relations::warm_up(c, st)
                    }),
                ];
                for (quiet, after_hash, name, step) in steps {
                    if after_hash {
                        loop {
                            match weak.upgrade() {
                                Some(st) if !st.stopped() => {
                                    if !matches!(st.hash.get(), HashState::Pending) {
                                        break;
                                    }
                                }
                                _ => return,
                            }
                            std::thread::sleep(Duration::from_millis(250));
                        }
                    }
                    crate::activity::wait_quiet(Duration::from_secs(quiet), &gone);
                    match weak.upgrade() {
                        Some(st) if !st.stopped() => {
                            if let Some(d) = st.derived.as_ref() {
                                let started = std::time::Instant::now();
                                step(&st, d, &c);
                                if crate::timing_enabled() {
                                    flown6_log::say(&format!(
                                        "[timing] {:>6} ms warm-up {name}",
                                        started.elapsed().as_millis()
                                    ));
                                }
                            }
                        }
                        _ => return,
                    }
                }
            });
        self.start_similarity();
        crate::relations::warm_after_open(self);
    }

    pub fn blocked(&self, sha256: &str, md5: Option<&str>) -> bool {
        self.hashset.contains(sha256)
            || md5.is_some_and(|m| self.hashset.contains(m))
            || self
                .list_blocked
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains(sha256)
    }

    /// What was opened: the case folder or the case file.
    pub fn opened_path(&self) -> PathBuf {
        match &self.fall {
            Some(f) => f.dir.clone(),
            None => self.case_path.clone(),
        }
    }

    /// Location of a media item in one of the media stores (file in the folder or range in the ZIP).
    pub fn media_file(&self, sha256: &str) -> Option<flown6_case::store::MediaLoc> {
        self.media_stores.iter().find_map(|s| s.locate(sha256))
    }

    pub fn health(&self) -> CaseHealth {
        let mut h = self
            .health
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Exhibits whose case file differs from their run report ("Verify exhibits").
        // (The index may already report the same mismatch from when the exhibit was taken in.)
        let found: Vec<String> = self
            .verify
            .problems()
            .into_iter()
            .filter(|p| !h.problems.contains(p))
            .collect();
        for (i, p) in found.into_iter().enumerate() {
            h.problems.insert(i, p);
        }
        if let (Some(expected), Some(false)) = (self.expected_case_sha256(), self.integrity()) {
            h.problems.insert(
                0,
                format!(
                    "The case file does not match its run report: SHA-256 {} instead of {expected} (run.json). It was changed or damaged after processing.",
                    self.case_sha256().unwrap_or_default()
                ),
            );
        }
        h
    }

    /// `Some(reason)` once another program has added or removed exhibits of the open case folder
    /// or replaced its case index: the view no longer matches the case on disk.
    pub fn case_changed(&self) -> Option<String> {
        let f = self.fall.as_ref()?;
        f.watch.check(&f.dir)
    }

    /// Does the case file's SHA-256 match the one in its run report? `None` while the hash is
    /// being computed or without a run report to compare with.
    pub fn integrity(&self) -> Option<bool> {
        let expected = self.expected_case_sha256()?;
        Some(self.case_sha256()?.eq_ignore_ascii_case(&expected))
    }

    /// The SHA-256 the case file's run report recorded, for display and comparison. A legacy
    /// `run.json` with another hash than the case file is not this file's report: `None` (as
    /// without a report) once the hash is known; while it is computed the recorded one.
    pub fn expected_case_sha256(&self) -> Option<String> {
        let expected = self.expected_sha256.as_ref()?;
        if self.expected_legacy
            && self
                .case_sha256()
                .is_some_and(|h| !h.eq_ignore_ascii_case(expected))
        {
            return None;
        }
        Some(expected.clone())
    }

    /// A query hit a damaged page: add to the findings (once) and mark the case file for
    /// salvaging on the next opening.
    pub fn note_corruption(&self, detail: &str) {
        {
            let mut h = self.health.write().unwrap_or_else(|e| e.into_inner());
            if h.salvaged || h.problems.iter().any(|p| p.starts_with(CORRUPT_NOTE)) {
                return;
            }
            h.degraded = true;
            h.problems.push(format!(
                "{CORRUPT_NOTE} ({detail}). Affected views stay empty; opening the case again salvages everything readable into a copy."
            ));
        }
        if self.fall.is_none() {
            mark_damaged(&self.source_path);
        }
        self.bump();
    }

    /// Is there at least one media store (folder or ZIP)?
    pub fn has_store(&self) -> bool {
        self.media_stores.iter().any(|s| s.available())
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// After a change that alters what queries return (sidecar contents other than annotations,
    /// case hash, damaged pages, filter fallbacks): all ETags and caches are no longer valid.
    /// Annotations alone use [`AppState::bump_annotations`].
    pub fn bump(&self) {
        self.data_revision.fetch_add(1, Ordering::SeqCst);
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// After a change to annotations only (tags, comments, bookmarks): ETags and every cached
    /// query that reads the sidecar are no longer valid, the others stay.
    pub fn bump_annotations(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// Revision of what annotations do not change ([`AppState::rev_for`] for queries that do
    /// not read the sidecar).
    pub fn data_revision(&self) -> u64 {
        self.data_revision.load(Ordering::SeqCst)
    }

    /// Revision a cached result of `sql` depends on: the full one if the query reads the
    /// sidecar (attached as `notes`), otherwise the one annotations do not raise.
    pub fn rev_for(&self, sql: &str) -> u64 {
        if sql.contains("notes.") {
            self.revision()
        } else {
            self.data_revision.load(Ordering::SeqCst)
        }
    }

    /// Cache key of `sql` with `values` ([`crate::cache::key`]) under [`AppState::rev_for`].
    /// Only for keys that contain the whole SQL text the result depends on.
    pub fn cache_key(&self, sql: &str, values: &[rusqlite::types::Value]) -> String {
        crate::cache::key(self.rev_for(sql), sql, values)
    }

    /// Hash of the case file, as soon as it is settled.
    pub fn case_sha256(&self) -> Option<String> {
        match self.hash.get() {
            HashState::Ready(h) => Some(h),
            _ => None,
        }
    }

    pub fn notes_status(&self) -> NotesStatus {
        self.notes_state
            .status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sidecar warning; waits until the case file's hash is settled.
    pub fn notes_warning(&self) -> Option<String> {
        let _ = self.hash.wait();
        self.notes_status().warning
    }

    /// Hash in the background; then bind the sidecar, determine the warning and rewrite old `a:`
    /// targets (ADR 0012), as before on opening.
    fn start_hashing(&self) {
        let case = self.source_path.clone();
        let db = self.db_path.clone();
        let hash = self.hash.clone();
        let notes = self.notes.clone();
        let ns = self.notes_state.clone();
        let rev = self.revision.clone();
        let stop = self.stop.clone();
        let persistent = ns.persistent;
        let fall_binding = self.fall.as_ref().map(|f| f.binding.clone());
        let spawned = std::thread::Builder::new()
            .name("case-hash".into())
            .spawn(move || {
                let sha =
                    match flown6_case::file_sha256_until(&case, &|| stop.load(Ordering::SeqCst)) {
                        Ok(Some(s)) => s,
                        Ok(None) => return,
                        Err(e) => {
                            hash.set(HashState::Failed(e.to_string()));
                            rev.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                    };
                let status = {
                    let n = notes.lock().unwrap_or_else(|e| e.into_inner());
                    match &fall_binding {
                        // Case: the sidecar belongs to the case, not to the index hash.
                        Some(b) => bind_fall_notes(&n, &ns.path, b),
                        None => bind_notes(&n, &db, &ns.path, &sha, persistent),
                    }
                };
                {
                    let mut s = ns.status.write().unwrap_or_else(|e| e.into_inner());
                    let warning = s.warning.take();
                    *s = status;
                    if s.warning.is_none() {
                        s.warning = warning;
                    }
                }
                // Revision first: whoever sees the hash settled also sees the caches it ends.
                rev.fetch_add(1, Ordering::SeqCst);
                hash.set(HashState::Ready(sha));
            });
        if let Err(e) = spawned {
            self.hash.set(HashState::Failed(e.to_string()));
        }
    }
}

pub use flown6_case::store::run_report_sha256;

/// `p` with `suffix` appended to its file name (`-wal`, `-shm`).
fn suffixed(p: &Path, suffix: &str) -> PathBuf {
    let mut o = p.as_os_str().to_owned();
    o.push(suffix);
    PathBuf::from(o)
}

/// Opens the sidecar; while another FLOW (or this one's background binding) holds its write
/// lock, it waits instead of failing. A busy sidecar is not a read-only one: falling back to a
/// temporary copy there would show a stale state and lose every tag set in this session.
fn open_sidecar_waiting(path: &Path) -> flown6_case::Result<Notes> {
    let start = std::time::Instant::now();
    loop {
        match Notes::open_unbound(path) {
            Err(flown6_case::CaseError::Sql(rusqlite::Error::SqliteFailure(f, _)))
                if matches!(
                    f.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) && start.elapsed() < std::time::Duration::from_secs(30) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

/// Copies a sidecar and its write-ahead log (it may hold the latest changes) to `to` as new files
/// that can be written (a plain copy would keep read-only permissions).
fn copy_sidecar(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::write(to, std::fs::read(from)?)?;
    let wal = suffixed(from, "-wal");
    if wal.is_file() {
        std::fs::write(suffixed(to, "-wal"), std::fs::read(&wal)?)?;
    }
    Ok(())
}

fn fall_is_open(case: &Path) -> bool {
    flown6_case::fall::is_fall(case)
}

fn join_warning(a: Option<String>, b: &str) -> String {
    match a {
        Some(a) => format!("{a} {b}"),
        None => b.to_string(),
    }
}

/// Sidecar of a case folder: bound to `fall:<id>`.
fn bind_fall_notes(n: &Notes, notes_path: &Path, binding: &str) -> NotesStatus {
    if let Err(e) = n.bind(binding) {
        return NotesStatus {
            bound_case: None,
            warning: Some(format!("Sidecar {}: {e}", notes_path.display())),
        };
    }
    let bound = n.bound_case();
    let warning = bound.as_ref().filter(|b| *b != binding).map(|_| {
        format!(
            "The sidecar {} belongs to a different case.",
            notes_path.display()
        )
    });
    NotesStatus {
        bound_case: bound,
        warning,
    }
}

/// Binds the sidecar to the hash and returns binding and warning (as before on opening).
fn bind_notes(
    n: &Notes,
    case: &Path,
    notes_path: &Path,
    sha: &str,
    persistent: bool,
) -> NotesStatus {
    if let Err(e) = n.bind(sha) {
        return NotesStatus {
            bound_case: None,
            warning: Some(format!("Sidecar {}: {e}", notes_path.display())),
        };
    }
    if !persistent {
        return NotesStatus {
            bound_case: Some(sha.to_string()),
            warning: None,
        };
    }
    let bound = n.bound_case();
    let mut warning = bound.as_ref().filter(|b| *b != sha).map(|b| {
        format!(
            "The sidecar {} belongs to a different case file (SHA-256 {b}).",
            notes_path.display()
        )
    });
    // Old targets `a:<id>` (row numbers): rewrite once to `record_key`, but only against the
    // case file the numbers belong to. Otherwise do not guess.
    let legacy = n.legacy_targets().map(|t| t.len()).unwrap_or(0);
    if legacy > 0 {
        if n.legacy_case().as_deref() == Some(sha) {
            let migrated = flown6_case::open_read_only(case)
                .map_err(|e| e.to_string())
                .and_then(|c| n.migrate_legacy_targets(&c).map_err(|e| e.to_string()));
            match migrated {
                Ok(m) if m.remaining > 0 => {
                    warning = Some(format!(
                        "{} annotations in the sidecar {} point to artifacts that do not exist in the case file.",
                        m.remaining,
                        notes_path.display()
                    ));
                }
                Ok(_) => {}
                Err(e) => warning = Some(format!("Sidecar {}: {e}", notes_path.display())),
            }
        } else {
            let base = warning.unwrap_or_else(|| {
                format!(
                    "The sidecar {} belongs to a different case file.",
                    notes_path.display()
                )
            });
            warning = Some(format!(
                "{base} {legacy} annotations still point to row numbers and remain unassigned."
            ));
        }
    }
    NotesStatus {
        bound_case: bound,
        warning,
    }
}

fn session_id() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(crate::time::now_ms().to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    let local = 0u8;
    h.update(format!("{:p}", &local).as_bytes());
    flown6_catalog::hex(&h.finalize())[..16].to_string()
}

/// Default paths of the hash set next to the case file: `<case>.hashset.txt` (with and without extension).
pub fn default_hashsets(case: &Path) -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from(format!("{}.hashset.txt", case.display()))];
    if let Some(stem) = case.file_stem() {
        v.push(case.with_file_name(format!("{}.hashset.txt", stem.to_string_lossy())));
    }
    v
}

/// Reads hash sets (one SHA-256 or MD5 per line, `#` = comment). A specified file must
/// exist; default paths only if present. The hits are merged.
pub fn load_hashsets(
    case: &Path,
    explicit: Option<&Path>,
) -> Result<(HashSet<String>, Vec<PathBuf>), ViewError> {
    let mut set = HashSet::new();
    let mut sources = vec![];
    let mut paths: Vec<(PathBuf, bool)> = default_hashsets(case)
        .into_iter()
        .map(|p| (p, false))
        .collect();
    if let Some(p) = explicit {
        paths.push((p.to_path_buf(), true));
    }
    for (p, required) in paths {
        if !p.is_file() {
            if required {
                return Err(ViewError::Input(format!(
                    "Hash set not found: {}",
                    p.display()
                )));
            }
            continue;
        }
        if sources.contains(&p) {
            continue;
        }
        // Non-UTF-8 (foreign tools, bit errors): read lossily instead of aborting.
        let text = String::from_utf8_lossy(&std::fs::read(&p)?).into_owned();
        for line in text.lines() {
            let h = line
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if (h.len() == 64 || h.len() == 32) && h.bytes().all(|b| b.is_ascii_hexdigit()) {
                set.insert(h);
            }
        }
        sources.push(p);
    }
    Ok((set, sources))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{FallWatch, in_handover_package};
    use flown6_case::fall::{BuildOptions, Fall};
    use std::path::Path;
    use std::sync::atomic::Ordering;

    /// Case file with one record at `source_ref`.
    fn case_file(path: &Path, source_ref: &str) {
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
        let d = flown6_catalog::parse_yaml(YAML).unwrap();
        let _ = std::fs::remove_file(path);
        let w = flown6_case::CaseWriter::create(path).unwrap();
        w.add_description(&d.id, 1, "abc", YAML).unwrap();
        let sf = w
            .add_source_file(&flown6_case::SourceFileRow {
                path: "data/a.db".into(),
                size: 1,
                sha256: "s".into(),
                ..Default::default()
            })
            .unwrap();
        w.add_artifact(&flown6_case::ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: source_ref.into(),
            data: r#"{"id":"1"}"#.into(),
            ..Default::default()
        })
        .unwrap();
        w.finish(&[&d]).unwrap();
    }

    /// The own background build does not lock the open view: annotations stay possible until its
    /// index is taken over and their record keys have moved. An index of another program does.
    #[test]
    fn open_view_accepts_annotations_until_their_keys_move() {
        let dir = tempfile::tempdir().unwrap();
        let case = dir.path().join("a.db");
        case_file(&case, "row:0");
        let mut f = Fall::create(&dir.path().join("fall"), "t", None).unwrap();
        f.add_exhibit("A", "A", &case, None, "ann").unwrap();
        f.build_index(&mut |_| {}).unwrap();
        let key = |index: &Path| -> String {
            flown6_case::open_read_only(index)
                .unwrap()
                .query_row("SELECT 'r:' || record_key FROM artifacts", [], |r| r.get(0))
                .unwrap()
        };
        f.notes()
            .unwrap()
            .add_note(&key(&f.index_path()), "x", "ann")
            .unwrap();
        // Two views of the same state: one of the program that builds, one of another.
        let (own, other) = (
            FallWatch::new(&f, &f.index_path()),
            FallWatch::new(&f, &f.index_path()),
        );
        // Without the pause between two checks.
        let check = |w: &FallWatch| {
            w.last.lock().unwrap().0 = None;
            w.check(&f.dir)
        };
        assert_eq!((check(&own), check(&other)), (None, None));

        own.own_build.store(true, Ordering::Relaxed);
        case_file(&case, "rowid:7");
        let opts = BuildOptions {
            beside: true,
            ..Default::default()
        };
        f.build_index_opts(&mut |_| {}, &opts).unwrap();
        assert_eq!(check(&own), None, "while the build ends");
        own.built(&f.current_index());
        assert_eq!(check(&own), None, "the own next state waits");
        assert!(check(&other).is_some());

        let now = f.take_next_index();
        assert!(check(&own).is_some(), "the keys have moved");
        let reopened = FallWatch::new(&f, &now);
        assert_eq!(check(&reopened), None);
        assert_eq!(f.notes().unwrap().notes(&key(&now)).unwrap().len(), 1);
    }

    #[test]
    fn a_sidecar_is_in_a_package_only_when_the_checksums_list_its_case() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");
        std::fs::create_dir_all(pkg.join("Case A")).unwrap();
        std::fs::write(
            pkg.join("SHA256SUMS.txt"),
            format!(
                "{}  README.txt\n{}  Case A/case.db\n",
                "0".repeat(64),
                "1".repeat(64)
            ),
        )
        .unwrap();
        assert!(in_handover_package(&pkg.join("Case A/case.notes.db")));
        // A checksum file that lists other things (e.g. evidence next to the case).
        std::fs::create_dir_all(pkg.join("Case B")).unwrap();
        assert!(!in_handover_package(&pkg.join("Case B/case.notes.db")));
        assert!(!in_handover_package(
            &tmp.path().join("other/case.notes.db")
        ));
        // A case at the top of the package.
        std::fs::write(
            tmp.path().join("SHA256SUMS.txt"),
            format!("{}  case.db\n", "2".repeat(64)),
        )
        .unwrap();
        assert!(in_handover_package(&tmp.path().join("case.notes.db")));
    }
}
