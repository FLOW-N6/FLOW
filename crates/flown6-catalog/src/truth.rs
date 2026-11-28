//! Ground truth format (`truth.jsonl`, one line per expected artifact).
//!
//! ```json
//! {"artifact": "android/com.example.chat/messages", "match": {"body": "hallo"},
//!  "expect": {"timestamp": "2026-10-20T14:03:12Z", "sender": "max"}}
//! ```
//!
//! `match` selects exactly one artifact, `expect` checks fields exactly (datetime to the second,
//! or with `tolerance_s` from `flowN6 truth extract`). Seeds check only field existence and
//! types instead of values: `{"artifact": "...", "match": {}, "expect_types": {"body": "string"}}`
//! – an empty `match` then means "any artifact", and at least one must exist.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TruthEntry {
    pub artifact: String,
    #[serde(rename = "match", default)]
    pub matcher: IndexMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub expect: IndexMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub expect_types: IndexMap<String, String>,
    /// Tolerance for datetime comparisons in seconds (default 0 = to the second).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance_s: Option<u32>,
    /// Where the entry comes from (`user`, `truth-extract`, `seed`, `synthesized`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// `draft` if the user said "don't know"; never merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum TruthError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("{file}:{line}: {msg}")]
    Parse {
        file: String,
        line: usize,
        msg: String,
    },
}

pub fn parse_truth(text: &str, file: &str) -> Result<Vec<TruthEntry>, TruthError> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let e: TruthEntry = serde_json::from_str(line).map_err(|e| TruthError::Parse {
            file: file.to_string(),
            line: i + 1,
            msg: e.to_string(),
        })?;
        out.push(e);
    }
    Ok(out)
}

pub fn load_truth(path: &Path) -> Result<Vec<TruthEntry>, TruthError> {
    let text =
        std::fs::read_to_string(path).map_err(|e| TruthError::Io(path.display().to_string(), e))?;
    parse_truth(&text, &path.display().to_string())
}

pub fn write_truth(entries: &[TruthEntry]) -> String {
    let mut s = String::new();
    for e in entries {
        if let Ok(line) = serde_json::to_string(e) {
            s.push_str(&line);
            s.push('\n');
        }
    }
    s
}
