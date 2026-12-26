//! Case index built in the background while FLOW Explore is already open.
//!
//! A case folder whose index is missing, lacks newly added exhibits or must be rebuilt (other
//! version, changed exhibit) used to be brought up to date before the viewer bound its port:
//! for large cases the window stayed missing for hours without any feedback. Now the viewer
//! opens at once: with the previous index (if this version can read it) or with a progress
//! page, builds the new index in a background thread and reports the progress at
//! `GET /api/launcher/index-build`. A finished index next to an open previous one is only
//! switched to when the user asks ("Load now"): record IDs may change with a rebuild.

use crate::launcher::HubRef;
use crate::{ViewError, ViewOptions, state::AppState};
use flown6_case::fall::{BuildOptions, Fall, IndexPlan};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Progress of the background build, as `/api/launcher/index-build` reports it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexBuild {
    /// Case folder (as opened).
    pub case: String,
    pub name: String,
    /// `create` (no index yet), `append` (new exhibits) or `rebuild`.
    pub mode: &'static str,
    /// Why the index is built (from [`IndexPlan`]).
    pub reason: String,
    /// `running`, `ready`, `failed` or `cancelled`.
    pub state: &'static str,
    /// Last progress message of the build.
    pub step: String,
    pub error: Option<String>,
    /// The previous index is open meanwhile (otherwise the viewer waits for the new one).
    pub stale: bool,
    pub seconds: f64,
    pub warnings: Vec<String>,
    #[serde(skip)]
    started: Option<Instant>,
    /// Set by [`IndexBuilds::cancel`].
    #[serde(skip)]
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct IndexBuilds {
    current: Mutex<Option<IndexBuild>>,
}

impl IndexBuilds {
    pub fn get(&self) -> Option<IndexBuild> {
        let mut b = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        if b.state == "running"
            && let Some(s) = b.started
        {
            b.seconds = s.elapsed().as_secs_f64();
        }
        Some(b)
    }

    pub fn running(&self) -> bool {
        self.get().is_some_and(|b| b.state == "running")
    }

    /// Cancels the running build (between two steps or inside a long one). A rebuild leaves the
    /// previous index as it was; an in-place append leaves it to be rebuilt on the next opening.
    /// `false` if no build runs.
    pub fn cancel(&self) -> bool {
        let g = self.current.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref().filter(|b| b.state == "running") {
            Some(b) => {
                b.cancel.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Forgets a finished build (another case or the new index was opened).
    pub fn clear_finished(&self) {
        let mut g = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|b| b.state != "running") {
            *g = None;
        }
    }

    fn update(&self, f: impl FnOnce(&mut IndexBuild)) {
        if let Some(b) = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            f(b);
        }
    }
}

/// Result of [`prepare`].
pub enum Opening {
    /// Open as usual (case file, or case folder whose index is up to date).
    Now,
    /// Build the index in the background; meanwhile `stale` (the previous index) is shown.
    Background {
        fall: Box<Fall>,
        mode: &'static str,
        reason: String,
        stale: Option<crate::api::AppRef>,
    },
}

/// Decides how `opts.case` is opened. An unconfirmed rebuild of an existing index stays an
/// error ([`AppState::open`] says so), as before.
pub fn prepare(opts: &ViewOptions) -> Result<Opening, ViewError> {
    if !flown6_case::fall::is_fall(&opts.case) {
        return Ok(Opening::Now);
    }
    let f = Fall::open(&opts.case)?;
    if f.manifest.exhibits.is_empty() {
        return Ok(Opening::Now);
    }
    // Read-only case folder (write-blocked drive, optical disc, read-only share): nothing can be
    // built there. [`AppState::open`] shows the index the folder has, with a notice.
    if !f.writable() {
        return Ok(Opening::Now);
    }
    // A half-written index (an in-place append was interrupted) is no previous state: it may lack
    // records without saying so. It is rebuilt at once, without asking and without showing it.
    let exists = f.current_index().is_file() && !f.append_interrupted();
    let confirmed =
        opts.rebuild_index || std::env::var(crate::REBUILD_INDEX_ENV).as_deref() == Ok("1");
    let (mode, reason) = match f.index_plan() {
        IndexPlan::Fresh => return Ok(Opening::Now),
        IndexPlan::Append(n) => (
            "append",
            format!(
                "{} new exhibit(s)",
                f.manifest.exhibits.len().saturating_sub(n)
            ),
        ),
        IndexPlan::Rebuild(_) if exists && !confirmed => return Ok(Opening::Now),
        IndexPlan::Rebuild(why) if !exists => ("create", why),
        IndexPlan::Rebuild(why) => ("rebuild", why),
    };
    // The previous index, if this version can read it; otherwise a progress page.
    let stale = if exists {
        let mut o = opts.clone();
        o.stale_index = true;
        AppState::open_shared(&o).ok()
    } else {
        None
    };
    Ok(Opening::Background {
        fall: Box::new(f),
        mode,
        reason,
        stale,
    })
}

/// Starts the build in its own thread. Without a previous index open, the new index is
/// opened as soon as it is ready (if no other case was opened meanwhile).
pub fn start(
    hub: &HubRef,
    opts: ViewOptions,
    fall: Box<Fall>,
    mode: &'static str,
    reason: String,
    stale: bool,
) {
    let builds = hub.index_builds();
    let cancel = Arc::new(AtomicBool::new(false));
    // The open previous index will see the next state appear beside it: that is this build, not
    // another program changing the case.
    if stale
        && let Some(st) = hub.current_state()
        && let Some(f) = &st.fall
    {
        f.watch.own_build.store(true, Ordering::Relaxed);
    }
    *builds.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(IndexBuild {
        case: opts.case.display().to_string(),
        name: fall.manifest.name.clone(),
        mode,
        reason,
        state: "running",
        step: String::new(),
        error: None,
        stale,
        seconds: 0.0,
        warnings: vec![],
        started: Some(Instant::now()),
        cancel: cancel.clone(),
    });
    let weak = Arc::downgrade(hub);
    let spawned = std::thread::Builder::new()
        .name("flown6-index".into())
        .spawn(move || {
            let step = |s: &str| {
                if let Some(h) = weak.upgrade() {
                    h.index_builds().update(|b| b.step = s.to_string());
                }
            };
            // Next to the open previous index: its connections keep reading the old file.
            let result = fall.build_index_opts(
                &mut |s| step(s),
                &BuildOptions {
                    beside: stale,
                    cancel: Some(cancel),
                    ..Default::default()
                },
            );
            let Some(h) = weak.upgrade() else { return };
            let finish = |state: &'static str, error: Option<String>, warnings: Vec<String>| {
                h.index_builds().update(|b| {
                    b.state = state;
                    b.error = error;
                    b.warnings = warnings;
                    b.seconds = b.started.map_or(0.0, |s| s.elapsed().as_secs_f64());
                    b.step.clear();
                });
            };
            // From now on a replaced index is again a change by another program, except for the
            // state just built. Annotations stay possible in the open view: their record keys
            // move along when that state is loaded.
            if stale
                && let Some(st) = h.current_state()
                && let Some(f) = &st.fall
            {
                match &result {
                    Ok(_) => f.watch.built(&fall.current_index()),
                    Err(_) => f.watch.own_build.store(false, Ordering::Relaxed),
                }
            }
            match result {
                Err(flown6_case::CaseError::Cancelled) => finish("cancelled", None, vec![]),
                Err(e) => finish("failed", Some(e.to_string()), vec![]),
                Ok(r) if stale => finish("ready", None, r.warnings),
                Ok(r) => {
                    step("Opening the case …");
                    let mut o = opts;
                    o.rebuild_index = false;
                    match AppState::open_shared(&o) {
                        Ok(st) => {
                            h.open_if_none(st);
                            finish("ready", None, r.warnings);
                        }
                        Err(e) => finish("failed", Some(e.to_string()), r.warnings),
                    }
                }
            }
        });
    if let Err(e) = spawned {
        builds.update(|b| {
            b.state = "failed";
            b.error = Some(format!("Background build could not be started: {e}"));
        });
    }
}
