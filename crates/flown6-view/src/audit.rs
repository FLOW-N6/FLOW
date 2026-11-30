//! Who saw what (ADR 0090 §3, ADR 0091 phases 0.3 and 6): opening a record, its raw source, a
//! conversation or a media file in full is an entry of the case's activity log. Lists, previews
//! and thumbnails are not.
//!
//! The same person opening the same thing again within [`REPEAT`] is one entry. The sidecar
//! setting [`SETTING`] = `off` switches it off for a case (an organisation may need the consent
//! of its works council to record its examiners); switching is an entry itself.
//!
//! Recording what was seen is best effort: a read-only case (on a DVD, a write-protected share)
//! can still be viewed; a failed entry is a diagnostic event.

use flown6_case::notes::Notes;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Sidecar setting: `off` = do not record viewing.
pub const SETTING: &str = "audit.viewing";

/// A repeat within this time is not recorded again.
pub const REPEAT: Duration = Duration::from_secs(600);

/// Actions in the activity log.
pub const RECORD: &str = "view.record";
pub const RAW: &str = "view.raw";
pub const THREAD: &str = "view.thread";
pub const MEDIA: &str = "view.media";
pub const REPORT: &str = "export.report";
pub const ACTIVITY_CSV: &str = "export.activity_csv";

/// (sidecar, person, action, target): a repeat is merged per case.
type Key = (std::path::PathBuf, String, &'static str, String);

fn recent() -> &'static Mutex<HashMap<Key, Instant>> {
    static R: OnceLock<Mutex<HashMap<Key, Instant>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether this (case, person, action, target) was recorded within [`REPEAT`]; marks it if not.
fn seen_recently(case: &std::path::Path, actor: &str, action: &'static str, target: &str) -> bool {
    let now = Instant::now();
    let mut m = recent().lock().unwrap_or_else(|e| e.into_inner());
    if m.len() > 10_000 {
        m.retain(|_, t| now.duration_since(*t) < REPEAT);
    }
    let key = (
        case.to_path_buf(),
        actor.to_string(),
        action,
        target.to_string(),
    );
    match m.get(&key) {
        Some(t) if now.duration_since(*t) < REPEAT => true,
        _ => {
            m.insert(key, now);
            false
        }
    }
}

/// Records that `actor` saw `target` (`r:<key>`, `t:<description>|<thread>`, `m:<sha256>`).
pub fn viewed(notes: &Mutex<Notes>, actor: &str, action: &'static str, target: &str) {
    let n = notes.lock().unwrap_or_else(|e| e.into_inner());
    if seen_recently(n.path(), actor, action, target) {
        return;
    }
    if n.setting(SETTING).ok().flatten().as_deref() == Some("off") {
        return;
    }
    if let Err(e) = n.log(actor, action, Some(target), None) {
        flown6_log::report_any!(e);
        flown6_log::warn!(
            crate::diag::codes::VIEW_NOT_RECORDED,
            action = flown6_log::tech(action)
        );
    }
}

/// Records an export of the case's contents (`export.report`, …); unlike viewing, never merged.
pub fn exported(
    notes: &Mutex<Notes>,
    actor: &str,
    action: &'static str,
    target: Option<&str>,
    detail: Option<&str>,
) {
    let n = notes.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = n.log(actor, action, target, detail) {
        flown6_log::report_any!(e);
        flown6_log::error!(
            crate::diag::codes::ACTIVITY_LOG_FAILED,
            action = flown6_log::tech(action)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_are_merged_and_the_setting_switches_off() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Mutex::new(Notes::open_unbound(&dir.path().join("n.db")).expect("notes"));
        viewed(&n, "anna", RECORD, "r:audit-test-1");
        viewed(&n, "anna", RECORD, "r:audit-test-1");
        viewed(&n, "ben", RECORD, "r:audit-test-1");
        let count = |n: &Mutex<Notes>| {
            n.lock()
                .expect("lock")
                .activity(100, None)
                .expect("activity")
                .iter()
                .filter(|a| a.action == RECORD)
                .count()
        };
        assert_eq!(count(&n), 2);
        n.lock()
            .expect("lock")
            .set_setting(SETTING, "off")
            .expect("setting");
        viewed(&n, "anna", RECORD, "r:audit-test-2");
        assert_eq!(count(&n), 2);
    }
}
