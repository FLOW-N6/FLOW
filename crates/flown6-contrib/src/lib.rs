//! Contribution layer (section 9): MCP server, verification packages (`share`, `verify`),
//! ground-truth extraction via the user's model (`truth extract`), `pr` and the guided mode
//! (`contribute`).
//!
//! Scope: this crate is the only one with an HTTP client (only [`model`] and
//! [`verification_sync`], ADR 0024). `flowN6 run`,
//! `view` and `export` do not depend on it (rule 2, test in `flown6-cli/tests/rule2_network.rs`).
//! The agent tools are thin calls of the same library functions as the subcommands.

pub mod contribute;
pub mod diag;
pub mod list;
pub mod mcp;
pub mod model;
pub mod pr;
pub mod prompt;
pub mod round;
pub mod sandbox;
pub mod share;
pub mod staging;
pub mod tools;
pub mod truth_extract;
pub mod verification_sync;
pub mod verify;

/// Error classes along the exit codes of the CLI contract.
#[derive(Debug, thiserror::Error)]
pub enum ContribError {
    /// Exit 1: invalid input (path, image, description file, missing key …).
    #[error("{0}")]
    Input(String),
    /// Exit 2: check failed (validation, PII gate, verification).
    #[error("{0}")]
    Validation(String),
    /// Exit 3: aborted by the user (also EOF on stdin).
    #[error("{0}")]
    Abort(String),
    /// Exit 4: internal error.
    #[error("{0}")]
    Internal(String),
}

impl ContribError {
    pub fn exit_code(&self) -> i32 {
        match self {
            ContribError::Input(_) => 1,
            ContribError::Validation(_) => 2,
            ContribError::Abort(_) => 3,
            ContribError::Internal(_) => 4,
        }
    }
}

impl From<std::io::Error> for ContribError {
    fn from(e: std::io::Error) -> Self {
        ContribError::Internal(format!("I/O: {e}"))
    }
}

impl From<flown6_engine::inspect::ToolError> for ContribError {
    fn from(e: flown6_engine::inspect::ToolError) -> Self {
        use flown6_engine::inspect::ToolError as T;
        match e {
            T::NotFound(_) | T::Unsupported(_) => ContribError::Input(e.to_string()),
            other => ContribError::Input(other.to_string()),
        }
    }
}

impl From<flown6_image::ImageError> for ContribError {
    fn from(e: flown6_image::ImageError) -> Self {
        ContribError::Input(format!("Image not readable: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, ContribError>;

/// Today's date (UTC) as `YYYY-MM-DD`, only for `meta` fields.
pub fn today() -> String {
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i128 * 1_000_000_000)
        .unwrap_or(0);
    flown6_engine::time::format_iso(ns)
        .chars()
        .take(10)
        .collect()
}
