//! File system view: directories and files of the image.
//!
//! - **With image** (`--image`): live from the file list of the image (all regular files); plus, per
//!   file, whether and how often it occurs in the case.
//! - **Without image**: from the paths in the case file (`source_files`: every file something was read
//!   from, with size, hashes and timestamps). Files no description file touched are then
//!   missing; the UI points this out.
//!
//! Content (`/api/files/content`) with HTTP range: from the image, without image from the media store
//! if the file is there.
//!
//! Versions (ADR 0064): deleted files, files from shadow copies and earlier states
//! (`[deleted]/<state>/<path>`) appear at their original path. Several versions of one
//! path are one row with `versions`/`differs`; `/api/files/versions` returns them individually.
//! `path` of a row stays the unique path (for the content), `orig` is the displayed one.
//! With `stack=0` each version appears as its own row under its unique path.
//!
//! Large cases (millions of files): the file list is read once, sequentially in
//! rowid order (`source_files` in ranges in parallel, plus `segments` and `media`), and sorted in
//! memory into a directory tree. Per file, name, folder, size, number of
//! records and the ID are kept; each response fetches hashes and timestamps only for its rows by ID. Each
//! folder knows its range in the sorted list, its direct files and its totals
//! (files, size, in the case, present today): a listing costs O(entries in the folder), not
//! O(files below it).

use crate::api::{ApiError, ApiResult, AppRef, with_conn, with_store};
use crate::state::AppState;
use crate::store::StoreRef;
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use flown6_image::Entry;
use flown6_image::prefixed::PrefixedImages;
use flown6_image::versions::{
    Compare, StateKind, compare, entry_kind, split_state, state_kind, version_order,
};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum number of files per directory in one response.
const MAX_FILES: usize = 5000;
/// No row (image entry without a file in the case).
const NONE: u32 = u32::MAX;
/// Largest ID span for which the counters are collected directly by ID (256 MB).
const MAX_ID_SPAN: u64 = 1 << 26;

/// A file of the response.
struct FileRow {
    path: String,
    size: u64,
    mtime: Option<i64>,
    ctime: Option<i64>,
    atime: Option<i64>,
    btime: Option<i64>,
    /// Times stored as local wall-clock time with unknown zone (ADR 0088), comma list like
    /// `mtime,atime`; `None` for UTC times and cases before schema 11.
    local_times: Option<String>,
    /// Size from the file system record when the content is lost (NTFS, deleted).
    recorded_size: Option<u64>,
}

/// What the case file knows about a file.
#[derive(Default)]
struct CaseFile {
    sha256: String,
    md5: String,
    records: i64,
    /// SHA-256 of the medium if the file itself is a medium (preview).
    media: Option<String>,
    mime: Option<String>,
    /// The medium has a thumbnail (`media.thumb`); without it the preview asks for none.
    has_thumb: bool,
}

#[derive(Default)]
pub struct FilesState {
    case: Arc<Background<CaseIndex>>,
    /// Listing of a single image: built once on its own thread (see [`image_index`]).
    image: Arc<Background<ImageIndex>>,
    /// Case with several exhibits and images (fall): one listing per exhibit, built when the
    /// exhibit is first opened in the view.
    exhibits: Mutex<HashMap<String, Arc<Background<Exhibit>>>>,
}

/// A value built once on its own thread, independent of the request that started it: a request
/// that runs out of time neither aborts the build nor starts a second one.
struct Background<T> {
    value: OnceLock<Arc<T>>,
    build: Mutex<Build>,
    built: std::sync::Condvar,
}

impl<T> Default for Background<T> {
    fn default() -> Self {
        Background {
            value: OnceLock::new(),
            build: Mutex::new(Build::default()),
            built: std::sync::Condvar::new(),
        }
    }
}

/// State of a build.
#[derive(Default)]
struct Build {
    running: bool,
    /// Counts started builds; a waiter only reports the error of the build it waited for.
    generation: u64,
    error: Option<(StatusCode, String)>,
}

impl<T: Send + Sync + 'static> Background<T> {
    /// The value, if built.
    fn ready(&self) -> Option<Arc<T>> {
        self.value.get().cloned()
    }

    /// The value; if neither built nor being built, `make` runs on a thread `name`. The request
    /// waits, but only while it is not cancelled itself (time budget, client gone): then it
    /// answers like an interrupted query and the build keeps running for the next request.
    fn get(
        bg: &Arc<Self>,
        name: &str,
        make: impl FnOnce() -> ApiResult<T> + Send + 'static,
    ) -> ApiResult<Arc<T>> {
        if let Some(v) = bg.ready() {
            return Ok(v);
        }
        let cancel = crate::pool::current();
        let mut g = bg.build.lock().unwrap_or_else(|e| e.into_inner());
        if !g.running && bg.value.get().is_none() {
            g.running = true;
            g.generation += 1;
            g.error = None;
            if let Err(e) = Self::start(bg, name, make) {
                g.running = false;
                g.error = Some((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
            }
        }
        let mine = g.generation;
        loop {
            if let Some(v) = bg.ready() {
                return Ok(v);
            }
            if !g.running
                && g.generation == mine
                && let Some((code, msg)) = &g.error
            {
                return Err(ApiError(*code, msg.clone()));
            }
            if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                    None,
                )
                .into());
            }
            g = bg
                .built
                .wait_timeout(g, std::time::Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Like [`Background::get`] without waiting: the value if built, otherwise the build is
    /// started (unless running) and `None` returned. `Some(Err)`: the last build failed.
    fn peek(
        bg: &Arc<Self>,
        name: &str,
        make: impl FnOnce() -> ApiResult<T> + Send + 'static,
    ) -> Option<ApiResult<Arc<T>>> {
        if let Some(v) = bg.ready() {
            return Some(Ok(v));
        }
        let mut g = bg.build.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = bg.ready() {
            return Some(Ok(v));
        }
        if g.running {
            return None;
        }
        if let Some((code, msg)) = g.error.take() {
            // Reported once; the next request tries again.
            return Some(Err(ApiError(code, msg)));
        }
        g.running = true;
        g.generation += 1;
        if let Err(e) = Self::start(bg, name, make) {
            g.running = false;
            return Some(Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            )));
        }
        None
    }

    fn start(
        bg: &Arc<Self>,
        name: &str,
        make: impl FnOnce() -> ApiResult<T> + Send + 'static,
    ) -> std::io::Result<()> {
        let bg = bg.clone();
        let what = name.to_string();
        let run = move || {
            let r =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).unwrap_or_else(|_| {
                    Err(ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("file list: {what} failed"),
                    ))
                });
            trim();
            let mut g = bg.build.lock().unwrap_or_else(|e| e.into_inner());
            match r {
                Ok(v) => {
                    let _ = bg.value.set(Arc::new(v));
                }
                Err(e) => g.error = Some((e.0, e.1)),
            }
            g.running = false;
            bg.built.notify_all();
        };
        std::thread::Builder::new()
            .name(name.into())
            .spawn(run)
            .map(|_| ())
    }
}

/// Phase log of the index build with `FLOWN6_TIMING`: time since the start and, on Linux, the
/// anonymous memory of the process.
struct Phases {
    t0: std::time::Instant,
    on: bool,
    what: &'static str,
}

impl Phases {
    fn new(what: &'static str) -> Phases {
        Phases {
            t0: std::time::Instant::now(),
            on: std::env::var_os("FLOWN6_TIMING").is_some(),
            what,
        }
    }

    fn mark(&self, phase: &str) {
        if !self.on {
            return;
        }
        let anon = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("RssAnon:"))
                    .map(|l| l["RssAnon:".len()..].trim().to_string())
            })
            .map(|a| format!(", anon {a}"))
            .unwrap_or_default();
        // Developer timing (FLOWN6_TIMING): terminal only.
        flown6_log::say(&format!(
            "[files] {} {phase}: {:.2} s{anon}",
            self.what,
            self.t0.elapsed().as_secs_f64()
        ));
    }
}

// ---------------------------------------------------------------------------------------------
// Paths and folders

/// Original path and kind; carved files under `[carved]/`.
fn origin_of<'a>(path: &'a str, state: Option<&str>, size: u64) -> (StateKind, Cow<'a, str>) {
    let (s, orig) = split_state(path);
    let kind = state_kind(state.or(s), size);
    if kind == StateKind::Carved {
        return (kind, Cow::Owned(format!("[carved]/{orig}")));
    }
    (kind, orig)
}

/// No content is known, so no hash either: only the name survived, or not even that (placeholder
/// of a source file whose entry in the case file is lost, ADR 0065).
fn content_unknown(path: &str, size: u64, recorded_size: Option<u64>) -> bool {
    flown6_image::versions::content_unknown(path, size, recorded_size)
        || (size == 0 && flown6_case::is_unknown_source(path, ""))
}

/// Folder and name of a path; `None` is the root (path without `/`).
fn split_dir(path: &str) -> (Option<&str>, &str) {
    match path.rfind('/') {
        Some(i) => (Some(&path[..i]), &path[i + 1..]),
        None => (None, path),
    }
}

/// State of an image entry.
fn entry_state(e: &Entry) -> Option<&str> {
    e.deleted.as_deref().or_else(|| split_state(&e.path).0)
}

/// Order of folder names as in the sorted path: `name/` (`b.x/…` before `b/…`).
fn cmp_dir_key(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let n = a.len().min(b.len());
    match a[..n].cmp(&b[..n]) {
        Ordering::Equal => {}
        o => return o,
    }
    let ca = a.get(n).copied().unwrap_or(b'/');
    let cb = b.get(n).copied().unwrap_or(b'/');
    ca.cmp(&cb).then(a.len().cmp(&b.len()))
}

/// File `f` against folder `d` in the same folder: `f` against `d/`. Never equal (names without `/`).
fn file_before_dir(f: &str, d: &str) -> bool {
    let (f, d) = (f.as_bytes(), d.as_bytes());
    if f.len() <= d.len() {
        // `f` is shorter: either a prefix of `d/` (before) or different earlier.
        return f <= &d[..f.len()];
    }
    match f[..d.len()].cmp(d) {
        Ordering::Equal => f[d.len()] < b'/',
        o => o == Ordering::Less,
    }
}

/// Does `hay` contain `needle` (already lower-case), case-insensitively? Like
/// `hay.to_lowercase().contains(needle)`, without allocation for ASCII.
fn contains_ci(hay: &str, needle: &str) -> bool {
    if !hay.is_ascii() {
        return hay.to_lowercase().contains(needle);
    }
    if !needle.is_ascii() {
        return false;
    }
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    let Some(&first) = n.first() else {
        return true;
    };
    if n.len() > h.len() {
        return false;
    }
    (0..=h.len() - n.len()).any(|i| {
        h[i].to_ascii_lowercase() == first && h[i + 1..i + n.len()].eq_ignore_ascii_case(&n[1..])
    })
}

/// Folders while reading: full path → number; 0 is the root (paths without `/`).
struct Dirs {
    map: HashMap<Arc<str>, u32>,
    paths: Vec<Arc<str>>,
    /// Last folder found: consecutive rows are mostly in the same one.
    last: u32,
}

impl Default for Dirs {
    fn default() -> Self {
        Dirs {
            map: HashMap::new(),
            paths: vec![Arc::from("")],
            last: 0,
        }
    }
}

impl Dirs {
    fn id(&mut self, dir: Option<&str>) -> u32 {
        let Some(d) = dir else { return 0 };
        if self.last != 0 && *self.paths[self.last as usize] == *d {
            return self.last;
        }
        let id = match self.map.get(d) {
            Some(&i) => i,
            None => self.add(Arc::from(d)),
        };
        self.last = id;
        id
    }

    fn add(&mut self, d: Arc<str>) -> u32 {
        let i = self.paths.len() as u32;
        self.paths.push(d.clone());
        self.map.insert(d, i);
        i
    }
}

// ---------------------------------------------------------------------------------------------
// Rows: case file or image

/// Access to the rows of a file list (case file or image entries) for tree and response.
trait Rows: Sync {
    /// Last path component; the same for all versions of a path.
    fn name(&self, r: u32) -> &str;
    /// Unique path (content, case file).
    fn stored(&self, r: u32) -> Cow<'_, str>;
    fn size(&self, r: u32) -> u64;
    /// State of a deleted or earlier version.
    fn state(&self, r: u32) -> Option<String>;
    /// Row in the case file.
    fn case_row(&self, r: u32) -> Option<u32>;
    /// Present today (total "deleted" of the folders, only asked during the build).
    fn current(&self, r: u32) -> bool;
    /// Row of the response; from the case file with the details loaded afterwards.
    fn file_row(&self, r: u32, got: &HashMap<u32, Fetched>) -> FileRow;

    fn kind(&self, r: u32) -> StateKind {
        state_kind(self.state(r).as_deref(), self.size(r))
    }
}

/// Order of the versions of a path: by kind, then unique path.
fn tie<R: Rows>(rows: &R, a: u32, b: u32) -> Ordering {
    version_order(rows.kind(a))
        .cmp(&version_order(rows.kind(b)))
        .then_with(|| rows.stored(a).cmp(&rows.stored(b)))
        .then(a.cmp(&b))
}

/// IDs of the rows, ascending (read in rowid order).
enum Ids {
    /// Without gaps from this value.
    Dense(i64),
    /// Without gaps from this value, rows reordered: ID = value + `v[r]`.
    Perm(i64, Vec<u32>),
    List(Vec<i64>),
}

/// Files of the case file, one row per `source_files` entry. After the build in the
/// order of the stacked view: listings and search then read memory sequentially.
struct CaseData {
    ids: Ids,
    sizes: Vec<u64>,
    /// Names one after another; `name_end[r]` is the end of the name of `r`.
    names: String,
    name_end: Vec<u32>,
    /// Folders (of the unique and of the displayed paths; shared with the trees).
    dirs: Arc<DirTable>,
    /// Folder of the unique path (0 = root).
    sdir: Vec<u32>,
    /// Records per row.
    records: Vec<u32>,
    /// Row → rowid in `media` (the file itself is a medium), sorted by row.
    media: Vec<(u32, i64)>,
    /// Name in the stacked view where it differs from the stored one: a further deleted file
    /// with the same path in a case file from before 2026-11-27 carries a discriminator in its
    /// name (`twice.txt.81`); it stacks under the true name if that exists in the same state
    /// (ADR 0064 addendum). Rare, so a map.
    shown: HashMap<u32, Box<str>>,
}

impl CaseData {
    fn len(&self) -> usize {
        self.sizes.len()
    }

    fn name(&self, r: u32) -> &str {
        let r = r as usize;
        let a = if r == 0 {
            0
        } else {
            self.name_end[r - 1] as usize
        };
        &self.names[a..self.name_end[r] as usize]
    }

    fn stored(&self, r: u32) -> String {
        let d = self.sdir[r as usize];
        if d == 0 {
            return self.name(r).to_string();
        }
        let mut s = self.dirs.path(d);
        s.push('/');
        s.push_str(self.name(r));
        s
    }

    /// Is `path` the unique path of `r`? Without allocation.
    fn stored_is(&self, r: u32, path: &str) -> bool {
        let d = self.sdir[r as usize];
        let name = self.name(r);
        if d == 0 {
            return path == name;
        }
        path.strip_suffix(name)
            .and_then(|p| p.strip_suffix('/'))
            .is_some_and(|dir| self.dirs.path_is(d, dir))
    }

    fn id(&self, r: u32) -> i64 {
        match &self.ids {
            Ids::Dense(base) => base + r as i64,
            Ids::Perm(base, v) => base + v[r as usize] as i64,
            Ids::List(v) => v[r as usize],
        }
    }

    fn row_of(&self, id: i64) -> Option<u32> {
        match &self.ids {
            Ids::Dense(base) => {
                let r = id.checked_sub(*base)?;
                (r >= 0 && (r as u64) < self.len() as u64).then_some(r as u32)
            }
            Ids::List(v) => v.binary_search(&id).ok().map(|r| r as u32),
            // Only asked before reordering.
            Ids::Perm(..) => None,
        }
    }

    /// Rows in the order `order` (new row `k` is the old `order[k]`); `order` becomes
    /// the identity afterwards.
    fn permuted(self, order: &mut [u32]) -> CaseData {
        let n = self.len();
        // Names piecewise in threads, then concatenated; same total length as before, so it
        // still fits in u32.
        let pieces: Vec<(String, Vec<u32>)> = par_map(order, |part| {
            let mut s = String::new();
            let mut e = Vec::with_capacity(part.len());
            for &r in part {
                s.push_str(self.name(r));
                e.push(s.len() as u32);
            }
            (s, e)
        });
        let mut names = String::with_capacity(self.names.len());
        let mut name_end = Vec::with_capacity(n);
        for (s, e) in pieces {
            let base = names.len() as u32;
            names.push_str(&s);
            name_end.extend(e.iter().map(|x| x + base));
        }
        let pick = |v: &[u32]| -> Vec<u32> { gather(order, v) };
        let ids = match &self.ids {
            Ids::Dense(base) => Ids::Perm(*base, order.to_vec()),
            Ids::Perm(base, v) => Ids::Perm(*base, pick(v)),
            Ids::List(v) => Ids::List(gather(order, v)),
        };
        let mut inv = vec![0u32; n];
        for (k, &r) in order.iter().enumerate() {
            inv[r as usize] = k as u32;
        }
        let mut media: Vec<(u32, i64)> = self
            .media
            .iter()
            .map(|&(r, m)| (inv[r as usize], m))
            .collect();
        media.sort_unstable_by_key(|m| m.0);
        let shown = self
            .shown
            .iter()
            .map(|(&r, n)| (inv[r as usize], n.clone()))
            .collect();
        let out = CaseData {
            ids,
            sizes: gather(order, &self.sizes),
            names,
            name_end,
            sdir: pick(&self.sdir),
            records: pick(&self.records),
            dirs: self.dirs,
            media,
            shown,
        };
        for (k, r) in order.iter_mut().enumerate() {
            *r = k as u32;
        }
        out
    }

    /// Approximate heap size in bytes (for the phase log).
    fn heap(&self) -> usize {
        let ids = match &self.ids {
            Ids::Dense(_) => 0,
            Ids::Perm(_, v) => v.capacity() * 4,
            Ids::List(v) => v.capacity() * 8,
        };
        ids + self.sizes.capacity() * 8
            + self.names.capacity()
            + self.name_end.capacity() * 4
            + self.sdir.capacity() * 4
            + self.records.capacity() * 4
            + self.media.capacity() * 16
            + self.dirs.heap()
    }

    fn media_rowid(&self, r: u32) -> Option<i64> {
        let i = self.media.binary_search_by_key(&r, |m| m.0).ok()?;
        Some(self.media[i].1)
    }
}

/// Applies `f` to roughly equal chunks of `items`, in threads from 200 000 entries;
/// results in order.
fn par_map<T: Sync, U: Send>(items: &[T], f: impl Fn(&[T]) -> U + Sync) -> Vec<U> {
    par_map_min(items, 200_000, f)
}

/// Like [`par_map`], in threads from `min` entries.
fn par_map_min<T: Sync, U: Send>(items: &[T], min: usize, f: impl Fn(&[T]) -> U + Sync) -> Vec<U> {
    let threads = if items.len() < min {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)
    };
    let step = items.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        let f = &f;
        let hs: Vec<_> = items.chunks(step).map(|c| s.spawn(move || f(c))).collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

/// `src` in the order `order`, in threads.
fn gather<T: Copy + Send + Sync>(order: &[u32], src: &[T]) -> Vec<T> {
    par_map(order, |part| {
        part.iter().map(|&r| src[r as usize]).collect::<Vec<T>>()
    })
    .concat()
}

/// Rows of the case file as [`Rows`]; `current` only when building the stacked view.
struct CaseRows<'a> {
    d: &'a CaseData,
    current: &'a [bool],
    /// Names of the stacked view ([`CaseData::shown`]); the unstacked one shows the stored names.
    stacked: bool,
}

impl Rows for CaseRows<'_> {
    fn name(&self, r: u32) -> &str {
        if self.stacked
            && !self.d.shown.is_empty()
            && let Some(n) = self.d.shown.get(&r)
        {
            return n;
        }
        self.d.name(r)
    }
    fn stored(&self, r: u32) -> Cow<'_, str> {
        Cow::Owned(self.d.stored(r))
    }
    fn size(&self, r: u32) -> u64 {
        self.d.sizes[r as usize]
    }
    fn state(&self, r: u32) -> Option<String> {
        split_state(&self.d.stored(r)).0.map(str::to_string)
    }
    fn case_row(&self, r: u32) -> Option<u32> {
        Some(r)
    }
    fn current(&self, r: u32) -> bool {
        self.current.get(r as usize).copied().unwrap_or(true)
    }
    fn file_row(&self, r: u32, got: &HashMap<u32, Fetched>) -> FileRow {
        let f = got.get(&r);
        FileRow {
            path: self.d.stored(r),
            size: f.map_or(self.d.sizes[r as usize], |f| f.size),
            mtime: f.and_then(|f| f.mtime),
            ctime: f.and_then(|f| f.ctime),
            atime: f.and_then(|f| f.atime),
            btime: f.and_then(|f| f.btime),
            local_times: f.and_then(|f| f.local_times.clone()),
            recorded_size: None,
        }
    }
}

/// Entries of the image as [`Rows`], with their row in the case file.
struct ImageRows<'a> {
    entries: &'a [Entry],
    case_row: &'a [u32],
    /// Exhibit of a case with several images: the entries are without it, the view shows
    /// `<prefix>/<path>` like the case index.
    prefix: Option<&'a str>,
}

/// Path of an entry in the view: with the prefix of its exhibit, if any.
fn with_prefix<'a>(prefix: Option<&str>, path: &'a str) -> Cow<'a, str> {
    match prefix {
        Some(p) => Cow::Owned(format!("{p}/{path}")),
        None => Cow::Borrowed(path),
    }
}

impl Rows for ImageRows<'_> {
    fn name(&self, r: u32) -> &str {
        split_dir(&self.entries[r as usize].path).1
    }
    fn stored(&self, r: u32) -> Cow<'_, str> {
        with_prefix(self.prefix, &self.entries[r as usize].path)
    }
    fn size(&self, r: u32) -> u64 {
        self.entries[r as usize].size
    }
    fn state(&self, r: u32) -> Option<String> {
        entry_state(&self.entries[r as usize]).map(str::to_string)
    }
    fn kind(&self, r: u32) -> StateKind {
        let e = &self.entries[r as usize];
        entry_kind(entry_state(e), e.size, e.recorded_size)
    }
    fn case_row(&self, r: u32) -> Option<u32> {
        let c = *self.case_row.get(r as usize)?;
        (c != NONE).then_some(c)
    }
    fn current(&self, r: u32) -> bool {
        self.kind(r) == StateKind::Current
    }
    fn file_row(&self, r: u32, _: &HashMap<u32, Fetched>) -> FileRow {
        let e = &self.entries[r as usize];
        FileRow {
            path: with_prefix(self.prefix, &e.path).into_owned(),
            size: e.size,
            mtime: e.mtime,
            ctime: e.ctime,
            atime: e.atime,
            btime: e.btime,
            local_times: flown6_image::local_time_names(e.local_times),
            recorded_size: e.recorded_size,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Directory tree

/// Folders as name and parent (0 = root, a path without `/`); the full path is assembled when
/// needed. Millions of folders with long paths would otherwise cost hundreds of megabytes.
struct DirTable {
    names: String,
    end: Vec<usize>,
    parent: Vec<u32>,
}

impl DirTable {
    /// From full paths (`[0]` = root). `parents`: parent per folder if known (then `paths`
    /// contains all ancestors); otherwise missing ancestors are added.
    fn from_paths(mut paths: Vec<Arc<str>>, parents: Option<Vec<u32>>) -> DirTable {
        let parent = match parents {
            Some(p) => p,
            None => complete_ancestors(&mut paths),
        };
        let mut names = String::new();
        let mut end = Vec::with_capacity(paths.len());
        for p in &paths {
            names.push_str(p.rfind('/').map_or(p, |i| &p[i + 1..]));
            end.push(names.len());
        }
        DirTable { names, end, parent }
    }

    fn len(&self) -> usize {
        self.end.len()
    }

    fn heap(&self) -> usize {
        self.names.capacity() + self.end.capacity() * 8 + self.parent.capacity() * 4
    }

    fn name(&self, d: u32) -> &str {
        let d = d as usize;
        let a = if d == 0 { 0 } else { self.end[d - 1] };
        &self.names[a..self.end[d]]
    }

    fn parent(&self, d: u32) -> u32 {
        self.parent[d as usize]
    }

    /// Appends the full path of `d` (not the root) to `buf`.
    fn push_path(&self, d: u32, buf: &mut String) {
        let mut chain = vec![];
        let mut x = d;
        while x != 0 {
            chain.push(x);
            x = self.parent(x);
        }
        for (i, &x) in chain.iter().rev().enumerate() {
            if i > 0 {
                buf.push('/');
            }
            buf.push_str(self.name(x));
        }
    }

    fn path(&self, d: u32) -> String {
        let mut s = String::new();
        self.push_path(d, &mut s);
        s
    }

    /// Is `s` the full path of `d` (not the root)? Without allocation.
    fn path_is(&self, mut d: u32, s: &str) -> bool {
        let mut rest = s;
        loop {
            let Some(r) = rest.strip_suffix(self.name(d)) else {
                return false;
            };
            let p = self.parent(d);
            if p == 0 {
                return r.is_empty();
            }
            let Some(r) = r.strip_suffix('/') else {
                return false;
            };
            rest = r;
            d = p;
        }
    }
}

/// A folder of the tree with the totals over all files below it.
struct Dir {
    /// Positions below: `lo..hi`.
    lo: u32,
    hi: u32,
    size: u64,
    in_case: u32,
    /// At least one file present today below it.
    current: bool,
}

/// Files (stacked: stack of all versions of a path) sorted by path, as a tree. A
/// position is a row of the view; its versions are `members(p)`, the first is the displayed one.
struct Tree {
    /// Names and parents of the folders; shared by both views of a case.
    table: Arc<DirTable>,
    dirs: Vec<Dir>,
    /// Subfolders per folder (`kstart`), sorted by `name/` like the paths.
    children: Vec<u32>,
    kstart: Vec<u32>,
    /// Folders in tree order (parents before children).
    dfs: Vec<u32>,
    /// Rows in order of the positions.
    members: Vec<u32>,
    /// Start of each position in `members` (one more than positions); `None`: one row per position.
    starts: Option<Vec<u32>>,
    /// Folder per position.
    pdir: Vec<u32>,
    /// Direct files per folder (`dstart`), positions by name.
    direct: Vec<u32>,
    dstart: Vec<u32>,
}

impl Tree {
    /// Builds the tree. `table`: folders of the rows (0 = root), `row_dir`: folder per row; the
    /// paths are `folder/name`. `group`: merge equal paths into one stack.
    fn build<R: Rows>(table: Arc<DirTable>, row_dir: &[u32], rows: &R, group: bool) -> Tree {
        let ph = Phases::new("tree");
        let parent = &table.parent;
        let nd = table.len();
        let dname = |d: usize| -> &str { table.name(d as u32) };
        // Only folders with files below: the table may contain folders that only the other
        // view needs (stacked and unstacked share it).
        let mut used = vec![false; nd];
        used[0] = true;
        for &d in row_dir {
            used[d as usize] = true;
        }
        for d in 1..nd {
            let mut x = d;
            while used[x] && x != 0 && !used[parent[x] as usize] {
                x = parent[x] as usize;
                used[x] = true;
            }
        }
        // Subfolders per folder, sorted.
        let mut kstart = vec![0u32; nd + 1];
        for (d, &p) in parent.iter().enumerate().skip(1) {
            if used[d] {
                kstart[p as usize + 1] += 1;
            }
        }
        for d in 0..nd {
            kstart[d + 1] += kstart[d];
        }
        let mut children = vec![0u32; kstart[nd] as usize];
        let mut fill = kstart.clone();
        for (d, &p) in parent.iter().enumerate().skip(1) {
            if used[d] {
                children[fill[p as usize] as usize] = d as u32;
                fill[p as usize] += 1;
            }
        }
        drop(used);
        for d in 0..nd {
            children[kstart[d] as usize..kstart[d + 1] as usize]
                .sort_unstable_by(|&a, &b| cmp_dir_key(dname(a as usize), dname(b as usize)));
        }
        ph.mark("folders");
        // Rows per folder (counting sort), per folder by name and version.
        let mut fstart = vec![0u32; nd + 1];
        for &d in row_dir {
            fstart[d as usize + 1] += 1;
        }
        for d in 0..nd {
            fstart[d + 1] += fstart[d];
        }
        let mut bucket = vec![0u32; row_dir.len()];
        let mut fill = fstart.clone();
        for (r, &d) in row_dir.iter().enumerate() {
            bucket[fill[d as usize] as usize] = r as u32;
            fill[d as usize] += 1;
        }
        drop(fill);
        ph.mark("buckets");
        let pre = prepare(
            &mut bucket,
            &fstart,
            (&children, &kstart),
            &dname,
            rows,
            group,
        );
        // Positions per folder: ranges of the direct files.
        let mut dstart = vec![0u32; nd + 1];
        for d in 0..nd {
            dstart[d + 1] = dstart[d] + pre.groups[d];
        }
        let npos = dstart[nd] as usize;
        ph.mark("prepared");
        let mut dirs: Vec<Dir> = pre
            .sums
            .iter()
            .map(|&(size, in_case, current)| Dir {
                lo: 0,
                hi: 0,
                size,
                in_case,
                current,
            })
            .collect();
        // Depth-first search: files and subfolders of a folder together in path order; where the
        // subfolders belong between the files is in `pre.ins`.
        let mut members: Vec<u32> = Vec::with_capacity(row_dir.len());
        let mut starts: Vec<u32> = Vec::with_capacity(if group { npos + 1 } else { 0 });
        let mut pdir: Vec<u32> = Vec::with_capacity(npos);
        let mut direct = vec![0u32; npos];
        let mut dfs: Vec<u32> = Vec::with_capacity(nd);
        dfs.push(0);
        // (folder, next row, next file, next subfolder)
        let mut stack: Vec<(u32, u32, u32, u32)> = vec![(0, fstart[0], 0, kstart[0])];
        while let Some(&(d, fi, gi, ci)) = stack.last() {
            let du = d as usize;
            let (fend, cend) = (fstart[du + 1], kstart[du + 1]);
            let top = stack.len() - 1;
            if ci < cend && pre.ins[ci as usize] == gi {
                let k = children[ci as usize];
                stack[top].3 = ci + 1;
                dirs[k as usize].lo = pdir.len() as u32;
                dfs.push(k);
                stack.push((k, fstart[k as usize], 0, kstart[k as usize]));
            } else if gi < pre.groups[du] {
                let mut j = fi + 1;
                while j < fend && !pre.new_group[j as usize] {
                    j += 1;
                }
                if group {
                    starts.push(members.len() as u32);
                }
                direct[(dstart[du] + gi) as usize] = pdir.len() as u32;
                members.extend_from_slice(&bucket[fi as usize..j as usize]);
                pdir.push(d);
                stack[top].1 = j;
                stack[top].2 = gi + 1;
            } else {
                dirs[du].hi = pdir.len() as u32;
                stack.pop();
            }
        }
        drop(bucket);
        drop(pre);
        ph.mark("walk");
        // Totals upwards.
        for &d in dfs.iter().skip(1).rev() {
            let (size, in_case, current, p) = {
                let x = &dirs[d as usize];
                (x.size, x.in_case, x.current, table.parent(d) as usize)
            };
            let pd = &mut dirs[p];
            pd.size += size;
            pd.in_case += in_case;
            pd.current |= current;
        }
        let starts = if group && starts.len() < members.len() {
            starts.push(members.len() as u32);
            Some(starts)
        } else {
            None
        };
        Tree {
            table,
            dirs,
            children,
            kstart,
            dfs,
            members,
            starts,
            pdir,
            direct,
            dstart,
        }
    }

    /// Approximate heap size in bytes without the shared folder table (for the phase log).
    fn heap(&self) -> usize {
        self.dirs.capacity() * std::mem::size_of::<Dir>()
            + (self.children.capacity() + self.kstart.capacity() + self.dfs.capacity()) * 4
            + (self.members.capacity() + self.pdir.capacity() + self.direct.capacity()) * 4
            + self.dstart.capacity() * 4
            + self.starts.as_ref().map_or(0, |s| s.capacity() * 4)
    }

    fn members(&self, p: u32) -> &[u32] {
        let p = p as usize;
        match &self.starts {
            Some(s) => &self.members[s[p] as usize..s[p + 1] as usize],
            None => &self.members[p..p + 1],
        }
    }

    fn first(&self, p: u32) -> u32 {
        self.members(p)[0]
    }

    fn dir_name(&self, d: u32) -> &str {
        self.table.name(d)
    }

    fn kids(&self, d: u32) -> &[u32] {
        &self.children[self.kstart[d as usize] as usize..self.kstart[d as usize + 1] as usize]
    }

    fn direct_of(&self, d: u32) -> &[u32] {
        &self.direct[self.dstart[d as usize] as usize..self.dstart[d as usize + 1] as usize]
    }

    /// Displayed path of a position.
    fn path<R: Rows>(&self, p: u32, rows: &R) -> String {
        let name = rows.name(self.first(p));
        match self.pdir[p as usize] {
            0 => name.to_string(),
            d => {
                let mut s = self.table.path(d);
                s.push('/');
                s.push_str(name);
                s
            }
        }
    }

    fn child(&self, d: u32, name: &str) -> Option<u32> {
        let kids = self.kids(d);
        let i = kids
            .binary_search_by(|&k| cmp_dir_key(self.dir_name(k), name))
            .ok()?;
        Some(kids[i])
    }

    fn walk(&self, dir: &str) -> Option<u32> {
        dir.split('/').try_fold(0, |d, c| self.child(d, c))
    }

    /// Folder for the requested path (without slashes at either end); empty is the root.
    fn find_dir(&self, dir: &str) -> Option<u32> {
        if dir.is_empty() {
            Some(0)
        } else {
            self.walk(dir)
        }
    }

    /// Position with exactly this (displayed) path.
    fn find<R: Rows>(&self, path: &str, rows: &R) -> Option<u32> {
        let (dir, name) = split_dir(path);
        let d = match dir {
            None => 0,
            Some(s) => self.walk(s)?,
        };
        let ds = self.direct_of(d);
        let i = ds
            .binary_search_by(|&p| rows.name(self.first(p)).cmp(name))
            .ok()?;
        Some(ds[i])
    }

    /// Hits of `needle` (lower-case) in the path among the positions `lo..hi`: page and
    /// total.
    fn search<R: Rows>(
        &self,
        rows: &R,
        (lo, hi): (u32, u32),
        needle: &str,
        offset: usize,
        limit: usize,
    ) -> (Vec<u32>, usize) {
        // Hits once per folder (part of the path up to `folder/`), then per position only the
        // rest. Without `/` a hit lies entirely within one path component: folders via their names (parents
        // before children), per file only its name. With `/`: whole folder path per folder; otherwise
        // the hit ends in the name and starts at most `needle.len()` bytes before it (ASCII; otherwise the
        // whole path).
        let slash = needle.contains('/');
        let mut dm = vec![false; self.dirs.len()];
        // With `/`: the last `needle.len()` bytes of each (ASCII) folder path, one after another;
        // `(start, len)` per folder, `len == u32::MAX`: assemble the whole path when needed.
        let mut tails = String::new();
        let mut tail_at: Vec<(u32, u32)> = vec![];
        if slash {
            // Full path per folder once, in tree order with one buffer.
            let keep = needle.len() <= 64;
            tail_at = vec![(0, u32::MAX); self.dirs.len()];
            let mut buf = String::new();
            let mut stack: Vec<(u32, usize)> = vec![];
            for &d in &self.dfs[1..] {
                let p = self.table.parent(d);
                while stack.last().is_some_and(|&(x, _)| x != p) {
                    stack.pop();
                }
                buf.truncate(stack.last().map_or(0, |x| x.1));
                if p != 0 {
                    buf.push('/');
                }
                buf.push_str(self.table.name(d));
                stack.push((d, buf.len()));
                buf.push('/');
                dm[d as usize] = contains_ci(&buf, needle);
                buf.pop();
                if keep && buf.is_ascii() {
                    let t = buf.len().saturating_sub(needle.len());
                    let a = tails.len();
                    tails.push_str(&buf[t..]);
                    tail_at[d as usize] = (a as u32, (buf.len() - t) as u32);
                }
            }
        } else {
            for &d in &self.dfs[1..] {
                let parent = self.table.parent(d) as usize;
                dm[d as usize] = dm[parent] || contains_ci(self.dir_name(d), needle);
            }
        }
        let hit = |p: u32, buf: &mut String| -> bool {
            let d = self.pdir[p as usize] as usize;
            if d != 0 && dm[d] {
                return true;
            }
            let name = rows.name(self.first(p));
            if !slash {
                return contains_ci(name, needle);
            }
            buf.clear();
            if d != 0 {
                match tail_at[d] {
                    (a, l) if l != u32::MAX && name.is_ascii() => {
                        buf.push_str(&tails[a as usize..(a + l) as usize]);
                    }
                    _ => self.table.push_path(d as u32, buf),
                }
                buf.push('/');
            }
            buf.push_str(name);
            contains_ci(buf, needle)
        };
        // Piecewise in threads; per chunk the number of hits and the first `offset + limit`.
        let need = offset.saturating_add(limit);
        let pieces: Vec<(u32, u32)> = {
            let n = hi - lo;
            let k = if n < 100_000 { 1 } else { 64 };
            (0..k)
                .map(|i| {
                    (
                        lo + (n as u64 * i / k) as u32,
                        lo + (n as u64 * (i + 1) / k) as u32,
                    )
                })
                .collect()
        };
        let found: Vec<(usize, Vec<u32>)> = par_map_min(&pieces, 2, |part| {
            let mut buf = String::new();
            part.iter()
                .map(|&(a, b)| {
                    let mut count = 0usize;
                    let mut first = vec![];
                    for p in a..b {
                        if hit(p, &mut buf) {
                            if first.len() < need {
                                first.push(p);
                            }
                            count += 1;
                        }
                    }
                    (count, first)
                })
                .collect::<Vec<_>>()
        })
        .concat();
        let mut total = 0usize;
        let mut page = vec![];
        for (count, first) in found {
            for (i, p) in first.into_iter().enumerate() {
                if total + i >= offset && page.len() < limit {
                    page.push(p);
                }
            }
            total += count;
        }
        (page, total)
    }
}

/// Adds missing ancestors of the folders `paths` (0 = root) and returns the parent folder per
/// folder.
fn complete_ancestors(paths: &mut Vec<Arc<str>>) -> Vec<u32> {
    let mut map: HashMap<Arc<str>, u32> = paths
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, p)| (p.clone(), i as u32))
        .collect();
    let mut parent: Vec<u32> = vec![0];
    let mut i = 1;
    while i < paths.len() {
        let p = paths[i].clone();
        let par = match p.rfind('/') {
            None => 0,
            Some(k) => match map.get(&p[..k]) {
                Some(&j) => j,
                None => {
                    let a: Arc<str> = Arc::from(&p[..k]);
                    let j = paths.len() as u32;
                    paths.push(a.clone());
                    map.insert(a, j);
                    j
                }
            },
        };
        parent.push(par);
        i += 1;
    }
    parent
}

/// The first 8 bytes of a name as a number, in the same order as the names (shorter ones
/// padded with zeros; ties are decided by the whole name).
fn name_key(name: &str) -> u64 {
    let mut k = [0u8; 8];
    let b = name.as_bytes();
    let n = b.len().min(8);
    k[..n].copy_from_slice(&b[..n]);
    u64::from_be_bytes(k)
}

/// What the depth-first search needs per folder, prepared in parallel.
struct Prepared {
    /// Per row in `bucket`: does a new position (stack) start.
    new_group: Vec<bool>,
    /// Positions (direct files) per folder.
    groups: Vec<u32>,
    /// Per entry in `children`: number of files of the parent folder before this subfolder.
    ins: Vec<u32>,
    /// Totals of the direct files per folder: size, in the case, present today.
    sums: Vec<(u64, u32, bool)>,
}

/// Sorts the rows of each folder by name (and version), forms the stacks, sums up the
/// direct files and places the subfolders between the files; with many rows in
/// threads over chunks of consecutive folders.
fn prepare<'n, R: Rows, N: Fn(usize) -> &'n str + Sync>(
    bucket: &mut [u32],
    fstart: &[u32],
    (children, kstart): (&[u32], &[u32]),
    dname: &N,
    rows: &R,
    group: bool,
) -> Prepared {
    let nd = fstart.len() - 1;
    let mut out = Prepared {
        new_group: vec![false; bucket.len()],
        groups: vec![0; nd],
        ins: vec![0; children.len()],
        sums: vec![(0, 0, false); nd],
    };
    let cmp = |a: &u32, b: &u32| {
        rows.name(*a)
            .cmp(rows.name(*b))
            .then_with(|| if group { tie(rows, *a, *b) } else { a.cmp(b) })
    };
    let threads = if bucket.len() < 200_000 {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)
    };
    // Folder boundaries for roughly equal chunks.
    let step = bucket.len() / threads + 1;
    let mut cuts = vec![0usize];
    for d in 1..nd {
        if fstart[d] as usize >= fstart[*cuts.last().unwrap_or(&0)] as usize + step {
            cuts.push(d);
        }
    }
    cuts.push(nd);
    std::thread::scope(|s| {
        let mut bk: &mut [u32] = bucket;
        let mut ng: &mut [bool] = &mut out.new_group;
        let mut gr: &mut [u32] = &mut out.groups;
        let mut ins: &mut [u32] = &mut out.ins;
        let mut sums: &mut [(u64, u32, bool)] = &mut out.sums;
        for w in cuts.windows(2) {
            let (d0, d1) = (w[0], w[1]);
            let (b0, b1) = (fstart[d0] as usize, fstart[d1] as usize);
            let (k0, k1) = (kstart[d0] as usize, kstart[d1] as usize);
            let (my_bk, r) = std::mem::take(&mut bk).split_at_mut(b1 - b0);
            bk = r;
            let (my_ng, r) = std::mem::take(&mut ng).split_at_mut(b1 - b0);
            ng = r;
            let (my_gr, r) = std::mem::take(&mut gr).split_at_mut(d1 - d0);
            gr = r;
            let (my_ins, r) = std::mem::take(&mut ins).split_at_mut(k1 - k0);
            ins = r;
            let (my_sums, r) = std::mem::take(&mut sums).split_at_mut(d1 - d0);
            sums = r;
            let cmp = &cmp;
            s.spawn(move || {
                let mut firsts: Vec<u32> = vec![];
                let mut keyed: Vec<(u64, u32)> = vec![];
                for d in d0..d1 {
                    let (a, b) = (fstart[d] as usize - b0, fstart[d + 1] as usize - b0);
                    let sl = &mut my_bk[a..b];
                    // The first 8 bytes of the name as a key: most comparisons then do not need
                    // the name (scattered in memory).
                    keyed.clear();
                    keyed.extend(sl.iter().map(|&r| (name_key(rows.name(r)), r)));
                    keyed.sort_unstable_by(|x, y| x.0.cmp(&y.0).then_with(|| cmp(&x.1, &y.1)));
                    for (o, x) in sl.iter_mut().zip(&keyed) {
                        *o = x.1;
                    }
                    firsts.clear();
                    let mut sum = (0u64, 0u32, false);
                    for i in 0..sl.len() {
                        let start = i == 0 || !group || rows.name(sl[i - 1]) != rows.name(sl[i]);
                        my_ng[a + i] = start;
                        if start {
                            let r = sl[i];
                            firsts.push(r);
                            sum.0 += rows.size(r);
                            sum.1 += rows.case_row(r).is_some() as u32;
                            // Unstacked, every row is "today" (no folder counts as deleted).
                            sum.2 |= !group || rows.current(r);
                        }
                    }
                    my_gr[d - d0] = firsts.len() as u32;
                    my_sums[d - d0] = sum;
                    for c in kstart[d] as usize..kstart[d + 1] as usize {
                        let k = dname(children[c] as usize);
                        my_ins[c - k0] =
                            firsts.partition_point(|&r| file_before_dir(rows.name(r), k)) as u32;
                    }
                }
            });
        }
    });
    out
}

// ---------------------------------------------------------------------------------------------
// Reading

/// Index of the case file: rows and the stacked view; the unstacked one on demand.
pub struct CaseIndex {
    data: CaseData,
    view: Arc<Tree>,
    plain: OnceLock<Arc<Tree>>,
    /// Source file ID → row, built on first use by the folder filter (ADR 0069).
    inverse: OnceLock<Inverse>,
}

/// Source file ID → row of the case file.
enum Inverse {
    /// Row per `id - base` (`u32::MAX`: no row).
    Offset(i64, Vec<u32>),
    /// (ID, row) sorted by ID.
    Sorted(Vec<(i64, u32)>),
}

/// Half-open range of table rows `(start, end)`.
pub(crate) type RowSpan = (u32, u32);

/// A subfolder of a folder with the rows of the files below it (ADR 0069, counts per folder).
pub(crate) struct ChildRows {
    pub name: String,
    pub path: String,
    pub rows: (u32, u32),
    pub files: u32,
}

impl CaseIndex {
    /// Rows (half-open ranges, ascending) of the files in the displayed folder `dir` (ADR 0069):
    /// with `recursive` all files below it (all versions, ADR 0064), otherwise only its direct
    /// files. Rows are in the order of the stacked view, so a folder with its subfolders is one
    /// range. `None`: no such folder in the case.
    pub(crate) fn folder_rows(&self, dir: &str, recursive: bool) -> Option<Vec<(u32, u32)>> {
        let t = &self.view;
        let d = t.find_dir(dir.trim_matches('/'))?;
        if recursive {
            let x = &t.dirs[d as usize];
            let r = self.position_rows(x.lo, x.hi);
            return Some(if r.0 < r.1 { vec![r] } else { vec![] });
        }
        let mut out: Vec<(u32, u32)> = vec![];
        for &p in t.direct_of(d) {
            let (a, b) = self.position_rows(p, p + 1);
            match out.last_mut() {
                Some(l) if l.1 == a => l.1 = b,
                _ => out.push((a, b)),
            }
        }
        out.sort_unstable();
        Some(out)
    }

    /// Rows of the positions `lo..hi` (after the build rows are in position order).
    fn position_rows(&self, lo: u32, hi: u32) -> (u32, u32) {
        match &self.view.starts {
            Some(s) => (s[lo as usize], s[hi as usize]),
            None => (lo, hi),
        }
    }

    /// Subfolders of the displayed folder `dir` with their rows, and the rows of its direct files.
    pub(crate) fn children(&self, dir: &str) -> Option<(Vec<ChildRows>, Vec<RowSpan>)> {
        let t = &self.view;
        let d = t.find_dir(dir.trim_matches('/'))?;
        let kids = t
            .kids(d)
            .iter()
            .map(|&k| {
                let x = &t.dirs[k as usize];
                ChildRows {
                    name: t.dir_name(k).to_string(),
                    path: t.table.path(k),
                    rows: self.position_rows(x.lo, x.hi),
                    files: x.hi - x.lo,
                }
            })
            .collect();
        Some((kids, self.folder_rows(dir, false).unwrap_or_default()))
    }

    /// Number of rows (source files) in the case file.
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    /// Source file ID of a row.
    pub(crate) fn source_file_id(&self, r: u32) -> i64 {
        self.data.id(r)
    }

    /// Row of a source file ID.
    pub(crate) fn row_of_id(&self, id: i64) -> Option<u32> {
        let inv = self.inverse.get_or_init(|| {
            let n = self.data.len() as u32;
            match &self.data.ids {
                Ids::Dense(base) | Ids::Perm(base, _) => {
                    let mut v = vec![u32::MAX; n as usize];
                    for r in 0..n {
                        let i = (self.data.id(r) - base) as usize;
                        if let Some(slot) = v.get_mut(i) {
                            *slot = r;
                        }
                    }
                    Inverse::Offset(*base, v)
                }
                Ids::List(_) => {
                    let mut v: Vec<(i64, u32)> = (0..n).map(|r| (self.data.id(r), r)).collect();
                    v.sort_unstable();
                    Inverse::Sorted(v)
                }
            }
        });
        match inv {
            Inverse::Offset(base, v) => usize::try_from(id - base)
                .ok()
                .and_then(|i| v.get(i))
                .copied()
                .filter(|&r| r != u32::MAX),
            Inverse::Sorted(v) => v.binary_search_by_key(&id, |x| x.0).ok().map(|i| v[i].1),
        }
    }

    /// Rows of the stacked view.
    fn rows(&self) -> CaseRows<'_> {
        self.rows_for(true)
    }

    /// Rows of the stacked or the unstacked view (names as the tree was built with).
    fn rows_for(&self, stacked: bool) -> CaseRows<'_> {
        CaseRows {
            d: &self.data,
            current: &[],
            stacked,
        }
    }

    /// Unstacked: each version under its unique path.
    fn plain(&self) -> Arc<Tree> {
        self.plain
            .get_or_init(|| {
                let t = Tree::build(
                    self.data.dirs.clone(),
                    &self.data.sdir,
                    &self.rows_for(false),
                    false,
                );
                trim();
                Arc::new(t)
            })
            .clone()
    }

    /// Row for the unique path. A path in the current encoding of a duplicate deleted name
    /// (`[deleted]/mft#81/a.txt`, from the image) also finds the row of a case file from before
    /// 2026-11-27 (`[deleted]/mft/a.txt.81`), one in a real folder `[deleted]`
    /// (`[[deleted]]/a.txt`) the row of a case file from before 2026-12-26 (`[deleted]/a.txt`).
    fn lookup(&self, path: &str) -> Option<u32> {
        use flown6_image::versions::{legacy_dup_path, source_path};
        self.lookup_exact(path)
            .or_else(|| self.lookup_exact(&legacy_dup_path(path)?))
            .or_else(|| self.lookup_exact(&source_path(path)?))
    }

    fn lookup_exact(&self, path: &str) -> Option<u32> {
        let (_, shown) = origin_of(path, None, 0);
        let rows = self.rows();
        let find = |shown: &str| {
            let p = self.view.find(shown, &rows)?;
            self.view
                .members(p)
                .iter()
                .copied()
                .find(|&r| self.data.stored_is(r, path))
        };
        find(&shown).or_else(|| {
            // Stacked under its name without the discriminator ([`CaseData::shown`]).
            if self.data.shown.is_empty() {
                return None;
            }
            let (dir, name) = split_dir(&shown);
            let (plain, _) = flown6_image::versions::legacy_dup_suffix(name)?;
            find(&match dir {
                Some(d) => format!("{d}/{plain}"),
                None => plain,
            })
        })
    }
}

/// Part of `source_files` (an ID range), already split up.
#[derive(Default)]
struct Chunk {
    ids: Vec<i64>,
    sizes: Vec<u64>,
    names: String,
    name_end: Vec<u32>,
    /// Folders of the unique (`sdir`) and of the displayed path (`ddir`), numbers from
    /// [`SharedDirs`].
    sdir: Vec<u32>,
    ddir: Vec<u32>,
    current: Vec<bool>,
    /// A displayed path differs from the unique one.
    versioned: bool,
    /// Rows (in this chunk) with a name of their own in the stacked view ([`CaseData::shown`]).
    shown: Vec<(u32, Box<str>)>,
}

/// Records per source file: directly by ID (`id - min`) or as pairs.
enum Records {
    ById(Vec<u32>),
    Pairs(Vec<(i64, u32)>),
}

enum Part {
    Files(Box<Chunk>),
    Records(Records),
    /// (source_file_id, rowid) in rowid order.
    Media(Vec<(i64, i64)>),
}

fn too_large() -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName("File list too large for the view".into())
}

/// Folders of all chunks during parallel reading: in subsets by hash, numbers consecutive from
/// 1 (0 is the root). So nothing needs renumbering after reading.
/// Subset of [`SharedDirs`]: path → (number, parent folder).
type DirShard = HashMap<Arc<str>, (u32, u32)>;

struct SharedDirs {
    shards: Vec<Mutex<DirShard>>,
    next: std::sync::atomic::AtomicU32,
    hasher: std::collections::hash_map::RandomState,
}

impl SharedDirs {
    fn new() -> SharedDirs {
        SharedDirs {
            shards: (0..64).map(|_| Mutex::new(HashMap::new())).collect(),
            next: std::sync::atomic::AtomicU32::new(1),
            hasher: Default::default(),
        }
    }

    fn shard(&self, d: &str) -> std::sync::MutexGuard<'_, DirShard> {
        use std::hash::BuildHasher;
        let h = self.hasher.hash_one(d) as usize;
        self.shards[h % self.shards.len()]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, d: &str) -> Option<u32> {
        self.shard(d).get(d).map(|x| x.0)
    }

    /// Number of the folder `d`; missing ancestors are created top-down along with it, so
    /// every folder knows its parent folder.
    fn id(&self, d: &str) -> u32 {
        if let Some(i) = self.get(d) {
            return i;
        }
        let mut chain = vec![d];
        let mut parent = 0;
        let mut cur = d;
        while let Some(k) = cur.rfind('/') {
            cur = &cur[..k];
            match self.get(cur) {
                Some(i) => {
                    parent = i;
                    break;
                }
                None => chain.push(cur),
            }
        }
        for p in chain.into_iter().rev() {
            let mut m = self.shard(p);
            parent = match m.get(p) {
                // Another thread was faster.
                Some(x) => x.0,
                None => {
                    let i = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    m.insert(Arc::from(p), (i, parent));
                    i
                }
            };
        }
        parent
    }

    /// Paths and parent folders by number; `[0]` is the root.
    fn into_paths(self) -> (Vec<Arc<str>>, Vec<u32>) {
        let n = self.next.into_inner() as usize;
        let root: Arc<str> = Arc::from("");
        let mut v = vec![root; n];
        let mut parents = vec![0u32; n];
        for s in self.shards {
            for (p, (i, par)) in s.into_inner().unwrap_or_else(|e| e.into_inner()) {
                v[i as usize] = p;
                parents[i as usize] = par;
            }
        }
        (v, parents)
    }
}

/// [`SharedDirs`] with the last folder found by a thread (consecutive rows
/// are mostly in the same one).
struct LocalDirs<'a> {
    shared: &'a SharedDirs,
    last: String,
    last_id: u32,
}

impl LocalDirs<'_> {
    fn id(&mut self, dir: Option<&str>) -> u32 {
        let Some(d) = dir else { return 0 };
        if self.last_id != 0 && self.last == d {
            return self.last_id;
        }
        self.last_id = self.shared.id(d);
        self.last.clear();
        self.last.push_str(d);
        self.last_id
    }
}

fn scan_chunk(c: &Connection, (a, b): (i64, i64), shared: &SharedDirs) -> rusqlite::Result<Chunk> {
    let mut st = c.prepare("SELECT id, path, size FROM source_files WHERE id BETWEEN ?1 AND ?2")?;
    // Only for names with a discriminator suffix of an older run (rare): does the path without
    // it exist? Uses the unique index on `path`.
    let mut exists = c.prepare_cached("SELECT 1 FROM source_files WHERE path = ?1")?;
    let mut rows = st.query([a, b])?;
    let mut ch = Chunk::default();
    let mut dirs = LocalDirs {
        shared,
        last: String::new(),
        last_id: 0,
    };
    while let Some(r) = rows.next()? {
        // Skip rows with unreadable values (wrong type); paths lossy.
        let Ok(id) = r.get::<_, i64>(0) else { continue };
        let path: Cow<str> = match r.get_ref(1) {
            Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t),
            Ok(ValueRef::Integer(v)) => Cow::Owned(v.to_string()),
            Ok(ValueRef::Real(v)) => Cow::Owned(v.to_string()),
            _ => continue,
        };
        let size = r.get::<_, i64>(2).unwrap_or(0).max(0) as u64;
        let (kind, shown) = origin_of(&path, None, size);
        let (sd, name) = split_dir(&path);
        if !matches!(kind, StateKind::Current | StateKind::Carved)
            && let Some(plain) = legacy_shown(&path, sd, name, &mut exists)?
        {
            ch.shown.push((ch.ids.len() as u32, plain.into()));
        }
        let s = dirs.id(sd);
        let moved = *shown != *path;
        ch.sdir.push(s);
        ch.ddir.push(if moved {
            dirs.id(split_dir(&shown).0)
        } else {
            s
        });
        ch.versioned |= moved;
        ch.current.push(kind == StateKind::Current);
        ch.names.push_str(name);
        ch.name_end
            .push(u32::try_from(ch.names.len()).map_err(|_| too_large())?);
        ch.ids.push(id);
        ch.sizes.push(size);
    }
    Ok(ch)
}

/// Name of a deleted file of an older case file in the stacked view: its name without the
/// discriminator suffix (`twice.txt.81` → `twice.txt`), if that path exists in the same state.
/// Newer runs keep the true name and put the discriminator into the state (`mft#81`).
fn legacy_shown(
    path: &str,
    dir: Option<&str>,
    name: &str,
    exists: &mut rusqlite::CachedStatement<'_>,
) -> rusqlite::Result<Option<String>> {
    if split_state(path)
        .0
        .is_none_or(|s| s.contains(flown6_image::STATE_DISC))
    {
        return Ok(None);
    }
    let Some((plain, _)) = flown6_image::versions::legacy_dup_suffix(name) else {
        return Ok(None);
    };
    let unique = match dir {
        Some(d) => format!("{d}/{plain}"),
        None => plain.clone(),
    };
    Ok(exists.exists([unique])?.then_some(plain))
}

/// Runs `jobs` on `c` and, with `pool`, on up to `workers - 1` further connections from the pool
/// (waiting for one if needed). Results in job order. Unlike [`crate::pool::Pool::scatter`] not
/// tied to a request: the index build runs on its own thread and must not be cut short.
fn run_jobs<T: Send>(
    c: &Connection,
    pool: Option<&crate::pool::Pool>,
    jobs: usize,
    workers: usize,
    f: &(dyn Fn(&Connection, usize) -> rusqlite::Result<T> + Sync),
) -> rusqlite::Result<Vec<T>> {
    let Some(pool) = pool else {
        return (0..jobs).map(|i| f(c, i)).collect();
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::atomic::AtomicBool::new(false);
    let slots: Vec<Mutex<Option<rusqlite::Result<T>>>> =
        (0..jobs).map(|_| Mutex::new(None)).collect();
    let run = |conn: &Connection| {
        while !failed.load(std::sync::atomic::Ordering::SeqCst) {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if i >= jobs {
                return;
            }
            let r = f(conn, i);
            if r.is_err() {
                failed.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        }
    };
    std::thread::scope(|s| {
        for _ in 1..workers.min(jobs) {
            s.spawn(|| {
                if let Ok(conn) = pool.get() {
                    run(&conn);
                }
            });
        }
        run(c);
    });
    let mut out = Vec::with_capacity(jobs);
    for slot in slots {
        match slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some(r) => out.push(r?),
            None => {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                    None,
                ));
            }
        }
    }
    Ok(out)
}

/// Returns free memory to the system after a build: otherwise glibc keeps it in the
/// arenas of the threads that worked on reading and sorting.
fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` only releases free blocks of the allocator arenas; no pointer of the
    // program becomes invalid.
    unsafe {
        libc::malloc_trim(0);
    }
}

fn scan_records(c: &Connection, derived: bool, min: i64, span: u64) -> rusqlite::Result<Records> {
    // Counters per source file from the jobs (schema 5) instead of one pass over all
    // artifacts (without an index on `source_file_id` SQLite reads the whole table for that).
    let sql = if derived {
        "SELECT source_file_id, n FROM segments"
    } else {
        "SELECT source_file_id, count(*) FROM artifacts GROUP BY 1"
    };
    let mut st = c.prepare(sql)?;
    let mut rows = st.query([])?;
    let by_id = span <= MAX_ID_SPAN;
    let mut table = vec![0u32; if by_id { span as usize } else { 0 }];
    let mut pairs = vec![];
    while let Some(r) = rows.next()? {
        let (Ok(id), Ok(n)) = (r.get::<_, i64>(0), r.get::<_, i64>(1)) else {
            continue;
        };
        let n = n.clamp(0, u32::MAX as i64) as u32;
        if by_id {
            if let Some(t) = id
                .checked_sub(min)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| table.get_mut(i))
            {
                *t = t.saturating_add(n);
            }
        } else {
            pairs.push((id, n));
        }
    }
    Ok(if by_id {
        Records::ById(table)
    } else {
        Records::Pairs(pairs)
    })
}

fn scan_media(c: &Connection) -> rusqlite::Result<Vec<(i64, i64)>> {
    let mut st = c.prepare(
        "SELECT rowid, source_file_id, sha256 FROM media WHERE source_file_id IS NOT NULL AND offset IS NULL",
    )?;
    let mut rows = st.query([])?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        let ok = matches!(
            r.get_ref(2),
            Ok(ValueRef::Text(_) | ValueRef::Integer(_) | ValueRef::Real(_))
        );
        if let (Ok(rowid), Ok(id), true) = (r.get::<_, i64>(0), r.get::<_, i64>(1), ok) {
            out.push((id, rowid));
        }
    }
    Ok(out)
}

/// Reads the file list of the case file: `source_files` in ID ranges, `segments` (or
/// `artifacts`) and `media` once each sequentially, in parallel on several connections with `pool`.
fn load_index(
    c: &Connection,
    derived: bool,
    pool: Option<&crate::pool::Pool>,
) -> ApiResult<CaseIndex> {
    // Separately: SQLite reads only a single min()/max() directly at the edge of the tree; both in
    // one query read the whole table.
    let min: Option<i64> = c.query_row("SELECT min(id) FROM source_files", [], |r| r.get(0))?;
    let max: Option<i64> = c.query_row("SELECT max(id) FROM source_files", [], |r| r.get(0))?;
    let (min, max) = (min.unwrap_or(1), max.unwrap_or(0));
    let span = if max >= min {
        (max as i128 - min as i128 + 1) as u128
    } else {
        0
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8);
    let k: u128 = match span {
        0 => 0,
        s if s < 200_000 => 1,
        // More ranges than threads: `segments` and `media` take two of them.
        _ => 2 * workers as u128,
    };
    let ranges: Vec<(i64, i64)> = (0..k)
        .map(|i| {
            let a = min as i128 + (span * i / k) as i128;
            let b = min as i128 + (span * (i + 1) / k) as i128 - 1;
            (a as i64, b as i64)
        })
        .collect();
    let span64 = u64::try_from(span).unwrap_or(u64::MAX);
    let ph = Phases::new("index");
    let shared = SharedDirs::new();
    let job = |conn: &Connection, i: usize| -> rusqlite::Result<Part> {
        match i {
            0 => scan_records(conn, derived, min, span64).map(Part::Records),
            1 => scan_media(conn).map(Part::Media),
            _ => scan_chunk(conn, ranges[i - 2], &shared).map(|c| Part::Files(Box::new(c))),
        }
    };
    let jobs = 2 + ranges.len();
    let parts = run_jobs(c, pool, jobs, workers, &job)?;
    ph.mark("read");
    let mut records = None;
    let mut media = vec![];
    let mut chunks = vec![];
    for p in parts {
        match p {
            Part::Records(r) => records = Some(r),
            Part::Media(m) => media = m,
            Part::Files(ch) => chunks.push(ch),
        }
    }
    // Merge chunks (in ID order).
    let n: usize = chunks.iter().map(|c| c.ids.len()).sum();
    let mut ids: Vec<i64> = Vec::with_capacity(n);
    let mut d = CaseData {
        ids: Ids::Dense(0),
        sizes: Vec::with_capacity(n),
        names: String::new(),
        name_end: Vec::with_capacity(n),
        dirs: Arc::new(DirTable::from_paths(vec![Arc::from("")], Some(vec![0]))),
        sdir: Vec::with_capacity(n),
        records: vec![],
        media: vec![],
        shown: HashMap::new(),
    };
    let mut ddir: Vec<u32> = Vec::with_capacity(n);
    let mut current: Vec<bool> = Vec::with_capacity(n);
    let mut versioned = false;
    for ch in chunks {
        d.sdir.extend_from_slice(&ch.sdir);
        ddir.extend_from_slice(&ch.ddir);
        let base = d.names.len();
        d.names.push_str(&ch.names);
        for e in ch.name_end {
            d.name_end
                .push(u32::try_from(base + e as usize).map_err(|_| {
                    ApiError(StatusCode::INTERNAL_SERVER_ERROR, too_large().to_string())
                })?);
        }
        let first = ids.len() as u32;
        d.shown
            .extend(ch.shown.into_iter().map(|(r, n)| (first + r, n)));
        ids.extend(ch.ids);
        d.sizes.extend(ch.sizes);
        current.extend(ch.current);
        versioned |= ch.versioned;
    }
    ph.mark("merged");
    let (paths, parents) = shared.into_paths();
    d.dirs = Arc::new(DirTable::from_paths(paths, Some(parents)));
    let dense = ids.first().is_some_and(|&a| {
        ids.iter()
            .enumerate()
            .all(|(i, &x)| x.wrapping_sub(a) == i as i64)
    });
    d.ids = if dense || ids.is_empty() {
        Ids::Dense(ids.first().copied().unwrap_or(0))
    } else {
        Ids::List(ids)
    };
    // Assign records and media to the rows.
    d.records = match records {
        Some(Records::ById(t)) if matches!(d.ids, Ids::Dense(b) if b == min) && t.len() == n => t,
        Some(Records::ById(t)) => (0..n as u32)
            .map(|r| {
                usize::try_from(d.id(r) - min)
                    .ok()
                    .and_then(|i| t.get(i))
                    .copied()
                    .unwrap_or(0)
            })
            .collect(),
        Some(Records::Pairs(p)) => {
            let mut v = vec![0u32; n];
            for (id, k) in p {
                if let Some(r) = d.row_of(id) {
                    v[r as usize] = v[r as usize].saturating_add(k);
                }
            }
            v
        }
        None => vec![0; n],
    };
    let mut m: Vec<(u32, i64)> = media
        .into_iter()
        .filter_map(|(id, rowid)| Some((d.row_of(id)?, rowid)))
        .collect();
    // Several media of one file: the last one read applies.
    m.sort_by_key(|x| x.0);
    let mut media: Vec<(u32, i64)> = Vec::with_capacity(m.len());
    for x in m {
        match media.last_mut() {
            Some(l) if l.0 == x.0 => *l = x,
            _ => media.push(x),
        }
    }
    d.media = media;
    let mut view = Tree::build(
        d.dirs.clone(),
        &ddir,
        &CaseRows {
            d: &d,
            current: &current,
            stacked: true,
        },
        true,
    );
    drop((ddir, current));
    ph.mark("tree");
    let d = d.permuted(&mut view.members);
    ph.mark("reordered");
    if ph.on {
        flown6_log::say(&format!(
            "[files] index size: {} MB ({} rows, {} folders)",
            (d.heap() + view.heap()) >> 20,
            d.len(),
            d.dirs.len()
        ));
    }
    let view = Arc::new(view);
    let plain = OnceLock::new();
    if !versioned && view.starts.is_none() && d.shown.is_empty() {
        // No versions: stacked and unstacked are the same tree.
        let _ = plain.set(view.clone());
    }
    let out = CaseIndex {
        data: d,
        view,
        plain,
        inverse: OnceLock::new(),
    };
    Ok(out)
}

/// Index over the entries of the image: row in the case file per entry, stacked view; the
/// unstacked one on demand.
struct ImageIndex {
    /// Exhibit of a case with several images (paths in the view with this prefix).
    prefix: Option<String>,
    case_row: Vec<u32>,
    view: Tree,
    plain: OnceLock<Tree>,
}

impl ImageIndex {
    fn build(entries: &[Entry], case: &CaseIndex, prefix: Option<&str>) -> ImageIndex {
        let case_row: Vec<u32> = entries
            .iter()
            .map(|e| case.lookup(&with_prefix(prefix, &e.path)).unwrap_or(NONE))
            .collect();
        let mut dirs = Dirs::default();
        let row_dir: Vec<u32> = entries
            .iter()
            .map(|e| {
                let full = with_prefix(prefix, &e.path);
                let (_, shown) = origin_of(&full, entry_state(e), e.size);
                dirs.id(split_dir(&shown).0)
            })
            .collect();
        let view = Tree::build(
            Arc::new(DirTable::from_paths(dirs.paths, None)),
            &row_dir,
            &ImageRows {
                entries,
                case_row: &case_row,
                prefix,
            },
            true,
        );
        ImageIndex {
            prefix: prefix.map(str::to_string),
            case_row,
            view,
            plain: OnceLock::new(),
        }
    }

    fn rows<'a>(&'a self, entries: &'a [Entry]) -> ImageRows<'a> {
        ImageRows {
            entries,
            case_row: &self.case_row,
            prefix: self.prefix.as_deref(),
        }
    }

    fn plain(&self, entries: &[Entry]) -> &Tree {
        self.plain.get_or_init(|| {
            let mut dirs = Dirs::default();
            let row_dir: Vec<u32> = entries
                .iter()
                .map(|e| dirs.id(split_dir(&with_prefix(self.prefix.as_deref(), &e.path)).0))
                .collect();
            Tree::build(
                Arc::new(DirTable::from_paths(dirs.paths, None)),
                &row_dir,
                &self.rows(entries),
                false,
            )
        })
    }
}

/// Listing of one exhibit of a case with several images (fall): over the entries of its image,
/// with the paths of the case index (`<prefix>/…`). `None`: image missing or unreadable, then
/// the exhibit is listed from the case index.
struct Exhibit {
    index: Option<ImageIndex>,
}

/// Exhibit of a fall that `path` lies in (first path component, if it is a prefix with an
/// image). Paths outside an exhibit (root, `[carved]/…`) are listed from the case index.
fn exhibit_of<'p>(p: &PrefixedImages, path: &'p str) -> Option<&'p str> {
    let first = path.split('/').next()?;
    p.prefixes().any(|x| x == first).then_some(first)
}

/// Listing of an exhibit; built once on its own thread when the exhibit is first opened. Only
/// this exhibit's image is opened and enumerated (all images of a large fall can take minutes
/// and many gigabytes); other exhibits and endpoints do not wait for it.
fn exhibit(st: &AppRef, prefix: &str, idx: &Arc<CaseIndex>) -> ApiResult<Arc<Exhibit>> {
    let (bg, make) = exhibit_build(st, prefix, idx);
    Background::get(&bg, "files-exhibit", make)
}

/// Like [`exhibit`] without waiting: `None` while the image is being read (the build is started
/// if needed). Listings then come from the case index first (what the user sees at once) and
/// are completed from the image when it is ready.
fn exhibit_now(st: &AppRef, prefix: &str, idx: &Arc<CaseIndex>) -> Option<ApiResult<Arc<Exhibit>>> {
    let (bg, make) = exhibit_build(st, prefix, idx);
    Background::peek(&bg, "files-exhibit", make)
}

#[allow(clippy::type_complexity)]
fn exhibit_build(
    st: &AppRef,
    prefix: &str,
    idx: &Arc<CaseIndex>,
) -> (
    Arc<Background<Exhibit>>,
    impl FnOnce() -> ApiResult<Exhibit> + Send + 'static,
) {
    let bg = st
        .files
        .exhibits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(prefix.to_string())
        .or_default()
        .clone();
    let (st2, idx2, pfx) = (st.clone(), idx.clone(), prefix.to_string());
    (bg, move || {
        let ph = Phases::new("exhibit");
        let img = st2
            .image
            .as_deref()
            .and_then(|i| i.prefixed())
            .and_then(|p| p.part_image(&pfx));
        let index = img.map(|i| ImageIndex::build(i.entries(), &idx2, Some(&pfx)));
        ph.mark(&format!(
            "{pfx}: {} entries",
            img.map_or(0, |i| i.entries().len())
        ));
        Ok(Exhibit { index })
    })
}

/// Index of the case file; built once on its own thread with its own connections (see
/// [`Background::get`]).
fn case_index(st: &AppRef) -> ApiResult<Arc<CaseIndex>> {
    Background::get(&st.files.case, "files-index", case_index_build(st))
}

/// The case index for the folder filter (ADR 0069); waits for the build like a listing.
pub(crate) fn case_index_for(st: &AppRef) -> ApiResult<Arc<CaseIndex>> {
    case_index(st)
}

/// Like [`case_index`] without waiting (`None`: being built).
fn case_index_now(st: &AppRef) -> Option<ApiResult<Arc<CaseIndex>>> {
    Background::peek(&st.files.case, "files-index", case_index_build(st))
}

fn case_index_build(st: &AppRef) -> impl FnOnce() -> ApiResult<CaseIndex> + Send + 'static {
    let st2 = st.clone();
    move || {
        let conn = st2
            .pool
            .get()
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        load_index(&conn, st2.derived.is_some(), Some(&st2.pool))
    }
}

/// Root of a fall while the case index is being built: the exhibits, without counts
/// (`pending`; asking again later gives the full listing).
fn pending_root(p: &PrefixedImages) -> J {
    let mut names: Vec<&str> = p.prefixes().collect();
    names.sort_unstable();
    let dirs: Vec<J> = names
        .into_iter()
        .map(|n| json!({ "name": n, "path": n, "kind": "dir", "files": null, "size": null, "inCase": null }))
        .collect();
    json!({
        "dir": "", "dirs": dirs, "files": [], "totalFiles": 0, "truncated": false, "offset": 0,
        "flat": false, "source": "image", "pending": true, "imageFiles": null, "caseFiles": null,
    })
}

/// Listing of the single image, built once on its own thread (like [`case_index`]): a request
/// that runs out of time neither aborts the build (minutes for a large image) nor starts a
/// second one, and other requests are not held inside the first one's build.
fn image_index(st: &AppRef, idx: &Arc<CaseIndex>) -> ApiResult<Arc<ImageIndex>> {
    let (st2, idx2) = (st.clone(), idx.clone());
    Background::get(&st.files.image, "files-image", move || {
        let entries = st2.image.as_deref().map_or(&[][..], |i| i.entries());
        let i = ImageIndex::build(entries, &idx2, None);
        trim();
        Ok(i)
    })
}

// ---------------------------------------------------------------------------------------------
// Details per displayed row

/// Loaded afterwards from `source_files` (and `media`) for a displayed row.
struct Fetched {
    size: u64,
    sha256: String,
    md5: String,
    mtime: Option<i64>,
    ctime: Option<i64>,
    atime: Option<i64>,
    btime: Option<i64>,
    /// `source_files.local_times` (schema 11, ADR 0088).
    local_times: Option<String>,
    /// SHA-256, MIME type and whether a thumbnail exists, if the file is a medium.
    media: Option<(String, Option<String>, bool)>,
}

/// Loads hashes and timestamps of the rows `rows` of the case file by ID.
fn fetch(
    c: &Connection,
    d: &CaseData,
    rows: impl IntoIterator<Item = u32>,
) -> ApiResult<HashMap<u32, Fetched>> {
    let mut rs: Vec<u32> = rows.into_iter().collect();
    rs.sort_unstable();
    rs.dedup();
    let mut out = HashMap::with_capacity(rs.len());
    if rs.is_empty() {
        return Ok(out);
    }
    // Cases before schema 11 have no `local_times` column: all times are UTC there.
    let local = if flown6_case::has_column(c, "source_files", "local_times") {
        "local_times"
    } else {
        "NULL"
    };
    let mut st = c.prepare_cached(&format!(
        "SELECT size, sha256, md5, mtime, ctime, atime, btime, {local} FROM source_files WHERE id = ?1"
    ))?;
    let mut sm =
        c.prepare_cached("SELECT sha256, mime, thumb IS NOT NULL FROM media WHERE rowid = ?1")?;
    for r in rs {
        let mut q = st.query([d.id(r)])?;
        let Some(x) = q.next()? else { continue };
        let mut f = Fetched {
            size: x.get::<_, i64>(0).unwrap_or(0).max(0) as u64,
            sha256: crate::api::text_lossy(x, 1).unwrap_or_default(),
            md5: crate::api::text_lossy(x, 2).unwrap_or_default(),
            mtime: x.get(3).unwrap_or(None),
            ctime: x.get(4).unwrap_or(None),
            atime: x.get(5).unwrap_or(None),
            btime: x.get(6).unwrap_or(None),
            local_times: crate::api::text_lossy(x, 7).filter(|t| !t.is_empty()),
            media: None,
        };
        if let Some(m) = d.media_rowid(r) {
            let mut q = sm.query([m])?;
            if let Some(y) = q.next()? {
                let thumb = y.get::<_, Option<i64>>(2).unwrap_or(None).unwrap_or(0) == 1;
                f.media =
                    crate::api::text_lossy(y, 0).map(|s| (s, crate::api::text_lossy(y, 1), thumb));
            }
        }
        out.insert(r, f);
    }
    Ok(out)
}

fn case_file(d: &CaseData, r: u32, f: Option<&Fetched>) -> CaseFile {
    CaseFile {
        sha256: f.map(|f| f.sha256.clone()).unwrap_or_default(),
        md5: f.map(|f| f.md5.clone()).unwrap_or_default(),
        records: d.records.get(r as usize).copied().unwrap_or(0) as i64,
        media: f.and_then(|f| f.media.as_ref().map(|m| m.0.clone())),
        mime: f.and_then(|f| f.media.as_ref().and_then(|m| m.1.clone())),
        has_thumb: f.and_then(|f| f.media.as_ref()).is_some_and(|m| m.2),
    }
}

/// Comparison key of a version: size, modification time, hash (if in the case).
type Key = (u64, Option<i64>, Option<String>);

fn version_key<R: Rows>(rows: &R, r: u32, got: &HashMap<u32, Fetched>) -> Key {
    let f = rows.file_row(r, got);
    let h = rows
        .case_row(r)
        .and_then(|cr| got.get(&cr))
        .map(|x| x.sha256.clone())
        .filter(|h| !h.is_empty() && !content_unknown(&f.path, f.size, f.recorded_size));
    (f.size, f.mtime, h)
}

fn cmp_version(kind: StateKind, k: &Key, cur: Option<&Key>) -> Compare {
    compare(
        kind,
        (k.0, k.1, k.2.as_deref()),
        cur.map(|c| (c.0, c.1, c.2.as_deref())),
    )
}

/// JSON rows of the positions `ps`; name relative to the folder (`prefix` bytes including `/`).
fn files_json<R: Rows>(
    c: &Connection,
    d: &CaseData,
    tree: &Tree,
    rows: &R,
    ps: &[u32],
    prefix: usize,
    stacked: bool,
) -> ApiResult<Vec<J>> {
    // Displayed versions, all of them when stacked (for comparison with today's state).
    let need = ps.iter().flat_map(|&p| {
        let m = tree.members(p);
        if stacked { m } else { &m[..1] }
    });
    let got = fetch(c, d, need.filter_map(|&r| rows.case_row(r)))?;
    Ok(ps
        .iter()
        .map(|&p| {
            let m = tree.members(p);
            let first = m[0];
            let shown = tree.path(p, rows);
            let row = rows.file_row(first, &got);
            let case = rows
                .case_row(first)
                .map(|cr| case_file(d, cr, got.get(&cr)));
            let stack = stacked.then(|| {
                let kind = rows.kind(first);
                let cur = (kind == StateKind::Current).then(|| version_key(rows, first, &got));
                let differs = m[1..]
                    .iter()
                    .filter(|&&r| {
                        cmp_version(rows.kind(r), &version_key(rows, r, &got), cur.as_ref())
                            == Compare::Differs
                    })
                    .count() as u32;
                (kind, m.len() as u32 - 1, differs)
            });
            row_json_stacked(
                &row,
                &shown[prefix.min(shown.len())..],
                case.as_ref(),
                Some(&shown),
                stack,
            )
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------
// API

/// File contents are streamed from the image or the store and stay outside the storage
/// interface.
pub fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/files/content", get(content))
        .route("/api/files/onenote", get(onenote))
}

/// Larger OneNote files are not parsed for the viewer (the whole file is read once).
const ONENOTE_VIEW_MAX: usize = 512 << 20;

/// The whole file and its model are in memory while it is parsed: one after the other, however
/// many ask.
static ONENOTE_PARSING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// A OneNote section or table of contents read into its plain model (ADR 0092), for the
/// Explorer's OneNote tab: pages with text, times and authors, embedded files with the paths
/// under which the image lists them (`filePaths`, relative to `[onenote]/<path>/`). The bytes
/// come through [`content`], so hash set blocking and the media store apply as for the download.
async fn onenote(State(st): State<AppRef>, Query(q): Query<ContentQuery>) -> Response {
    let ask = |headers: HeaderMap| {
        content(
            State(st.clone()),
            Query(ContentQuery {
                path: q.path.clone(),
            }),
            headers,
        )
    };
    // The beginning first: any other file is refused without reading it.
    let mut head = HeaderMap::new();
    head.insert(header::RANGE, HeaderValue::from_static("bytes=0-1023"));
    let resp = ask(head).await;
    if !resp.status().is_success() {
        return resp;
    }
    let start = axum::body::to_bytes(resp.into_body(), 1024).await;
    if !start.is_ok_and(|b| flown6_onenote::detect(&b).is_some()) {
        return ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            flown6_onenote::Error::NotOneNote.to_string(),
        )
        .into_response();
    }
    let _one = ONENOTE_PARSING.acquire().await;
    let resp = ask(HeaderMap::new()).await;
    if !resp.status().is_success() {
        return resp;
    }
    let bytes = match axum::body::to_bytes(resp.into_body(), ONENOTE_VIEW_MAX).await {
        Ok(b) => b,
        Err(_) => {
            return ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "OneNote file too large for the viewer".into(),
            )
            .into_response();
        }
    };
    let parsed = tokio::task::spawn_blocking(move || {
        flown6_onenote::parse(&bytes).map(|doc| {
            let paths = doc.file_paths();
            (doc, paths)
        })
    })
    .await;
    match parsed {
        Ok(Ok((doc, paths))) => {
            let mut v = serde_json::to_value(&doc).unwrap_or(J::Null);
            if let J::Object(m) = &mut v {
                m.insert("filePaths".into(), json!(paths));
            }
            Json(v).into_response()
        }
        Ok(Err(e)) => ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()).into_response(),
        Err(_) => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "OneNote file could not be read".into(),
        )
        .into_response(),
    }
}

/// Listing and versions: queries of the storage interface.
pub fn store_routes() -> Router<StoreRef> {
    Router::new()
        .route("/api/files", get(list))
        .route("/api/files/versions", get(versions))
}

/// Arguments of the file listing (`/api/files`).
#[derive(Deserialize, Debug, Clone)]
pub struct ListQuery {
    #[serde(default)]
    dir: String,
    #[serde(default)]
    q: Option<String>,
    /// All files under `dir` flat (without folder rows), name relative to `dir`.
    #[serde(default)]
    recursive: bool,
    /// Page of the flat list (recursive or with `q`).
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
    /// Merge the versions of a path into one row (default); `false`: each one separately.
    #[serde(default = "yes")]
    stack: bool,
    /// Order of the files of a folder (not of flat lists): `name|size|mtime|btime` with
    /// `.asc|.desc` (files-04). Without it: by name as stored.
    #[serde(default)]
    sort: Option<String>,
}

fn yes() -> bool {
    true
}

fn row_json_stacked(
    f: &FileRow,
    name: &str,
    case: Option<&CaseFile>,
    orig: Option<&str>,
    stack: Option<(StateKind, u32, u32)>,
) -> J {
    let mut j = row_base(f, name, case);
    if let Some(o) = orig.filter(|o| *o != f.path) {
        j["orig"] = json!(o);
    }
    if let Some((kind, versions, differs)) = stack {
        if kind != StateKind::Current {
            j["state"] = json!(kind.as_str());
        }
        if versions > 0 {
            j["versions"] = json!(versions);
        }
        if differs > 0 {
            j["differs"] = json!(differs);
        }
    }
    j
}

fn row_base(f: &FileRow, name: &str, case: Option<&CaseFile>) -> J {
    let mut j = row_base_fields(f, name, case);
    if let Some(n) = f.recorded_size {
        j["recordedSize"] = json!(n);
    }
    if let Some(l) = &f.local_times {
        // Only for files with local times (FAT, ZIP DOS times …): keeps pages of UTC files small.
        j["localTimes"] = json!(l.split(',').filter(|x| !x.is_empty()).collect::<Vec<_>>());
    }
    j
}

fn row_base_fields(f: &FileRow, name: &str, case: Option<&CaseFile>) -> J {
    // Name only or content overwritten: no hash, also for case files written before the
    // engine stopped hashing such entries (they carry the SHA-256 of zero bytes).
    let unknown = content_unknown(&f.path, f.size, f.recorded_size);
    let mut j = json!({
        "name": name, "path": f.path, "kind": "file", "size": f.size,
        "mtime": f.mtime, "ctime": f.ctime, "atime": f.atime, "btime": f.btime,
        "inCase": case.is_some(),
        "sha256": case.map(|c| c.sha256.clone()).filter(|h| !unknown && !h.is_empty()),
        "md5": case.map(|c| c.md5.clone()).filter(|m| !unknown && !m.is_empty()),
        "records": case.map_or(0, |c| c.records),
        "media": case.and_then(|c| c.media.clone()).filter(|_| !unknown),
        "mime": case.and_then(|c| c.mime.clone()),
        "hasThumb": case.is_some_and(|c| c.has_thumb),
    });
    if unknown {
        j["contentUnknown"] = json!(true);
    }
    j
}

/// How the table requests a listing.
#[derive(Default)]
struct ListOpts<'a> {
    q: Option<&'a str>,
    recursive: bool,
    offset: usize,
    limit: Option<usize>,
    stack: bool,
    sort: Option<FileSort>,
}

/// Sort key of a folder's files (files-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SortKey {
    Name,
    Size,
    Mtime,
    Btime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FileSort {
    key: SortKey,
    desc: bool,
}

impl FileSort {
    /// `name|size|mtime|btime` with an optional `.asc|.desc`; anything else: `None`.
    fn parse(s: &str) -> Option<FileSort> {
        let (k, d) = s.rsplit_once('.').unwrap_or((s, "asc"));
        let key = match k {
            "name" => SortKey::Name,
            "size" => SortKey::Size,
            "mtime" => SortKey::Mtime,
            "btime" => SortKey::Btime,
            _ => return None,
        };
        let desc = match d {
            "asc" => false,
            "desc" => true,
            _ => return None,
        };
        Some(FileSort { key, desc })
    }
}

/// Folders sorted on request, kept for paging through them (a few, the most recent last). The
/// order is computed in memory when asked for; there is no persistent index (files-04).
type SortedDirs = Mutex<Vec<((usize, usize, String, FileSort), Arc<Vec<u32>>)>>;
const SORTED_DIRS: usize = 8;

fn sorted_dirs() -> &'static SortedDirs {
    static S: std::sync::OnceLock<SortedDirs> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

/// The positions of a folder's files (`direct`) in the order `sort`: by the value of the
/// displayed version (the first member), empty times last in both directions, ties by name.
/// Cached per tree, folder and order, so paging through a sorted folder sorts once.
fn sorted_direct<R: Rows>(
    c: &Connection,
    data: &CaseData,
    tree: &Tree,
    rows: &R,
    dir: &str,
    direct: &[u32],
    sort: FileSort,
) -> ApiResult<Arc<Vec<u32>>> {
    let key = (
        tree as *const Tree as usize,
        direct.as_ptr() as usize,
        dir.to_string(),
        sort,
    );
    {
        let g = sorted_dirs().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, v)) = g.iter().find(|(k, v)| *k == key && v.len() == direct.len()) {
            return Ok(v.clone());
        }
    }
    let firsts: Vec<u32> = direct.iter().map(|&p| tree.first(p)).collect();
    let times = |pick: fn(&FileRow) -> Option<i64>| -> ApiResult<Vec<Option<i64>>> {
        let empty = HashMap::new();
        let mut v: Vec<Option<i64>> = firsts
            .iter()
            .map(|&r| pick(&rows.file_row(r, &empty)))
            .collect();
        // Rows of the case file carry their times only in the database: read those missing.
        let missing: Vec<u32> = firsts
            .iter()
            .zip(&v)
            .filter(|(_, t)| t.is_none())
            .filter_map(|(&r, _)| rows.case_row(r))
            .collect();
        if !missing.is_empty() {
            let got = fetch(c, data, missing)?;
            for (i, &r) in firsts.iter().enumerate() {
                if v[i].is_none() && rows.case_row(r).is_some() {
                    // As in `files_json`: the details are keyed by the row in the case file.
                    v[i] = pick(&rows.file_row(r, &got));
                }
            }
        }
        Ok(v)
    };
    let mut order: Vec<usize> = (0..direct.len()).collect();
    let name = |i: usize| rows.name(firsts[i]);
    let by_name = |a: usize, b: usize| {
        name(a)
            .to_lowercase()
            .cmp(&name(b).to_lowercase())
            .then_with(|| name(a).cmp(name(b)))
            .then(a.cmp(&b))
    };
    match sort.key {
        SortKey::Name => order.sort_by(|&a, &b| by_name(a, b)),
        SortKey::Size => {
            let size: Vec<u64> = firsts.iter().map(|&r| rows.size(r)).collect();
            order.sort_by(|&a, &b| size[a].cmp(&size[b]).then_with(|| by_name(a, b)));
        }
        SortKey::Mtime | SortKey::Btime => {
            let t = if sort.key == SortKey::Mtime {
                times(|f| f.mtime)?
            } else {
                times(|f| f.btime)?
            };
            // Empty times last, also when descending (the direction is applied below).
            order.sort_by(|&a, &b| match (t[a], t[b]) {
                (Some(x), Some(y)) => x.cmp(&y).then_with(|| by_name(a, b)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => by_name(a, b),
            });
            if sort.desc {
                let timed = order.iter().take_while(|&&i| t[i].is_some()).count();
                order[..timed].reverse();
                let out: Arc<Vec<u32>> = Arc::new(order.iter().map(|&i| direct[i]).collect());
                return Ok(remember(key, out));
            }
        }
    }
    if sort.desc {
        order.reverse();
    }
    let out: Arc<Vec<u32>> = Arc::new(order.iter().map(|&i| direct[i]).collect());
    Ok(remember(key, out))
}

fn remember(key: (usize, usize, String, FileSort), v: Arc<Vec<u32>>) -> Arc<Vec<u32>> {
    let mut g = sorted_dirs().lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _)| *k != key);
    g.push((key, v.clone()));
    if g.len() > SORTED_DIRS {
        g.remove(0);
    }
    v
}

/// Content of a directory: subdirectories (with number and size of the files below them) and
/// files. With `q`: files under `dir` whose path contains `q` (case-insensitive).
/// With `recursive`: all files under `dir`, flat. Flat lists come page by page
/// (`offset`/`limit`); without `q` a page is a slice of the sorted list, without a counting loop.
///
/// Case with several images (fall): the root, `[carved]` and searches outside an exhibit come
/// from the case index (`source` stays `image`, `imageFiles` is `null`): listing them from the
/// images would open and enumerate all of them. Inside an exhibit (`<prefix>/…`) the listing
/// comes from that exhibit's image (`imageFiles`: its number of files); if the image is missing
/// or unreadable, from the case index (`source: case`, the image shows up in the warnings).
fn list_json(
    st: &AppRef,
    c: &Connection,
    idx: &Arc<CaseIndex>,
    dir: &str,
    o: &ListOpts,
) -> ApiResult<J> {
    let dir = dir.trim_matches('/');
    let from_case = || {
        let tree = if o.stack {
            idx.view.clone()
        } else {
            idx.plain()
        };
        list_tree(c, &idx.data, &tree, &idx.rows_for(o.stack), dir, o)
    };
    let mut pending = false;
    let (mut out, source, image_files) = match st.image.as_deref() {
        None => (from_case()?, "case", None),
        Some(img) => match img.prefixed() {
            None => {
                let entries = img.entries();
                let ii = image_index(st, idx)?;
                let rows = ii.rows(entries);
                let tree = if o.stack { &ii.view } else { ii.plain(entries) };
                (
                    list_tree(c, &idx.data, tree, &rows, dir, o)?,
                    "image",
                    Some(entries.len()),
                )
            }
            Some(p) => match exhibit_of(p, dir) {
                None => (from_case()?, "image", None),
                Some(prefix) => match exhibit_now(st, prefix, idx) {
                    // Image still being read: the files known from the case index at once.
                    None => {
                        pending = true;
                        (from_case()?, "image", None)
                    }
                    Some(ex) => match (&ex?.index, p.part_image(prefix)) {
                        (Some(ii), Some(part)) => {
                            let entries = part.entries();
                            let rows = ii.rows(entries);
                            let tree = if o.stack { &ii.view } else { ii.plain(entries) };
                            (
                                list_tree(c, &idx.data, tree, &rows, dir, o)?,
                                "image",
                                Some(entries.len()),
                            )
                        }
                        _ => (from_case()?, "case", None),
                    },
                },
            },
        },
    };
    out["source"] = json!(source);
    // The listing is preliminary (from the case index); asking again later gives the full one.
    out["pending"] = json!(pending);
    out["imageFiles"] = json!(image_files);
    out["caseFiles"] = json!(idx.data.len());
    Ok(out)
}

/// [`list_json`] over a tree (stacked or not).
fn list_tree<R: Rows>(
    c: &Connection,
    data: &CaseData,
    tree: &Tree,
    rows: &R,
    dir: &str,
    o: &ListOpts,
) -> ApiResult<J> {
    let prefix = if dir.is_empty() { 0 } else { dir.len() + 1 };
    let d = tree.find_dir(dir);
    let needle = o.q.map(str::to_lowercase).filter(|s| !s.is_empty());
    // Folders with more than `MAX_FILES` direct files are also fully reachable: page by page.
    let limit = o.limit.unwrap_or(MAX_FILES).clamp(1, MAX_FILES);
    if needle.is_some() || o.recursive {
        let (lo, hi) = d.map_or((0, 0), |d| {
            (tree.dirs[d as usize].lo, tree.dirs[d as usize].hi)
        });
        let (page, total) = match &needle {
            None => {
                let a = (lo as usize).saturating_add(o.offset).min(hi as usize);
                let b = a.saturating_add(limit).min(hi as usize);
                (
                    (a as u32..b as u32).collect::<Vec<u32>>(),
                    (hi - lo) as usize,
                )
            }
            Some(n) => tree.search(rows, (lo, hi), n, o.offset, limit),
        };
        let files = files_json(c, data, tree, rows, &page, prefix, o.stack)?;
        return Ok(json!({
            "dir": dir,
            "dirs": [],
            "files": files,
            "totalFiles": total,
            "truncated": o.offset + files.len() < total,
            "offset": o.offset,
            "flat": true,
        }));
    }
    let (dir_json, direct): (Vec<J>, &[u32]) = match d {
        None => (vec![], &[]),
        Some(d) => {
            let mut kids: Vec<u32> = tree.kids(d).to_vec();
            kids.sort_unstable_by(|&a, &b| tree.dir_name(a).cmp(tree.dir_name(b)));
            let dj = kids
                .iter()
                .map(|&k| {
                    let x = &tree.dirs[k as usize];
                    let name = tree.dir_name(k);
                    let path = if dir.is_empty() {
                        name.to_string()
                    } else {
                        format!("{dir}/{name}")
                    };
                    let mut j = json!({
                        "name": name, "path": path, "kind": "dir",
                        "files": (x.hi - x.lo) as u64, "size": x.size, "inCase": x.in_case as i64,
                    });
                    // Folder without a file present today: deleted.
                    if !x.current {
                        j["deleted"] = json!(true);
                    }
                    j
                })
                .collect();
            (dj, tree.direct_of(d))
        }
    };
    let sorted = match o.sort {
        Some(s) if !direct.is_empty() => Some(sorted_direct(c, data, tree, rows, dir, direct, s)?),
        _ => None,
    };
    let direct: &[u32] = sorted.as_deref().map_or(direct, |v| v.as_slice());
    let page: Vec<u32> = direct.iter().skip(o.offset).take(limit).copied().collect();
    let files = files_json(c, data, tree, rows, &page, prefix, o.stack)?;
    let total_files = direct.len();
    // Files in and below the folder, counted like the recursive listing (versions of a path
    // are one file when stacked).
    let below = d.map_or(0, |d| tree.dirs[d as usize].hi - tree.dirs[d as usize].lo);
    Ok(json!({
        "dir": dir,
        "dirs": dir_json,
        "files": files,
        "totalFiles": total_files,
        "filesBelow": below,
        "truncated": o.offset + files.len() < total_files,
        "offset": o.offset,
        "flat": false,
    }))
}

async fn list(State(st): State<StoreRef>, Query(q): Query<ListQuery>) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.files(&q)?))).await
}

/// One level of the directory tree or a flat, paginated list (`/api/files`).
pub(crate) fn list_blocking(c: &Connection, s2: &AppRef, q: &ListQuery) -> ApiResult<J> {
    let root = q.dir.trim_matches('/').is_empty() && q.q.is_none() && !q.recursive;
    if root
        && let Some(p) = s2.image.as_deref().and_then(|i| i.prefixed())
        && case_index_now(s2).is_none()
    {
        return Ok(pending_root(p));
    }
    let idx = case_index(s2)?;
    let o = ListOpts {
        q: q.q.as_deref(),
        recursive: q.recursive,
        offset: q.offset,
        limit: q.limit,
        stack: q.stack,
        sort: q.sort.as_deref().and_then(FileSort::parse),
    };
    list_json(s2, c, &idx, &q.dir, &o)
}

#[derive(Deserialize)]
struct VersionsQuery {
    /// Original path.
    path: String,
}

/// All versions of a path (ADR 0064): today, shadow copies, deleted; with comparison to the
/// current state (hash if both are in the case, otherwise size and modification time).
async fn versions(
    State(st): State<StoreRef>,
    Query(q): Query<VersionsQuery>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.file_versions(&q.path)?))).await
}

/// All versions of a path (`/api/files/versions`).
pub(crate) fn versions_blocking(c: &Connection, s2: &AppRef, path: &str) -> ApiResult<J> {
    let idx = case_index(s2)?;
    let path = path.trim_matches('/').to_string();
    let from_case = || versions_json(c, &idx.data, &idx.view, &idx.rows(), &path);
    let out = match s2.image.as_deref() {
        None => from_case()?,
        Some(img) => match img.prefixed() {
            None => {
                let ii = image_index(s2, &idx)?;
                versions_json(c, &idx.data, &ii.view, &ii.rows(img.entries()), &path)?
            }
            // Fall: from the exhibit's image (see `list_json`), else from the case index.
            Some(p) => match exhibit_of(p, &path) {
                None => from_case()?,
                Some(prefix) => {
                    let ex = match exhibit_now(s2, prefix, &idx) {
                        Some(ex) => Some(ex?),
                        None => None,
                    };
                    // `part_image` opens the image: only once its index is built.
                    let ready = ex
                        .as_ref()
                        .and_then(|e| e.index.as_ref())
                        .and_then(|ii| Some((ii, p.part_image(prefix)?)));
                    match ready {
                        Some((ii, part)) => {
                            versions_json(c, &idx.data, &ii.view, &ii.rows(part.entries()), &path)?
                        }
                        _ => from_case()?,
                    }
                }
            },
        },
    };
    Ok(json!({ "path": path, "versions": out }))
}

fn versions_json<R: Rows>(
    c: &Connection,
    data: &CaseData,
    tree: &Tree,
    rows: &R,
    path: &str,
) -> ApiResult<Vec<J>> {
    let Some(p) = tree.find(path, rows) else {
        return Ok(Vec::new());
    };
    let members = tree.members(p);
    let got = fetch(c, data, members.iter().filter_map(|&r| rows.case_row(r)))?;
    let cur = members
        .iter()
        .find(|&&r| rows.kind(r) == StateKind::Current)
        .map(|&r| version_key(rows, r, &got));
    Ok(members
        .iter()
        .map(|&r| {
            let kind = rows.kind(r);
            let row = rows.file_row(r, &got);
            let name = row.path.rsplit('/').next().unwrap_or("").to_string();
            let case = rows.case_row(r).map(|cr| case_file(data, cr, got.get(&cr)));
            let mut j = row_base(&row, &name, case.as_ref());
            j["state"] = json!(kind.as_str());
            if let Some(src) = rows.state(r) {
                j["source"] = json!(src);
            }
            if let StateKind::Snapshot(n) = kind {
                j["snapshot"] = json!(n);
            }
            j["compare"] = json!(if kind == StateKind::Current {
                Compare::Same.as_str()
            } else {
                cmp_version(kind, &version_key(rows, r, &got), cur.as_ref()).as_str()
            });
            j
        })
        .collect())
}

#[derive(Deserialize)]
struct ContentQuery {
    path: String,
}

/// Content of a file with range: from the image, otherwise from the media store (if the file is
/// there).
async fn content(
    State(st): State<AppRef>,
    Query(q): Query<ContentQuery>,
    headers: HeaderMap,
) -> Response {
    let path = q.path.trim_matches('/').to_string();
    let s2 = st.clone();
    let p2 = path.clone();
    let case = with_conn(&st, move |c| {
        let idx = case_index(&s2)?;
        // Fall: enumerate only this exhibit's image, on its own thread and within the time
        // budget of the request (reading below then finds the entry at once).
        if let Some(p) = s2.image.as_deref().and_then(|i| i.prefixed())
            && let Some(prefix) = exhibit_of(p, &p2)
        {
            exhibit(&s2, prefix, &idx)?;
        }
        let Some(r) = idx.lookup(&p2) else {
            return Ok(None);
        };
        let got = fetch(c, &idx.data, [r])?;
        Ok(Some(case_file(&idx.data, r, got.get(&r))))
    })
    .await;
    let case = match case {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    // The file is blocked via its own hash (`source_files`) or via that of the medium
    // it is: even a file without an entry in `media` never gives out blocked content.
    if let Some(cf) = &case
        && (st.blocked(&cf.sha256, Some(&cf.md5))
            || cf
                .media
                .as_ref()
                .is_some_and(|m| st.blocked(m, Some(&cf.md5))))
    {
        return ApiError(
            StatusCode::FORBIDDEN,
            "Hash set match: content blocked".into(),
        )
        .into_response();
    }
    let range_h = headers.get(header::RANGE).cloned();
    let st2 = st.clone();
    let name = q.path.rsplit('/').next().unwrap_or("").to_string();
    // Streamed from a blocking thread (the image's reader borrows the image): memory per
    // request stays at a few chunks however large the file or range, so neither whole files nor
    // ranges need a size limit (formerly 256 MiB whole, 16 MiB per range).
    let res = crate::media::blocking_stream(move |starter| {
        // Source: image, otherwise media store. In a case, an exhibit may have no image: then
        // from the media store.
        let image = st2
            .image
            .as_deref()
            .and_then(|i| i.entry(&path).map(|e| (i, e.size)));
        let (size, mut reader): (u64, Box<dyn flown6_image::ReadSeek + '_>) =
            if let Some((img, size)) = image {
                // A file read straight from the image (not in the case) has no stored hash: it
                // is hashed here first (once per image and path), so the hash set blocks it like
                // a case file before a single byte is streamed.
                if case.is_none() && has_blocklist(&st2) {
                    let (sha256, md5) = image_file_hashes(&st2, img, &path)?;
                    if st2.blocked(&sha256, Some(&md5)) {
                        return Err(Box::new(
                            ApiError(
                                StatusCode::FORBIDDEN,
                                "Hash set match: content blocked".into(),
                            )
                            .into_response(),
                        ));
                    }
                }
                (size, img.open(&path).map_err(not_found)?)
            } else if let Some(sha) = case.as_ref().and_then(|c| c.media.clone())
                && let Some(loc) = st2.media_file(&sha)
                && let Ok(f) = loc.region()
            {
                // In the ZIP (ADR 0036) a range of the file: position 0 is the start of the medium.
                (loc.len, Box::new(f))
            } else {
                // With the image loaded, a path that is neither in it nor in the case does not
                // exist: say so instead of pointing to the missing image.
                let msg = if st2.image.is_some() && case.is_none() {
                    "File not found in the image"
                } else {
                    "Content not available: without image only files in the media store"
                };
                return Err(Box::new(
                    ApiError(StatusCode::NOT_FOUND, msg.into()).into_response(),
                ));
            };
        let req = crate::media::parse_range(range_h.as_ref(), size);
        let (status, start, len) = crate::media::range_response(&req, size)?;
        reader.seek(SeekFrom::Start(start)).map_err(not_found)?;
        // The head decides the content type (only for responses from the start); it is read
        // before the headers go out, so a read error there is still a proper 404.
        let mut head = vec![];
        (&mut reader)
            .take(len.min(4096))
            .read_to_end(&mut head)
            .map_err(not_found)?;
        let mime = flown6_case::filetype::detect(&head, &name)
            .map(|t| t.mime)
            .filter(|_| start == 0)
            .unwrap_or("application/octet-stream");
        // An entry of the image whose content ends before its stated size: the response
        // states what is really there (as before, when the range was read whole).
        let len = if (head.len() as u64) < len.min(4096) {
            head.len() as u64
        } else {
            len
        };
        let rest = len - head.len() as u64;
        if let Some(sink) = starter.start((status, start, len, size, mime))
            && sink.send(Bytes::from(head))
        {
            sink.copy(&mut reader, rest);
        }
        Ok(())
    })
    .await;
    match res {
        Ok(((status, start, len, size, mime), body)) => {
            // File name for `Content-Disposition` (`media::finish` keeps it one quoted value).
            let name = match q.path.rsplit('/').next().unwrap_or("") {
                "" => "file".to_string(),
                n => n.to_string(),
            };
            let mut resp =
                crate::media::finish(Response::new(body), status, start, len, size, mime, &name);
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
            resp
        }
        Err(r) => *r,
    }
}

/// Whether any hash set or blocking list is loaded (otherwise nothing can be blocked).
fn has_blocklist(st: &AppState) -> bool {
    !st.hashset.is_empty()
        || !st
            .list_blocked
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
}

/// Hashes (SHA-256, MD5) of files read straight from an image, per opened case and path, for
/// the lifetime of the process: the hash set check of `/api/files/content` reads a file whole
/// only once.
type ImageHashes = HashMap<(std::path::PathBuf, String), (String, String)>;

fn image_hashes() -> &'static Mutex<ImageHashes> {
    static H: OnceLock<Mutex<ImageHashes>> = OnceLock::new();
    H.get_or_init(Default::default)
}

/// Entries kept in [`image_hashes`] before it is cleared.
const IMAGE_HASHES_MAX: usize = 100_000;

/// SHA-256 and MD5 (hex) of the image file `path`, cached in [`image_hashes`].
fn image_file_hashes(
    st: &AppState,
    img: &dyn flown6_image::ImageSource,
    path: &str,
) -> Result<(String, String), Box<Response>> {
    use md5::Md5;
    use sha2::{Digest, Sha256};
    let key = (st.opened_path(), path.to_string());
    let cached = || {
        image_hashes()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    };
    if let Some(h) = cached() {
        return Ok(h);
    }
    let mut r = img.open(path).map_err(not_found)?;
    let (mut sha, mut md5) = (Sha256::new(), Md5::new());
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(not_found(e)),
        };
        sha.update(&buf[..n]);
        md5.update(&buf[..n]);
    }
    let h = (
        flown6_catalog::hex(&sha.finalize()),
        flown6_catalog::hex(&md5.finalize()),
    );
    let mut g = image_hashes().lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= IMAGE_HASHES_MAX {
        g.clear();
    }
    g.insert(key, h.clone());
    Ok(h)
}

fn not_found(e: impl ToString) -> Box<Response> {
    Box::new(ApiError(StatusCode::NOT_FOUND, e.to_string()).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_size_is_only_sent_when_known() {
        let mut f = FileRow {
            path: "Users/a/gone.docx".into(),
            size: 0,
            mtime: None,
            ctime: None,
            atime: None,
            btime: None,
            local_times: None,
            recorded_size: Some(48_213),
        };
        assert_eq!(row_base(&f, "gone.docx", None)["recordedSize"], 48_213);
        f.recorded_size = None;
        assert!(
            row_base(&f, "gone.docx", None)
                .get("recordedSize")
                .is_none()
        );
        assert!(row_base(&f, "gone.docx", None).get("localTimes").is_none());
        f.local_times = Some("mtime,atime".into());
        assert_eq!(
            row_base(&f, "gone.docx", None)["localTimes"],
            json!(["mtime", "atime"])
        );
    }

    /// Case file in memory with the columns the view reads; `(path, sha256)`.
    fn db(files: &[(&str, &str)]) -> Connection {
        let c = Connection::open_in_memory().expect("Testwert");
        c.execute_batch(
            "CREATE TABLE source_files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE,
               size INTEGER NOT NULL, sha256 TEXT NOT NULL, md5 TEXT NOT NULL,
               mtime INTEGER, ctime INTEGER, atime INTEGER, btime INTEGER);
             CREATE TABLE media (sha256 TEXT PRIMARY KEY, mime TEXT, source_file_id INTEGER, offset INTEGER, thumb BLOB);
             CREATE TABLE artifacts (id INTEGER PRIMARY KEY, source_file_id INTEGER);",
        )
        .expect("Testwert");
        for (p, h) in files {
            c.execute(
                "INSERT INTO source_files(path, size, sha256, md5) VALUES (?1, 1, ?2, '')",
                [p, h],
            )
            .expect("Testwert");
        }
        c
    }

    fn idx(c: &Connection) -> CaseIndex {
        load_index(c, false, None).expect("Testwert")
    }

    fn list(c: &Connection, i: &CaseIndex, dir: &str, o: &ListOpts) -> J {
        let tree = if o.stack { i.view.clone() } else { i.plain() };
        list_tree(c, &i.data, &tree, &i.rows_for(o.stack), dir, o).expect("Testwert")
    }

    fn names(j: &J) -> Vec<&str> {
        j["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|f| f["name"].as_str().expect("name"))
            .collect()
    }

    fn plain(paths: &[&str]) -> (Connection, CaseIndex) {
        let c = db(&paths.iter().map(|p| (*p, "")).collect::<Vec<_>>());
        let i = idx(&c);
        (c, i)
    }

    #[test]
    fn tree_order_is_path_order() {
        // `b.x/…` before `b/…` before `b0`, like the bytes of the paths.
        let (_c, i) = plain(&["a/b/z", "a/b.x/y", "a/b", "a/b0", "a/a", "/x", "c"]);
        let rows = i.rows();
        let all: Vec<String> = (0..i.view.pdir.len() as u32)
            .map(|p| i.view.path(p, &rows))
            .collect();
        let mut sorted = all.clone();
        sorted.sort();
        assert_eq!(all, sorted);
        assert!(i.view.find_dir("a/b.x").is_some() && i.view.find_dir("a/q").is_none());
        assert_eq!(i.lookup("/x").map(|r| i.data.stored(r)), Some("/x".into()));
        assert_eq!(
            i.lookup("a/b0").map(|r| i.data.stored(r)),
            Some("a/b0".into())
        );
        assert!(i.lookup("a/b/q").is_none());
    }

    /// files-04: a folder sorted on request (name, size, times; both directions, empty times
    /// last) and paged in that order; flat lists ignore the order.
    #[test]
    fn folder_files_sort_on_request_and_page_in_that_order() {
        let c = db(&[
            ("d/b.txt", ""),
            ("d/A.txt", ""),
            ("d/c.txt", ""),
            ("d/e.txt", ""),
        ]);
        for (p, size, mtime) in [
            ("d/b.txt", 30, Some(200)),
            ("d/A.txt", 10, Some(300)),
            ("d/c.txt", 20, None),
            ("d/e.txt", 40, Some(100)),
        ] {
            c.execute(
                "UPDATE source_files SET size = ?2, mtime = ?3, btime = ?3 WHERE path = ?1",
                rusqlite::params![p, size, mtime],
            )
            .expect("update");
        }
        let i = idx(&c);
        let sorted = |s: &str, offset: usize, limit: Option<usize>| {
            let o = ListOpts {
                sort: FileSort::parse(s),
                offset,
                limit,
                stack: true,
                ..Default::default()
            };
            names(&list(&c, &i, "d", &o))
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            sorted("name", 0, None),
            ["A.txt", "b.txt", "c.txt", "e.txt"]
        );
        assert_eq!(
            sorted("name.desc", 0, None),
            ["e.txt", "c.txt", "b.txt", "A.txt"]
        );
        assert_eq!(
            sorted("size.desc", 0, None),
            ["e.txt", "b.txt", "c.txt", "A.txt"]
        );
        assert_eq!(sorted("size.asc", 1, Some(2)), ["c.txt", "b.txt"]);
        assert_eq!(
            sorted("mtime", 0, None),
            ["e.txt", "b.txt", "A.txt", "c.txt"]
        );
        assert_eq!(
            sorted("mtime.desc", 0, None),
            ["A.txt", "b.txt", "e.txt", "c.txt"]
        );
        assert_eq!(sorted("btime.desc", 2, Some(5)), ["e.txt", "c.txt"]);
        assert!(FileSort::parse("sha256").is_none() && FileSort::parse("size.up").is_none());
        // Flat (recursive) lists stay in path order.
        let o = ListOpts {
            recursive: true,
            sort: FileSort::parse("size.desc"),
            ..Default::default()
        };
        assert_eq!(
            names(&list(&c, &i, "d", &o)),
            ["A.txt", "b.txt", "c.txt", "e.txt"]
        );
    }

    #[test]
    fn recursive_lists_all_files_below_flat_and_paged() {
        let (c, i) = plain(&["a/b/c.txt", "a/b/d/e.txt", "a/f.txt", "a0", "b/g.txt"]);
        let o = ListOpts {
            recursive: true,
            ..Default::default()
        };
        let j = list(&c, &i, "a", &o);
        assert_eq!(names(&j), ["b/c.txt", "b/d/e.txt", "f.txt"]);
        assert_eq!(j["dirs"], json!([]));
        assert_eq!(j["totalFiles"], 3);
        assert_eq!(j["truncated"], false);

        let o = ListOpts {
            recursive: true,
            offset: 1,
            limit: Some(1),
            ..Default::default()
        };
        let j = list(&c, &i, "a", &o);
        assert_eq!(names(&j), ["b/d/e.txt"]);
        assert_eq!(j["totalFiles"], 3);
        assert_eq!(j["truncated"], true);

        let o = ListOpts {
            recursive: true,
            offset: 9,
            ..Default::default()
        };
        let j = list(&c, &i, "", &o);
        assert!(names(&j).is_empty());
        assert_eq!(j["totalFiles"], 5);
    }

    #[test]
    fn search_pages_over_matches() {
        let (c, i) = plain(&["a/x1", "a/y", "a/x2", "a/b/x3", "xa/y"]);
        let o = ListOpts {
            q: Some("X"),
            offset: 1,
            limit: Some(1),
            ..Default::default()
        };
        let j = list(&c, &i, "a", &o);
        assert_eq!(j["totalFiles"], 3);
        assert_eq!(names(&j), ["x1"]);
        // Hits in the folder name and across `/`.
        let o = ListOpts {
            q: Some("XA"),
            ..Default::default()
        };
        assert_eq!(names(&list(&c, &i, "", &o)), ["xa/y"]);
        let o = ListOpts {
            q: Some("a/b"),
            ..Default::default()
        };
        assert_eq!(names(&list(&c, &i, "", &o)), ["a/b/x3"]);
    }

    #[test]
    fn plain_listing_groups_subdirectories() {
        let (c, i) = plain(&["a/b/c.txt", "a/b/d/e.txt", "a/f.txt"]);
        let j = list(&c, &i, "a", &ListOpts::default());
        assert_eq!(names(&j), ["f.txt"]);
        assert_eq!(j["dirs"][0]["name"], "b");
        assert_eq!(j["dirs"][0]["files"], 2);
        assert_eq!(j["dirs"][0]["inCase"], 2);
        assert_eq!(j["dirs"][0]["size"], 2);
    }

    /// A file that is a medium says whether it has a thumbnail: the preview must not ask for
    /// one that does not exist (audio, office files).
    #[test]
    fn media_files_carry_the_thumbnail_flag() {
        let c = db(&[("p/a.jpg", "h1"), ("p/b.wav", "h2"), ("p/c.txt", "h3")]);
        c.execute_batch(
            "INSERT INTO media(sha256, mime, source_file_id, thumb) VALUES ('h1', 'image/jpeg', 1, x'00'), ('h2', 'audio/wav', 2, NULL);",
        )
        .expect("Testwert");
        let i = idx(&c);
        let j = list(&c, &i, "p", &ListOpts::default());
        let flags: Vec<(&str, &J, &J)> = j["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().expect("name"),
                    &f["media"],
                    &f["hasThumb"],
                )
            })
            .collect();
        assert_eq!(
            flags,
            [
                ("a.jpg", &json!("h1"), &json!(true)),
                ("b.wav", &json!("h2"), &json!(false)),
                ("c.txt", &J::Null, &json!(false)),
            ]
        );
    }

    #[test]
    fn contains_ci_matches_lowercase() {
        assert!(contains_ci("Foo.TXT", "o.t"));
        assert!(!contains_ci("Foo.TXT", "z"));
        assert!(contains_ci("Äpfel", "äp"));
        assert!(!contains_ci("abc", "ä"));
        assert!(contains_ci("\u{212A}elvin", "kel"));
        // An empty needle matches everything instead of panicking.
        assert!(contains_ci("abc", ""));
        assert!(contains_ci("", ""));
    }

    /// ADR 0064: versions at the original location, stacked; comparison via hash if both are in
    /// the case.
    #[test]
    fn versions_are_stacked() {
        let c = db(&[
            ("docs/a.txt", "aa"),
            ("[deleted]/vss-2/docs/a.txt", "bb"),
            ("[deleted]/vss-1/docs/a.txt", "AA"),
            ("[deleted]/mft/docs/gone.txt", ""),
            ("[deleted]/vss-1/old/x.txt", ""),
            ("[deleted]/carved/jpg/f1.jpg", ""),
        ]);
        let i = idx(&c);
        let o = ListOpts {
            stack: true,
            ..Default::default()
        };
        let root = list(&c, &i, "", &o);
        let dirs: Vec<(&str, bool)> = root["dirs"]
            .as_array()
            .expect("Testwert")
            .iter()
            .map(|d| (d["name"].as_str().expect("Testwert"), d["deleted"] == true))
            .collect();
        assert_eq!(dirs, [("[carved]", true), ("docs", false), ("old", true)]);
        let docs = list(&c, &i, "docs", &o);
        let f = &docs["files"][0];
        assert_eq!(f["name"], "a.txt");
        assert_eq!(f["path"], "docs/a.txt");
        assert_eq!(
            (f["versions"].as_u64(), f["differs"].as_u64()),
            (Some(2), Some(1))
        );
        let g = &docs["files"][1];
        assert_eq!(
            (g["name"].as_str(), g["state"].as_str()),
            (Some("gone.txt"), Some("deleted"))
        );
        assert_eq!(g["path"], "[deleted]/mft/docs/gone.txt");
        assert_eq!(g["orig"], "docs/gone.txt");

        let v = versions_json(&c, &i.data, &i.view, &i.rows(), "docs/a.txt").expect("Testwert");
        let cmp: Vec<(&str, &str)> = v
            .iter()
            .map(|x| {
                (
                    x["state"].as_str().expect("Testwert"),
                    x["compare"].as_str().expect("Testwert"),
                )
            })
            .collect();
        assert_eq!(
            cmp,
            [
                ("current", "same"),
                ("snapshot", "differs"),
                ("snapshot", "same")
            ]
        );
        assert_eq!(v[1]["snapshot"], 2);
        // Search via the original path.
        let q = ListOpts {
            q: Some("gone"),
            stack: true,
            ..Default::default()
        };
        assert_eq!(names(&list(&c, &i, "", &q)), ["docs/gone.txt"]);
        // Unstacked: each version under its unique path, no folder deleted.
        let flat = list(&c, &i, "", &ListOpts::default());
        let d: Vec<(&str, bool)> = flat["dirs"]
            .as_array()
            .expect("Testwert")
            .iter()
            .map(|d| (d["name"].as_str().expect("Testwert"), d["deleted"] == true))
            .collect();
        assert_eq!(d, [("[deleted]", false), ("docs", false)]);
        // Content via the unique path.
        let r = i.lookup("[deleted]/vss-2/docs/a.txt").expect("Testwert");
        assert_eq!(i.data.stored(r), "[deleted]/vss-2/docs/a.txt");
    }

    /// Duplicate deleted names (ADR 0064 addendum 2026-11-27): new runs keep the true path and
    /// stack; older case files carry the discriminator in the name, which the stacked view
    /// strips only where the path without it exists in the same state.
    #[test]
    fn duplicate_deleted_names_stack() {
        let c = db(&[
            ("docs/twice.txt", "aa"),
            ("[deleted]/mft/docs/twice.txt", "bb"),
            ("[deleted]/mft/docs/twice.txt.81", "cc"),
            ("[deleted]/mft/docs/v.2024", ""),
            ("[deleted]/usn/docs/r.txt.83-41", ""),
            ("[deleted]/mft#90/docs/new.txt", ""),
            ("[deleted]/mft/docs/new.txt", ""),
        ]);
        let i = idx(&c);
        let o = ListOpts {
            stack: true,
            ..Default::default()
        };
        let docs = list(&c, &i, "docs", &o);
        let files: Vec<(&str, u64)> = docs["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().expect("name"),
                    f["versions"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        // twice.txt: current + 2 deleted; new.txt: 2 deleted; `v.2024` and the bare USN name
        // keep their names (no path without the suffix in their state).
        assert_eq!(
            files,
            [
                ("new.txt", 1),
                ("r.txt.83-41", 0),
                ("twice.txt", 2),
                ("v.2024", 0)
            ]
        );
        // The unique paths stay; the old one is found through the new encoding too.
        let r = i.lookup("[deleted]/mft/docs/twice.txt.81").expect("old");
        assert_eq!(i.data.stored(r), "[deleted]/mft/docs/twice.txt.81");
        let r = i
            .lookup("[deleted]/mft#81/docs/twice.txt")
            .expect("new encoding");
        assert_eq!(i.data.stored(r), "[deleted]/mft/docs/twice.txt.81");
        // Unstacked: the stored names.
        let flat = list(&c, &i, "[deleted]/mft/docs", &ListOpts::default());
        assert_eq!(
            names(&flat),
            ["new.txt", "twice.txt", "twice.txt.81", "v.2024"]
        );
    }

    /// A real folder `[deleted]` (`[[deleted]]`) holds current files; the row of an older case
    /// file with the bare name is found from the image.
    #[test]
    fn real_deleted_folder_is_current() {
        let c = db(&[
            ("[[deleted]]/mft/live.txt", "aa"),
            ("[deleted]/mft/docs/gone.txt", ""),
            ("d/[deleted]/old.txt", "bb"),
        ]);
        let i = idx(&c);
        let o = ListOpts {
            stack: true,
            ..Default::default()
        };
        assert_eq!(names(&list(&c, &i, "[[deleted]]/mft", &o)), ["live.txt"]);
        assert_eq!(
            origin_of("[[deleted]]/mft/live.txt", None, 1),
            (StateKind::Current, "[[deleted]]/mft/live.txt".into())
        );
        let r = i.lookup("d/[[deleted]]/old.txt").expect("old case");
        assert_eq!(i.data.stored(r), "d/[deleted]/old.txt");
    }
}
