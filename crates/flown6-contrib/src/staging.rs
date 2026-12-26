//! `staging/`: the only place the agent and the guided mode write to.
//!
//! The layout mirrors `catalog/` so `staging/` can be validated directly as a catalog root:
//!
//! ```text
//! staging/
//!   descriptions/<platform>/<package>/<artifact>.yaml
//!   fixtures/<package>/<version>/<device-path>         synthetic
//!   truth/<package>/<version>/truth.jsonl              rewritten to the fixture
//!   findings/<platform>/<package>/<version>.jsonl
//!   verification/<package>/<version>/                  only after `flowN6 share`
//!   pr.md, issue.md, transcript.jsonl, session.json
//!   private/                                           never published
//!     truth.jsonl   (ground truth in original values), answers.jsonl, run/, tmp/
//! ```

use crate::{ContribError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Directories under `staging/` that `flowN6 pr` publishes.
pub const PUBLISHED_DIRS: &[&str] = &[
    "descriptions",
    "fixtures",
    "truth",
    "findings",
    "verification",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

/// Drops the Windows `\\?\` prefix that `canonicalize` adds: `\\?\C:\x` → `C:\x`,
/// `\\?\UNC\s\x` → `\\s\x`. `git`, `gh` and Node do not accept such paths. Other verbatim forms
/// (`\\?\Volume{…}`) have no shorter spelling and stay.
pub fn strip_verbatim(p: PathBuf) -> PathBuf {
    let Some(s) = p.to_str() else {
        return p;
    };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    p
}

#[derive(Debug, Clone)]
pub struct Staging {
    pub root: PathBuf,
}

impl Staging {
    /// Creates `staging/` (and `private/`) if needed.
    pub fn open(root: &Path) -> Result<Staging> {
        if root.is_symlink() {
            return Err(ContribError::Input(format!(
                "{} is a symlink",
                root.display()
            )));
        }
        // If the image lies on a write-protected exhibit, the default next to the image fails:
        // that is an input error with a hint, not an internal one.
        std::fs::create_dir_all(root.join("private").join("tmp")).map_err(|e| {
            ContribError::Input(format!(
                "Cannot create staging directory {} ({e}); pass a writable directory with --staging <dir>",
                root.display()
            ))
        })?;
        let root = strip_verbatim(std::fs::canonicalize(root)?);
        Ok(Staging { root })
    }

    /// An existing `staging/` (for `share` and `pr`, which work on what a contribution left
    /// there): nothing is created, so a mistyped `--staging` leaves no folders behind.
    pub fn existing(root: &Path) -> Result<Staging> {
        if root.is_symlink() {
            return Err(ContribError::Input(format!(
                "{} is a symlink",
                root.display()
            )));
        }
        if !root.is_dir() {
            return Err(ContribError::Input(format!(
                "No staging directory {} (it is created by `flowN6 contribute`; check --staging)",
                root.display()
            )));
        }
        let root = strip_verbatim(std::fs::canonicalize(root)?);
        Ok(Staging { root })
    }

    pub fn private(&self) -> PathBuf {
        self.root.join("private")
    }

    /// Temp directory inside `staging/private/tmp` (Ctrl+C leaves only `staging/` behind).
    pub fn tempdir(&self) -> Result<tempfile::TempDir> {
        let base = self.private().join("tmp");
        std::fs::create_dir_all(&base)?;
        Ok(tempfile::tempdir_in(base)?)
    }

    pub fn private_truth(&self) -> PathBuf {
        self.private().join("truth.jsonl")
    }

    pub fn transcript(&self) -> PathBuf {
        self.root.join("transcript.jsonl")
    }

    pub fn session(&self) -> Session {
        std::fs::read_to_string(self.root.join("session.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_session(&self, s: &Session) -> Result<()> {
        let text =
            serde_json::to_string_pretty(s).map_err(|e| ContribError::Internal(e.to_string()))?;
        std::fs::write(self.root.join("session.json"), text)?;
        Ok(())
    }

    /// All staged description files, sorted.
    pub fn descriptions(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = walk(&self.root.join("descriptions"))
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
            .collect();
        v.sort();
        v
    }

    /// Checks a relative path under `staging/` (no absolute paths, no `..`, no symlinks
    /// on the way) and returns the absolute path.
    pub fn safe_join(&self, rel: &str) -> Result<PathBuf> {
        let p = Path::new(rel);
        // Windows: a segment like `C:` replaces the whole path when joined (drive prefix),
        // and `name:stream` writes into an alternate data stream.
        if rel.is_empty()
            || p.is_absolute()
            || rel.contains('\\')
            || rel.contains('\0')
            || (cfg!(windows) && rel.contains(':'))
        {
            return Err(ContribError::Input(format!(
                "Path `{rel}` is not relative to staging/"
            )));
        }
        let mut out = self.root.clone();
        for c in p.components() {
            match c {
                Component::Normal(s) => {
                    out.push(s);
                    if out.is_symlink() {
                        return Err(ContribError::Input(format!(
                            "Path `{rel}` goes through a symlink"
                        )));
                    }
                }
                _ => {
                    return Err(ContribError::Input(format!(
                        "Path `{rel}` leaves staging/ or is not normalized"
                    )));
                }
            }
        }
        Ok(out)
    }

    /// Writes a description file to `staging/descriptions/<id>.yaml` – nowhere else.
    pub fn write_description(&self, yaml: &str, path: Option<&str>) -> Result<PathBuf> {
        let desc = flown6_catalog::parse_yaml(yaml).map_err(|issues| {
            let lines: Vec<String> = issues.iter().map(ToString::to_string).collect();
            ContribError::Validation(format!("Invalid YAML:\n  {}", lines.join("\n  ")))
        })?;
        if !valid_id(&desc.id) {
            return Err(ContribError::Input(format!(
                "id `{}` does not have the form <platform>/<package>/<artifact>",
                desc.id
            )));
        }
        let rel = format!("descriptions/{}.yaml", desc.id);
        if let Some(p) = path
            && p != rel
        {
            return Err(ContribError::Input(format!(
                "Path `{p}` does not match the id; only `{rel}` is allowed"
            )));
        }
        let target = self.safe_join(&rel)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
            let canon = strip_verbatim(std::fs::canonicalize(parent)?);
            if !canon.starts_with(self.root.join("descriptions")) {
                return Err(ContribError::Input(format!(
                    "Path `{rel}` leaves staging/descriptions"
                )));
            }
        }
        if target.is_symlink() {
            return Err(ContribError::Input(format!("{rel} is a symlink")));
        }
        std::fs::write(&target, yaml)?;
        Ok(target)
    }
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('/').collect();
    parts.len() == 3
        && ["android", "ios", "windows", "macos", "linux"].contains(&parts[0])
        && parts[1..].iter().all(|p| valid_segment(p))
}

/// Package name/version as a path segment (for `fixtures/<package>/<version>`).
pub fn check_segment(what: &str, s: &str) -> Result<()> {
    if valid_segment(s) {
        Ok(())
    } else {
        Err(ContribError::Input(format!(
            "{what} `{s}` is not a valid path segment"
        )))
    }
}

pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut items: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    items.sort();
    for p in items {
        if p.is_symlink() {
            continue;
        }
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Validates all staged description files (staging/ as catalog root).
pub fn validate_staged(
    st: &Staging,
    third_party_licenses: Option<&str>,
) -> Vec<flown6_engine::validate::ValidationReport> {
    use flown6_engine::validate::{ValidateOptions, ValidationReport, validate};
    st.descriptions()
        .iter()
        .map(|f| match flown6_catalog::load_file(f) {
            Ok(loaded) => {
                let mut rep = validate(
                    &loaded,
                    &ValidateOptions {
                        catalog_root: &st.root,
                        enforce_path: true,
                        third_party_licenses,
                    },
                );
                // The same CASE check of the fixture run as `flowN6 validate`.
                if let Some(case) = rep.fixture_case.clone() {
                    let c = flown6_export::check_fixture_case(&case);
                    rep.push(flown6_engine::validate::CheckResult {
                        check: "case",
                        passed: c.passed,
                        issues: c.issues,
                        details: c.details,
                    });
                }
                rep
            }
            Err(e) => {
                let issues = match e {
                    flown6_catalog::CatalogError::Invalid { issues, .. } => issues,
                    other => vec![flown6_catalog::Issue::new("schema", "", other.to_string())],
                };
                let mut rep = ValidationReport::failed(f, issues);
                rep.passed = false;
                rep
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = "schema: 1\nid: android/com.x.y/msgs\nversion: 1\napp: { package: com.x.y, versions: [\"1\"] }\nplatform: android\ncategory: other\nsource: { kind: file, path_glob: \"a\" }\nfields:\n  n: { from: name, type: string }\nfixtures: [fixtures/com.x.y/1/a]\nground_truth: [truth/com.x.y/1/truth.jsonl]\n";

    #[test]
    fn staging_root_has_no_verbatim_prefix() {
        let s = |p: &str| strip_verbatim(PathBuf::from(p)).display().to_string();
        assert_eq!(s(r"\\?\C:\Faelle\x"), r"C:\Faelle\x");
        assert_eq!(s(r"\\?\UNC\server\share\x"), r"\\server\share\x");
        assert_eq!(s(r"\\?\Volume{0000}\x"), r"\\?\Volume{0000}\x");
        assert_eq!(s("/home/x"), "/home/x");
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("staging");
        for st in [Staging::open(&p), Staging::existing(&p)] {
            let root = st.expect("staging").root;
            assert!(!root.to_string_lossy().starts_with(r"\\?\"), "{root:?}");
        }
    }

    #[test]
    fn writes_only_into_staging_descriptions() {
        let d = tempfile::tempdir().expect("tmp");
        let st = Staging::open(&d.path().join("staging")).expect("staging");
        let p = st.write_description(YAML, None).expect("write");
        assert!(p.ends_with("descriptions/android/com.x.y/msgs.yaml"));
        for bad in [
            "../evil.yaml",
            "/etc/passwd",
            "descriptions/../../evil.yaml",
            "descriptions/android/com.x.y/other.yaml",
            "fixtures/x.yaml",
            "descriptions\\android\\x.yaml",
        ] {
            assert!(st.write_description(YAML, Some(bad)).is_err(), "{bad}");
        }
        let evil = YAML.replace("android/com.x.y/msgs", "android/../../../tmp/evil");
        assert!(st.write_description(&evil, None).is_err());
        let evil2 = YAML.replace("android/com.x.y/msgs", "android/com.x.y/..");
        assert!(st.write_description(&evil2, None).is_err());
        assert!(st.safe_join("a/../../b").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_descriptions_dir() {
        let d = tempfile::tempdir().expect("tmp");
        let outside = tempfile::tempdir().expect("out");
        let st = Staging::open(&d.path().join("staging")).expect("staging");
        std::os::unix::fs::symlink(outside.path(), st.root.join("descriptions")).expect("symlink");
        assert!(st.write_description(YAML, None).is_err());
        assert!(
            std::fs::read_dir(outside.path())
                .expect("rd")
                .next()
                .is_none()
        );
    }
}
