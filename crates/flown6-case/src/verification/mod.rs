//! Device verification (ADR 0024): exchange formats, local storage of the reviewer and of
//! submissions, sessions in the sidecar. No network code; uploading happens via
//! `flowN6 verification sync` (`flown6-contrib`).

pub mod format;
pub mod reviewer;
pub mod store;

pub use format::{
    COVERAGE_FORMAT, Check, Coverage, CoverageEntry, Deviation, Outcome, SUBMISSION_FORMAT,
    Submission, Tool,
};
