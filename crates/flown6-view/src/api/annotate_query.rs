//! Tagging all hits of a query (`/api/annotate/query`): set or remove a tag (optionally with a
//! comment on the assignment, ADR 0046) on every record a filter of the record list matches,
//! also millions, without the client sending the records.
//!
//! A job runs in two steps, so the examiner confirms the exact number that is then written:
//! 1. `POST /api/annotate/query` takes the filter parameters of `/api/artifacts` (`query`) and
//!    the action. In the background the matching record IDs are read once from the case file
//!    (a snapshot: compact, sorted) and counted; the job is then `ready` with `total`, `hits`,
//!    `duplicates` and, for a removal, the comments that would go along.
//! 2. `POST /api/annotate/query/{id}/start` writes them in chunks of up to [`CHUNK`] records, paced
//!    to about [`CHUNK_TIME`] of writer time each ([`Pace`]): the
//!    record keys of a chunk are read, then the sidecar writer is taken for that chunk only
//!    ([`flown6_case::notes::Notes::set_tag_bulk`], one transaction). Other people's reads (WAL
//!    readers) and writes (between chunks) go on meanwhile.
//!
//! `GET /api/annotate/query/{id}` reports progress (`done` of `total`), `POST …/cancel` stops
//! after the current chunk (what is written stays, as with any tag change). One job per person
//! and case: a new request replaces a job of the same person that has not started; a running one
//! is refused (`409`). View-only access (ADR 0079) is refused at the browser access like every
//! other write.
//!
//! Every started job is a run in the sidecar (`tag_runs`, [`flown6_case::notes::TagRun`]) that
//! keeps exactly what it changed per record, so it can be undone: `POST
//! /api/annotate/runs/{id}/undo` starts an undo job (kind `undo`, same progress, cancel and
//! status routes as a tagging job) that reverts the run's changes in chunks and skips records
//! changed since. Anyone who may write to the case may undo any run of it (the log names who
//! did); view-only access is refused like every write. `GET /api/annotate/runs` lists recent
//! runs with their undo state.
//!
//! What "all hits" means with merged duplicates (`dedupe=1`, ADR 0072): the records the list
//! shows plus the records merged behind them, exactly as a tag on a merged row applies to its
//! whole group ([`crate::store::TagAssignment::duplicates`]). "Each file once" (`fileOnce`) only
//! hides other views of the same file; as on a single row they are not tagged along.

use super::*;
use axum::routing::post;
use flown6_case::notes::{NewTagRun, RunChunk, TagRun};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, Weak};
use std::time::{Duration, Instant};

/// Largest chunk: one read of the record keys and one sidecar transaction.
pub(crate) const CHUNK: usize = 10_000;

/// Smallest chunk (see [`CHUNK_TIME`]).
pub(crate) const MIN_CHUNK: usize = 2_000;

/// Writer time a chunk should take: a single tag click of another person waits at most about
/// this long while a bulk job writes (a fixed chunk of 10,000 records held the writer for
/// 0.3–0.8 s, with a comment on each record longer still).
///
/// Every transaction also pays a fixed cost (the commit syncs the write-ahead log, tens of ms on
/// some disks), which tiny chunks would pay over and over: hence at least [`MIN_CHUNK`] records.
const CHUNK_TIME: Duration = Duration::from_millis(100);

/// Pause after each chunk without the writer: a waiting single write gets it next (a mutex is
/// not fair; the job would otherwise often take it again at once).
const CHUNK_PAUSE: Duration = Duration::from_millis(2);

/// Chunk size that keeps one sidecar transaction near [`CHUNK_TIME`]: starts small, then follows
/// the measured time per record ([`MIN_CHUNK`] to [`CHUNK`] records).
pub(crate) struct Pace {
    size: usize,
}

impl Pace {
    pub(crate) fn new() -> Pace {
        Pace { size: MIN_CHUNK }
    }

    pub(crate) fn size(&self) -> usize {
        self.size
    }

    /// `records` took `took` of writer time.
    pub(crate) fn record(&mut self, records: usize, took: Duration) {
        if records == 0 {
            return;
        }
        let per = took.as_secs_f64().max(1e-7) / records as f64;
        let want = (CHUNK_TIME.as_secs_f64() / per) as usize;
        // Halfway towards the target: one slow chunk (a cold page) does not shrink it at once.
        self.size = ((self.size + want) / 2).clamp(MIN_CHUNK, CHUNK);
    }

    /// After a chunk: give the writer away briefly.
    pub(crate) fn pause() {
        std::thread::sleep(CHUNK_PAUSE);
    }
}

/// Caches and ETags of everything that reads the sidecar are renewed at most this often while
/// a job writes (views with a tag filter follow the progress), and once at the end.
const BUMP_EVERY: Duration = Duration::from_secs(2);

/// A job that was counted but not started is dropped after this long; a finished one is kept
/// that long for its result.
const KEEP: Duration = Duration::from_secs(15 * 60);

/// Longest comment, as for single comments.
const MAX_COMMENT: usize = 20_000;

pub(crate) fn routes() -> Router<AppRef> {
    Router::new()
        .route("/api/annotate/query", get(current).post(prepare))
        .route("/api/annotate/query/{id}", get(status))
        .route("/api/annotate/query/{id}/start", post(start))
        .route("/api/annotate/query/{id}/cancel", post(cancel))
        .route("/api/annotate/runs", get(runs))
        .route("/api/annotate/runs/{id}", get(run))
        .route("/api/annotate/runs/{id}/undo", post(undo))
}

// ------------------------------------------------------------------ Snapshot of the record IDs

/// Ascending record IDs, delta-encoded as LEB128: hits of a filter are mostly dense, so one byte
/// per record (27 MB for 27 million) instead of eight.
#[derive(Default)]
pub(crate) struct IdSet {
    bytes: Vec<u8>,
    last: i64,
    len: u64,
}

impl IdSet {
    /// Appends `id`; IDs must come in ascending order, a repeated or smaller one is skipped.
    pub(crate) fn push(&mut self, id: i64) {
        if self.len > 0 && id <= self.last {
            return;
        }
        let mut d = id.wrapping_sub(self.last) as u64;
        loop {
            let b = (d & 0x7f) as u8;
            d >>= 7;
            if d == 0 {
                self.bytes.push(b);
                break;
            }
            self.bytes.push(b | 0x80);
        }
        self.last = id;
        self.len += 1;
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn iter(&self) -> IdIter<'_> {
        IdIter {
            bytes: &self.bytes,
            pos: 0,
            last: 0,
        }
    }
}

pub(crate) struct IdIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    last: i64,
}

impl Iterator for IdIter<'_> {
    type Item = i64;

    fn next(&mut self) -> Option<i64> {
        let mut d: u64 = 0;
        let mut shift = 0;
        loop {
            let b = *self.bytes.get(self.pos)?;
            self.pos += 1;
            d |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        self.last = self.last.wrapping_add(d as i64);
        Some(self.last)
    }
}

// ------------------------------------------------------------------ Jobs

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Counting,
    Ready,
    Running,
    Done,
    Cancelled,
    Failed,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Counting => "counting",
            Phase::Ready => "ready",
            Phase::Running => "running",
            Phase::Done => "done",
            Phase::Cancelled => "cancelled",
            Phase::Failed => "failed",
        }
    }

    fn open(self) -> bool {
        matches!(self, Phase::Counting | Phase::Ready | Phase::Running)
    }
}

/// Numbers known once the snapshot is taken.
#[derive(Clone, Copy, Default)]
struct Counted {
    /// Records to write: the hits plus the duplicates merged behind them.
    total: u64,
    /// Rows of the list (what the count of the list shows).
    hits: u64,
    duplicates: u64,
    /// Removal: records with comments on this tag's assignment, and those comments.
    loss_targets: u64,
    loss_comments: u64,
}

struct JobState {
    phase: Phase,
    counted: Option<Counted>,
    ids: Option<IdSet>,
    error: Option<String>,
    /// Since the last change of phase.
    since: Instant,
    /// Comment tag resolved at the start when the request named none.
    tag_id: Option<i64>,
    tag_name: String,
}

pub(crate) struct Job {
    id: u64,
    actor: String,
    /// An undo job: the run it undoes.
    undo_of: Option<i64>,
    /// The run in the sidecar this job writes (0 until it started).
    run: AtomicI64,
    on: bool,
    comment: Option<String>,
    /// The filter as it goes into the log: sorted `key=value` pairs.
    query: String,
    params: Params,
    /// Records written so far, and of those whose assignment changed.
    done: AtomicU64,
    changed: AtomicU64,
    comments: AtomicU64,
    /// Undo: records skipped because they changed after the run.
    skipped: AtomicU64,
    cancel: Arc<crate::pool::Cancel>,
    state: Mutex<JobState>,
}

impl Job {
    fn lock(&self) -> std::sync::MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_phase(&self, phase: Phase, error: Option<String>) {
        let mut s = self.lock();
        s.phase = phase;
        s.since = Instant::now();
        if error.is_some() {
            s.error = error;
        }
        if !matches!(phase, Phase::Ready | Phase::Running) {
            s.ids = None;
        }
    }

    fn json(&self) -> J {
        let s = self.lock();
        let c = s.counted.unwrap_or_default();
        let counted = s.counted.is_some();
        json!({
            "id": self.id,
            "kind": if self.undo_of.is_some() { "undo" } else { "tag" },
            "undoOf": self.undo_of,
            "run": match self.run.load(Ordering::Relaxed) { 0 => None, r => Some(r) },
            "state": s.phase.name(),
            "tagId": s.tag_id,
            "tag": s.tag_name,
            "on": self.on,
            "comment": self.comment.is_some(),
            "query": self.query,
            "total": counted.then_some(c.total),
            "hits": counted.then_some(c.hits),
            "duplicates": counted.then_some(c.duplicates),
            "commentLoss": (counted && !self.on).then(|| json!({ "targets": c.loss_targets, "comments": c.loss_comments })),
            "done": self.done.load(Ordering::Relaxed),
            "changed": self.changed.load(Ordering::Relaxed),
            "comments": self.comments.load(Ordering::Relaxed),
            "skipped": self.skipped.load(Ordering::Relaxed),
            "error": s.error,
        })
    }
}

/// The jobs of a case ([`AppState::annotate_jobs`]).
#[derive(Default)]
pub struct QueryJobs {
    jobs: Mutex<Vec<Arc<Job>>>,
    next: AtomicU64,
}

impl QueryJobs {
    /// Drops finished jobs and counted ones nobody started after [`KEEP`].
    fn prune(jobs: &mut Vec<Arc<Job>>) {
        jobs.retain(|j| {
            let s = j.lock();
            let stale = s.since.elapsed() > KEEP;
            match s.phase {
                Phase::Counting | Phase::Running => true,
                Phase::Ready if stale => {
                    j.cancel.cancel();
                    false
                }
                _ => !stale,
            }
        });
    }

    /// Marks `run` as writing or being undone where a job of this process is on it: the stored
    /// state only knows the last progress of a chunk.
    pub(crate) fn mark_live(&self, run: &mut TagRun) {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let open = |j: &Arc<Job>| j.lock().phase == Phase::Running;
        let writing = jobs
            .iter()
            .any(|j| j.undo_of.is_none() && j.run.load(Ordering::Relaxed) == run.id && open(j));
        let undoing = jobs.iter().any(|j| j.undo_of == Some(run.id) && open(j));
        if writing || undoing {
            run.mark_live(writing, undoing);
        }
    }

    fn find(&self, id: u64, actor: &str) -> ApiResult<Arc<Job>> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut jobs);
        jobs.iter()
            .find(|j| j.id == id && j.actor == actor)
            .cloned()
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown job".into()))
    }
}

// ------------------------------------------------------------------ Handlers

/// Body of `POST /api/annotate/query`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewJob {
    /// Filter parameters as for `/api/artifacts`.
    #[serde(default)]
    query: J,
    /// Tag to set or remove; when setting with a comment and missing: the comment tag.
    #[serde(default)]
    tag_id: Option<i64>,
    #[serde(default = "yes")]
    on: bool,
    /// Comment on each assignment (only when setting).
    #[serde(default)]
    text: Option<String>,
}

fn yes() -> bool {
    true
}

/// Parameters that only shape a page of the list, not which records match.
const PAGE_KEYS: [&str; 5] = ["sort", "limit", "offset", "includeTotal", "after"];

/// The filter for the log: sorted `key=value` pairs without the paging keys.
fn describe(p: &Params) -> String {
    let mut kv: Vec<(&String, &String)> = p
        .iter()
        .filter(|(k, _)| !PAGE_KEYS.contains(&k.as_str()))
        .collect();
    kv.sort_unstable();
    if kv.is_empty() {
        return "(all records)".into();
    }
    kv.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// `GET /api/annotate/query`: the caller's latest job (also after reloading the page), or `null`.
async fn current(State(st): State<AppRef>, Actor(actor): Actor) -> Json<J> {
    let mut jobs = st
        .annotate_jobs
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    QueryJobs::prune(&mut jobs);
    Json(json!({
        "job": jobs.iter().rev().find(|j| j.actor == actor).map(|j| j.json()),
    }))
}

async fn status(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<u64>,
) -> ApiResult<Json<J>> {
    Ok(Json(st.annotate_jobs.find(id, &actor)?.json()))
}

/// `POST /api/annotate/query`: checks the action, then counts the hits in the background.
async fn prepare(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(body): Json<NewJob>,
) -> ApiResult<Json<J>> {
    let params = crate::relations::params_of(&body.query);
    time_filter_ok(&st, &params)?;
    let comment = body
        .text
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    if comment
        .as_ref()
        .is_some_and(|t| t.chars().count() > MAX_COMMENT)
    {
        return Err(ApiError::bad("Note is too long"));
    }
    if !body.on && comment.is_some() {
        return Err(ApiError::bad("A comment needs a tag to be set"));
    }
    let tag_id = match body.tag_id {
        Some(id) => Some(id),
        None if body.on && comment.is_some() => None,
        None => return Err(ApiError::bad("tagId missing")),
    };
    let tag_name = match tag_id {
        Some(id) => with_notes(&st, move |n, _| Ok(n.tag_name(id)?))
            .await?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Unknown tag".into()))?,
        None => flown6_case::notes::COMMENT_TAG.to_string(),
    };
    let job = {
        let mut jobs = st
            .annotate_jobs
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        QueryJobs::prune(&mut jobs);
        // One job per person: a running one stays alone; one not started yet is replaced.
        if jobs
            .iter()
            .any(|j| j.actor == actor && j.lock().phase == Phase::Running)
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "A tagging of all hits is already running".into(),
            ));
        }
        jobs.retain(|j| {
            if j.actor == actor && j.lock().phase.open() {
                j.cancel.cancel();
                false
            } else {
                true
            }
        });
        let job = Arc::new(Job {
            id: st.annotate_jobs.next.fetch_add(1, Ordering::SeqCst) + 1,
            actor,
            undo_of: None,
            run: AtomicI64::new(0),
            on: body.on,
            comment,
            query: describe(&params),
            params,
            done: AtomicU64::new(0),
            changed: AtomicU64::new(0),
            comments: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            cancel: Arc::new(crate::pool::Cancel::default()),
            state: Mutex::new(JobState {
                phase: Phase::Counting,
                counted: None,
                ids: None,
                error: None,
                since: Instant::now(),
                tag_id,
                tag_name,
            }),
        });
        jobs.push(job.clone());
        job
    };
    let weak = Arc::downgrade(&st);
    let j2 = job.clone();
    std::thread::Builder::new()
        .name(format!("annotate-count-{}", job.id))
        .spawn(move || count_job(weak, &j2))
        .map_err(ApiError::internal)?;
    Ok(Json(job.json()))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartBody {
    /// Removing although comments hang on the assignments (they go along, ADR 0046).
    #[serde(default)]
    delete_comments: bool,
}

/// `POST /api/annotate/query/{id}/start`: writes a counted job.
async fn start(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<u64>,
    body: Option<Json<StartBody>>,
) -> ApiResult<Response> {
    let body = body.map(|b| b.0).unwrap_or_default();
    let job = st.annotate_jobs.find(id, &actor)?;
    super::unchanged(&st)?;
    {
        let mut s = job.lock();
        if s.phase != Phase::Ready {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "The job is not ready to start".into(),
            ));
        }
        let c = s.counted.unwrap_or_default();
        if !job.on && c.loss_comments > 0 && !body.delete_comments {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "Comments are attached to the tag",
                    "code": "comments",
                    "targets": c.loss_targets,
                    "comments": c.loss_comments,
                })),
            )
                .into_response());
        }
        s.phase = Phase::Running;
        s.since = Instant::now();
    }
    let weak = Arc::downgrade(&st);
    let j2 = job.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("annotate-write-{}", job.id))
        .spawn(move || write_job(weak, &j2));
    if let Err(e) = spawned {
        job.set_phase(Phase::Failed, Some(e.to_string()));
        return Err(ApiError::internal(e));
    }
    Ok(Json(job.json()).into_response())
}

/// `POST /api/annotate/query/{id}/cancel`: stops counting or writing (after the current chunk).
async fn cancel(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<u64>,
) -> ApiResult<Json<J>> {
    let job = st.annotate_jobs.find(id, &actor)?;
    job.cancel.cancel();
    {
        let mut s = job.lock();
        // Counting and ready ones end here; a running one ends in its thread after the chunk.
        if matches!(s.phase, Phase::Counting | Phase::Ready) {
            s.phase = Phase::Cancelled;
            s.since = Instant::now();
            s.ids = None;
        }
    }
    Ok(Json(job.json()))
}

// ------------------------------------------------------------------ Background work

/// Reads the IDs of the hits (and of the duplicates merged behind them) into the job.
fn count_job(weak: Weak<AppState>, job: &Arc<Job>) {
    let r = (|| -> ApiResult<(IdSet, Counted)> {
        let st = weak
            .upgrade()
            .ok_or_else(|| ApiError::internal("The case was closed"))?;
        let conn = st.pool.connect().map_err(ApiError::internal)?;
        let Some(_armed) = job.cancel.arm(&conn) else {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cancelled".into(),
            ));
        };
        let tag_id = job.lock().tag_id;
        snapshot(
            &conn,
            &st,
            &job.params,
            (!job.on).then_some(tag_id).flatten(),
        )
    })();
    let mut s = job.lock();
    if s.phase != Phase::Counting {
        return; // cancelled or replaced meanwhile
    }
    s.since = Instant::now();
    match r {
        Ok((ids, counted)) => {
            s.counted = Some(counted);
            s.ids = Some(ids);
            s.phase = Phase::Ready;
        }
        Err(e) => {
            s.phase = if job.cancel.is_cancelled() {
                Phase::Cancelled
            } else {
                Phase::Failed
            };
            s.error = Some(e.1);
        }
    }
}

/// The records a tag change for the filter `p` writes, with their numbers. `loss_tag`: on
/// removal, the tag whose comments would go along.
fn snapshot(
    c: &Connection,
    st: &AppState,
    p: &Params,
    loss_tag: Option<i64>,
) -> ApiResult<(IdSet, Counted)> {
    // The "Carving" filter by its ID ranges, as the list does (same result either way).
    if query::carved_mode(p).is_some() {
        ensure_carved(c, st);
    }
    let w = query::artifact_where(p, &st.catalog, query::ALL);
    let from = from_for(&[&w.sql()]);
    // Merged duplicates go along as with a merged row (ADR 0072); flag 1 marks them.
    let with_dups = st.catalog.dup_groups && query::has_dedupe(&w);
    // `+a.id`: sort the hits instead of walking the whole table in ID order for a narrow filter.
    let sql = if with_dups {
        format!(
            "WITH h(id) AS MATERIALIZED (SELECT a.id FROM {from} WHERE {}) \
             SELECT id, min(d) FROM ( \
               SELECT id, 0 AS d FROM h UNION ALL \
               SELECT o.artifact_id, 1 FROM h JOIN dup_groups g ON g.artifact_id = h.id \
               JOIN dup_groups o ON o.rep = g.rep WHERE o.artifact_id <> h.id) \
             GROUP BY id ORDER BY id",
            w.sql()
        )
    } else {
        format!(
            "SELECT a.id, 0 FROM {from} WHERE {} ORDER BY +a.id",
            w.sql()
        )
    };
    let mut ids = IdSet::default();
    let mut counted = Counted::default();
    {
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(w.values.iter()))?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            if r.get::<_, i64>(1)? == 0 {
                counted.hits += 1;
            } else {
                counted.duplicates += 1;
            }
            ids.push(id);
        }
    }
    counted.total = ids.len();
    if let Some(tag) = loss_tag {
        // Comments on this tag's assignments, per record; usually few against the hits.
        let mut stmt = c.prepare(
            "SELECT a.id, count(*) FROM notes.notes n JOIN artifacts a ON a.record_key = substr(n.target, 3) \
             WHERE n.tag_id = ?1 AND substr(n.target, 1, 2) = 'r:' GROUP BY a.id",
        )?;
        let with: HashMap<i64, u64> = stmt
            .query_map([tag], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64))
            })?
            .collect::<Result<_, _>>()?;
        if !with.is_empty() {
            for id in ids.iter() {
                if let Some(n) = with.get(&id) {
                    counted.loss_targets += 1;
                    counted.loss_comments += n;
                }
            }
        }
    }
    Ok((ids, counted))
}

/// Writes a started job chunk by chunk; logs start and end.
fn write_job(weak: Weak<AppState>, job: &Arc<Job>) {
    let r = write_chunks(&weak, job);
    let cancelled = job.cancel.is_cancelled();
    let (phase, error) = match r {
        Ok(()) if !cancelled => (Phase::Done, None),
        Ok(()) => (Phase::Cancelled, None),
        Err(_) if cancelled => (Phase::Cancelled, None),
        Err(e) => (Phase::Failed, Some(e.1)),
    };
    if let Some(st) = weak.upgrade() {
        let s = job.lock();
        let c = s.counted.unwrap_or_default();
        let detail = format!(
            "{}{}: {} of {} records written, {} changed{} · {}",
            s.tag_name,
            match phase {
                Phase::Done => "",
                Phase::Cancelled => " (cancelled)",
                _ => " (failed)",
            },
            job.done.load(Ordering::Relaxed),
            c.total,
            job.changed.load(Ordering::Relaxed),
            match (job.on, job.comments.load(Ordering::Relaxed)) {
                (_, 0) => String::new(),
                (true, k) => format!(", {k} comments added"),
                (false, k) => format!(", {k} comments deleted"),
            },
            job.query
        );
        drop(s);
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        let _ = match job.run.load(Ordering::Relaxed) {
            0 => n.log(&job.actor, "tag.query.end", None, Some(&detail)),
            run => n.end_run(run, phase.name(), &job.actor, &detail),
        };
        drop(n);
        st.bump_annotations();
    }
    job.set_phase(phase, error);
}

fn write_chunks(weak: &Weak<AppState>, job: &Arc<Job>) -> ApiResult<()> {
    let ids = job
        .lock()
        .ids
        .take()
        .ok_or_else(|| ApiError::internal("The job has no records"))?;
    let conn = {
        let st = weak
            .upgrade()
            .ok_or_else(|| ApiError::internal("The case was closed"))?;
        let conn = st.pool.connect().map_err(ApiError::internal)?;
        // The tag: the one named, or the comment tag (created now if the case has none).
        let named = job.lock().tag_id;
        let resolved = {
            let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
            let id = match named {
                Some(id) => {
                    if !n.tag_exists(id)? {
                        return Err(ApiError(StatusCode::NOT_FOUND, "Unknown tag".into()));
                    }
                    id
                }
                None => n.comment_tag(&job.actor)?,
            };
            let c = job.lock().counted.unwrap_or_default();
            let detail = format!(
                "{} {} {} {} records ({} hits, {} duplicates){} · {}",
                if job.on { "Set" } else { "Remove" },
                n.tag_name(id)?.unwrap_or_default(),
                if job.on { "on" } else { "from" },
                c.total,
                c.hits,
                c.duplicates,
                job.comment
                    .as_deref()
                    .map(|t| format!(", comment “{}”", t.chars().take(200).collect::<String>()))
                    .unwrap_or_default(),
                job.query
            );
            let run = n.begin_tag_run(
                &NewTagRun {
                    author: &job.actor,
                    tag_id: id,
                    on: job.on,
                    comment: job.comment.as_deref(),
                    query: &job.query,
                    total: c.total,
                    hits: c.hits,
                    duplicates: c.duplicates,
                },
                &detail,
            )?;
            job.run.store(run, Ordering::Relaxed);
            (id, n.tag_name(id)?.unwrap_or_default())
        };
        {
            let mut s = job.lock();
            s.tag_id = Some(resolved.0);
            s.tag_name = resolved.1;
        }
        conn
    };
    let Some(_armed) = job.cancel.arm(&conn) else {
        return Ok(());
    };
    let tag_id = job.lock().tag_id.unwrap_or_default();
    let run = job.run.load(Ordering::Relaxed);
    let mut keys = conn.prepare(
        "SELECT record_key FROM artifacts WHERE id IN (SELECT value FROM json_each(?1)) AND record_key IS NOT NULL",
    )?;
    let mut it = ids.iter();
    let mut bumped = Instant::now();
    let mut pace = Pace::new();
    loop {
        if job.cancel.is_cancelled() {
            return Ok(());
        }
        let chunk: Vec<i64> = it.by_ref().take(pace.size()).collect();
        if chunk.is_empty() {
            return Ok(());
        }
        let list = serde_json::to_string(&chunk).unwrap_or_default();
        let targets: Vec<String> = keys
            .query_map([list], |r| r.get::<_, String>(0))?
            .map(|k| k.map(|k| flown6_case::notes::record_target(&k)))
            .collect::<Result<_, _>>()?;
        let Some(st) = weak.upgrade() else {
            return Err(ApiError::internal("The case was closed"));
        };
        let r = {
            let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
            let held = Instant::now();
            let r = n.set_tag_bulk(
                &targets,
                tag_id,
                job.on,
                &job.actor,
                job.comment.as_deref(),
                Some(RunChunk {
                    run,
                    records: chunk.len() as u64,
                }),
            )?;
            pace.record(chunk.len(), held.elapsed());
            r
        };
        Pace::pause();
        job.done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        job.changed.fetch_add(r.changed, Ordering::Relaxed);
        job.comments.fetch_add(r.comments, Ordering::Relaxed);
        if bumped.elapsed() >= BUMP_EVERY {
            st.bump_annotations();
            bumped = Instant::now();
        }
    }
}

// ------------------------------------------------------------------ Runs and undo

/// A run as the API shows it, marked as writing where a job of this process is on it.
fn shown(st: &AppState, mut r: TagRun) -> J {
    st.annotate_jobs.mark_live(&mut r);
    serde_json::to_value(r).unwrap_or(J::Null)
}

/// `GET /api/annotate/runs?limit=&before=`: recent runs of tagging all hits, newest first, with
/// their undo state (`undoable`, or `blocked` with the reason).
async fn runs(State(st): State<AppRef>, Query(p): Query<Params>) -> ApiResult<Json<J>> {
    let limit = p
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(20usize)
        .clamp(1, 200);
    let before = p.get("before").and_then(|v| v.parse().ok());
    with_notes(&st, move |n, s| {
        let runs: Vec<J> = n
            .tag_runs(limit, before)?
            .into_iter()
            .map(|r| shown(s, r))
            .collect();
        Ok(Json(json!({ "runs": runs })))
    })
    .await
}

/// `GET /api/annotate/runs/{id}`.
async fn run(State(st): State<AppRef>, Path(id): Path<i64>) -> ApiResult<Json<J>> {
    with_notes(&st, move |n, s| match n.tag_run(id)? {
        Some(r) => Ok(Json(shown(s, r))),
        None => Err(ApiError(StatusCode::NOT_FOUND, "Unknown run".into())),
    })
    .await
}

/// Why a run cannot be undone, as an error answer (`code` = [`TagRun::blocked`]).
fn blocked(code: &str) -> ApiError {
    let (status, msg) = match code {
        "unknown" => (StatusCode::NOT_FOUND, "Unknown run"),
        "undo" => (StatusCode::CONFLICT, "An undo cannot be undone"),
        "running" => (StatusCode::CONFLICT, "The run is still writing"),
        "undoing" => (StatusCode::CONFLICT, "The run is already being undone"),
        "undone" => (StatusCode::CONFLICT, "The run has already been undone"),
        "tagDeleted" => (StatusCode::CONFLICT, "The tag of the run no longer exists"),
        _ => (StatusCode::CONFLICT, "The run changed nothing"),
    };
    ApiError(status, msg.into())
}

/// `POST /api/annotate/runs/{id}/undo`: reverts the changes of a run in the background (a job
/// like a tagging, progress at `/api/annotate/query/{job}`). Anyone with write access to the
/// case may undo; the log names who did. A cancelled or interrupted undo is continued by
/// undoing again.
async fn undo(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<Json<J>> {
    {
        let mut jobs = st
            .annotate_jobs
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        QueryJobs::prune(&mut jobs);
        if jobs
            .iter()
            .any(|j| j.actor == actor && j.lock().phase == Phase::Running)
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "A tagging of all hits is already running".into(),
            ));
        }
        let busy = |j: &Arc<Job>| j.lock().phase == Phase::Running;
        if jobs
            .iter()
            .any(|j| j.undo_of.is_none() && j.run.load(Ordering::Relaxed) == id && busy(j))
        {
            return Err(blocked("running"));
        }
        if jobs.iter().any(|j| j.undo_of == Some(id) && busy(j)) {
            return Err(blocked("undoing"));
        }
        // A counted tagging of this person that was not started gives way, as for a new one.
        jobs.retain(|j| {
            if j.actor == actor && j.lock().phase.open() {
                j.cancel.cancel();
                false
            } else {
                true
            }
        });
    }
    let a2 = actor.clone();
    let (undo_run, orig, total) = with_notes_write(&st, move |n, _| {
        let Some(orig) = n.tag_run(id)? else {
            return Err(blocked("unknown"));
        };
        let detail = format!(
            "Undo of run {id}: {} “{}” {} {} records by {} · {}",
            if orig.on { "set" } else { "removed" },
            orig.tag,
            if orig.on { "on" } else { "from" },
            orig.items,
            orig.author,
            orig.query
        );
        match n.begin_undo(id, &a2, &detail)? {
            Ok((u, orig)) => {
                let total = n.tag_run(u)?.map(|r| r.total).unwrap_or_default();
                Ok((u, orig, total.max(0) as u64))
            }
            Err(code) => Err(blocked(code)),
        }
    })
    .await?;
    let job = Arc::new(Job {
        id: st.annotate_jobs.next.fetch_add(1, Ordering::SeqCst) + 1,
        actor,
        undo_of: Some(id),
        run: AtomicI64::new(undo_run),
        on: !orig.on,
        comment: None,
        query: orig.query.clone(),
        params: Params::default(),
        done: AtomicU64::new(0),
        changed: AtomicU64::new(0),
        comments: AtomicU64::new(0),
        skipped: AtomicU64::new(0),
        cancel: Arc::new(crate::pool::Cancel::default()),
        state: Mutex::new(JobState {
            phase: Phase::Running,
            counted: Some(Counted {
                total,
                hits: total,
                ..Counted::default()
            }),
            ids: None,
            error: None,
            since: Instant::now(),
            tag_id: Some(orig.tag_id),
            tag_name: orig.tag.clone(),
        }),
    });
    st.annotate_jobs
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(job.clone());
    let weak = Arc::downgrade(&st);
    let j2 = job.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("annotate-undo-{}", job.id))
        .spawn(move || undo_job(weak, &j2, &orig));
    if let Err(e) = spawned {
        let msg = e.to_string();
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        let _ = n.end_run(undo_run, "failed", &job.actor, &msg);
        drop(n);
        job.set_phase(Phase::Failed, Some(msg));
        return Err(ApiError::internal(e));
    }
    Ok(Json(job.json()))
}

/// Reverts a run chunk by chunk ([`flown6_case::notes::Notes::undo_step`]); logs the end.
fn undo_job(weak: Weak<AppState>, job: &Arc<Job>, orig: &TagRun) {
    let undo_run = job.run.load(Ordering::Relaxed);
    let r = (|| -> ApiResult<()> {
        let mut bumped = Instant::now();
        let mut pace = Pace::new();
        loop {
            if job.cancel.is_cancelled() {
                return Ok(());
            }
            let Some(st) = weak.upgrade() else {
                return Err(ApiError::internal("The case was closed"));
            };
            let step = {
                let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
                let held = Instant::now();
                let step = n.undo_step(orig, undo_run, &job.actor, pace.size())?;
                pace.record(step.done as usize, held.elapsed());
                step
            };
            Pace::pause();
            job.done.fetch_add(step.done, Ordering::Relaxed);
            job.changed.fetch_add(step.reverted, Ordering::Relaxed);
            job.skipped.fetch_add(step.skipped, Ordering::Relaxed);
            job.comments.fetch_add(step.comments, Ordering::Relaxed);
            if step.finished {
                return Ok(());
            }
            if bumped.elapsed() >= BUMP_EVERY {
                st.bump_annotations();
                bumped = Instant::now();
            }
        }
    })();
    let cancelled = job.cancel.is_cancelled();
    let (phase, error) = match r {
        Ok(()) if !cancelled => (Phase::Done, None),
        Ok(()) => (Phase::Cancelled, None),
        Err(_) if cancelled => (Phase::Cancelled, None),
        Err(e) => (Phase::Failed, Some(e.1)),
    };
    if let Some(st) = weak.upgrade() {
        let total = job.lock().counted.unwrap_or_default().total;
        let detail = format!(
            "{}{}: {} of {} records gone through, {} reverted, {} skipped (changed after the run){} · run {}",
            orig.tag,
            match phase {
                Phase::Done => "",
                Phase::Cancelled => " (cancelled)",
                _ => " (failed)",
            },
            job.done.load(Ordering::Relaxed),
            total,
            job.changed.load(Ordering::Relaxed),
            job.skipped.load(Ordering::Relaxed),
            match (orig.on, job.comments.load(Ordering::Relaxed)) {
                (_, 0) => String::new(),
                (true, k) => format!(", {k} comments deleted"),
                (false, k) => format!(", {k} comments restored"),
            },
            orig.id
        );
        let n = st.notes.lock().unwrap_or_else(|e| e.into_inner());
        let _ = n.end_run(undo_run, phase.name(), &job.actor, &detail);
        drop(n);
        st.bump_annotations();
    }
    job.set_phase(phase, error);
}

#[cfg(test)]
mod id_tests {
    use super::{CHUNK, IdSet, MIN_CHUNK, Pace};
    use std::time::Duration;

    /// Chunks follow the measured writer time: a slow sidecar (comments on every record) gets
    /// small transactions, a fast one large ones, always within [`MIN_CHUNK`] and [`CHUNK`].
    #[test]
    fn chunks_are_paced_to_the_writer_time() {
        let mut p = Pace::new();
        // 0.7 ms per record: towards ~140 records, never below the smallest chunk.
        for _ in 0..10 {
            let n = p.size();
            p.record(n, Duration::from_micros(700 * n as u64));
        }
        assert_eq!(p.size(), MIN_CHUNK);
        // 2 µs per record: up to the largest chunk.
        for _ in 0..10 {
            let n = p.size();
            p.record(n, Duration::from_micros(2 * n as u64));
        }
        assert_eq!(p.size(), CHUNK);
        // 25 µs per record: about 4,000 records (100 ms).
        for _ in 0..20 {
            let n = p.size();
            p.record(n, Duration::from_micros(25 * n as u64));
        }
        assert!((3_900..=4_100).contains(&p.size()), "{}", p.size());
        // Nothing done (an empty last step): unchanged.
        let before = p.size();
        p.record(0, Duration::ZERO);
        assert_eq!(p.size(), before);
    }

    #[test]
    fn ids_round_trip_compactly() {
        let mut s = IdSet::default();
        let ids: Vec<i64> = (1..=1000)
            .chain([5_000, 70_000, 1 << 40, i64::MAX])
            .collect();
        for &i in &ids {
            s.push(i);
        }
        // Repeated and smaller IDs are skipped.
        s.push(3);
        s.push(i64::MAX);
        assert_eq!(s.len(), ids.len() as u64);
        assert_eq!(s.iter().collect::<Vec<_>>(), ids);
        // Dense runs: one byte per ID.
        assert!(s.bytes.len() < 1000 + 4 * 10);
        // Taken in chunks as the writer does.
        let mut it = s.iter();
        let first: Vec<i64> = it.by_ref().take(600).collect();
        let rest: Vec<i64> = it.collect();
        assert_eq!(first.len() + rest.len(), ids.len());
        assert_eq!(rest[0], 601);
        let mut neg = IdSet::default();
        for i in [-5, -1, 0, 7] {
            neg.push(i);
        }
        assert_eq!(neg.iter().collect::<Vec<_>>(), vec![-5, -1, 0, 7]);
    }
}
