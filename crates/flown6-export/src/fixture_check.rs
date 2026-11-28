//! CASE check of a description file's fixture run (`flowN6 validate`, check 4, second part; also
//! the staged validation of the agent tools): exports the case file of the first fixture run to
//! CASE and checks it with the built-in structure check against the pinned shapes. The full SHACL
//! check (pyshacl) runs in CI (`tools/case-validate.sh`).

use crate::case::light::validate_case_light;
use crate::case::{CASE_VERSION, UCO_VERSION, export_case_value};
use flown6_catalog::Issue;
use std::path::Path;

/// Result of [`check_fixture_case`]: the parts of a validation check named `case`.
#[derive(Debug, Clone)]
pub struct CaseCheck {
    pub passed: bool,
    pub issues: Vec<Issue>,
    /// CASE/UCO versions and the number of nodes; `null` if the export failed.
    pub details: serde_json::Value,
}

/// Exports `case` (a fixture run's case file) to CASE and checks the result. Export warnings
/// (e.g. an unknown `maps_to.case` class) are findings too: otherwise the export would silently
/// fall back to `ObservableObject`.
pub fn check_fixture_case(case: &Path) -> CaseCheck {
    match export_case_value(case) {
        Ok((doc, warnings)) => {
            let nodes = doc
                .get("@graph")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            let mut issues: Vec<Issue> = validate_case_light(&doc)
                .iter()
                .map(|m| Issue::new("case", "", m.clone()))
                .collect();
            issues.extend(
                warnings
                    .iter()
                    .map(|w| Issue::new("case", "maps_to.case", w.clone())),
            );
            CaseCheck {
                passed: issues.is_empty(),
                issues,
                details: serde_json::json!({
                    "case_version": CASE_VERSION,
                    "uco_version": UCO_VERSION,
                    "nodes": nodes,
                    "check": "light",
                }),
            }
        }
        Err(e) => CaseCheck {
            passed: false,
            issues: vec![Issue::new(
                "case",
                case.display().to_string(),
                format!("CASE export failed: {e}"),
            )],
            details: serde_json::Value::Null,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_case_file_fails_the_check() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = check_fixture_case(&dir.path().join("none.db"));
        assert!(!c.passed);
        assert_eq!(c.issues.len(), 1);
        assert!(c.details.is_null());
    }
}
