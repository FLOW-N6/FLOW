//! Open cases of this process: one shared state per case, addressed by a handle.
//!
//! Used by the case node for orchestrators (`/api/node/cases/<handle>/…`, ADR 0034) and by
//! FLOW Explore for case-scoped addresses (`/c/<handle>/…`). Everyone who has a case open works
//! on the same [`AppState`]: one connection pool, one set of derived structures and caches, one
//! revision counter. Who acts travels with each request ([`crate::api::Actor`]).

use crate::api::{ApiError, ApiResult, AppRef};
use axum::Router;
use axum::http::StatusCode;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// At most this many cases are held open at the same time; the one unused for longest goes.
/// Derived from the memory budget (between 4 and 64) or configured (`maxOpenCases`,
/// [`crate::budget`]). The caches of all open cases share one budget, so more open cases do not
/// multiply them; what each case holds besides (catalog, derived structures, connections) is
/// what this number bounds.
pub fn max_open() -> usize {
    crate::budget::limits().max_open_cases.max(1)
}

/// At most this long a case opened for others (case node, browsers) stays open without a
/// request ([`OpenCases::close_idle`]). An open state holds a pool of connections whose page
/// caches stay allocated, derived structures and caches: for a large case gigabytes, which a
/// case nobody looked at since the morning should not keep.
pub const IDLE_CLOSE: Duration = Duration::from_secs(30 * 60);

/// State, router of the viewer API, last use, and whether it is the state of this window
/// ([`OpenCases::adopt`]).
type OpenState = (AppRef, Router, Instant, bool);

/// The case a request is meant for when its address names one (`/c/<handle>/…`); without it
/// the request goes to the case opened in this window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseHandle(pub String);

#[derive(Default)]
pub struct OpenCases {
    /// Handle → case file or case folder.
    paths: Mutex<HashMap<String, PathBuf>>,
    /// Handle → state.
    states: Mutex<HashMap<String, OpenState>>,
    /// Handle → lock held while its state is being opened (see [`OpenCases::router`]).
    opening: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

/// Stable handle of a case: derived from its canonical path, so the same case always gets the
/// same address in this installation and the path itself does not appear in addresses.
pub fn handle_of(p: &Path) -> String {
    let canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let d = Sha256::digest(canon.to_string_lossy().as_bytes());
    d[..8].iter().map(|b| format!("{b:02x}")).collect()
}

impl OpenCases {
    /// Makes a case addressable; the state is opened on first use ([`OpenCases::router`]).
    pub fn register(&self, path: &Path) -> String {
        let handle = handle_of(path);
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(handle.clone(), path.to_path_buf());
        handle
    }

    /// Makes an already opened state addressable (the case opened in this window).
    pub fn adopt(&self, st: &AppRef, router: &Router) -> String {
        let path = st.opened_path();
        let handle = self.register(&path);
        let mut g = self.states.lock().unwrap_or_else(|e| e.into_inner());
        g.insert(
            handle.clone(),
            (st.clone(), router.clone(), Instant::now(), true),
        );
        Self::evict(&mut g, &handle);
        handle
    }

    pub fn path(&self, handle: &str) -> Option<PathBuf> {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(handle)
            .cloned()
    }

    /// Handles and paths of all addressable cases, sorted by handle.
    pub fn list(&self) -> Vec<(String, PathBuf)> {
        let mut v: Vec<_> = self
            .paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(h, p)| (h.clone(), p.clone()))
            .collect();
        v.sort();
        v
    }

    /// Forgets a case: its address stops working, its state is dropped once no request uses it.
    pub fn close(&self, handle: &str) {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(handle);
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(handle);
    }

    /// State of a case that is open right now.
    pub fn state(&self, handle: &str) -> Option<AppRef> {
        let g = self.states.lock().unwrap_or_else(|e| e.into_inner());
        g.get(handle).map(|e| e.0.clone())
    }

    fn cached(&self, handle: &str) -> Option<Router> {
        let mut g = self.states.lock().unwrap_or_else(|e| e.into_inner());
        g.get_mut(handle).map(|e| {
            e.2 = Instant::now();
            e.1.clone()
        })
    }

    fn evict(g: &mut HashMap<String, OpenState>, keep: &str) {
        let max = max_open();
        while g.len() > max {
            // Never the window's own state: the window keeps it open anyway, and the next
            // request from outside would open a second state of the same case whose caches the
            // window's changes do not reach.
            let Some(oldest) = g
                .iter()
                .filter(|(k, v)| k.as_str() != keep && !v.3)
                .min_by_key(|(_, v)| v.2)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            g.remove(&oldest);
        }
    }

    /// Closes the states opened for others that had no request for `idle`; their addresses stay
    /// and open them again on the next request. Returns how many were closed.
    pub fn close_idle(&self, idle: Duration) -> usize {
        let mut g = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.len();
        g.retain(|_, v| v.3 || v.2.elapsed() < idle);
        before - g.len()
    }

    /// Viewer API of the case; `open` opens the state if nobody has the case open yet.
    /// Blocking (opening reads the case file).
    pub fn router(
        &self,
        handle: &str,
        open: impl FnOnce(PathBuf) -> ApiResult<AppRef>,
    ) -> ApiResult<Router> {
        if let Some(r) = self.cached(handle) {
            return Ok(r);
        }
        // Opening a large case reads its catalog and derived structures and starts warm-ups and
        // up to a pool of connections. After a restart of the server everyone with an open tab
        // asks at the same moment; without this lock each of them would open the case once
        // (dozens of full states, of which all but one are thrown away again). Other cases
        // open meanwhile.
        let gate = self
            .opening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(handle.to_string())
            .or_default()
            .clone();
        let _opening = gate.lock().unwrap_or_else(|e| e.into_inner());
        let r = self.open_once(handle, open);
        let mut gates = self.opening.lock().unwrap_or_else(|e| e.into_inner());
        if gates.get(handle).is_some_and(|g| Arc::ptr_eq(g, &gate)) {
            // Only this caller and the map hold it: nobody else waits.
            if Arc::strong_count(&gate) <= 2 {
                gates.remove(handle);
            }
        }
        r
    }

    fn open_once(
        &self,
        handle: &str,
        open: impl FnOnce(PathBuf) -> ApiResult<AppRef>,
    ) -> ApiResult<Router> {
        // Opened by the caller this one waited for.
        if let Some(r) = self.cached(handle) {
            return Ok(r);
        }
        let path = self
            .path(handle)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Case not open".into()))?;
        let st = open(path)?;
        let router = crate::api::router(st.clone());
        let mut g = self.states.lock().unwrap_or_else(|e| e.into_inner());
        // Adopted meanwhile (the window opened the same case): everyone must end up on the same
        // state, otherwise a change by one would not reach the other's caches.
        if let Some(e) = g.get_mut(handle) {
            e.2 = Instant::now();
            return Ok(e.1.clone());
        }
        g.insert(
            handle.to_string(),
            (st, router.clone(), Instant::now(), false),
        );
        Self::evict(&mut g, handle);
        Ok(router)
    }
}
