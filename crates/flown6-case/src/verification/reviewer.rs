//! Local storage of the verification in the config folder (ADR 0024):
//!
//! ```text
//! <config>/verification/
//!   reviewer.json   alias, identity, Ed25519 key (readable only by the user)
//!   coverage.json   last fetched or imported coverage snapshot
//!   outbox/<id>.json  signed submissions still to be uploaded
//!   sent/<id>.json    uploaded submissions
//! ```

use super::format::{Coverage, FormatError, Identity, Submission, check_alias, check_identity};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::SigningKey;
// Atomic, readable only by the user (Unix): one implementation for all settings files.
use flown6_guard::files::write_private;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
pub struct ReviewerFile {
    pub alias: String,
    pub identity: Identity,
    /// Ed25519-Seed, 32 Bytes, Base64.
    pub secret_key: String,
}

/// Reviewer with key. `Debug` does not show the key.
pub struct ReviewerKey {
    pub alias: String,
    pub identity: Identity,
    pub key: SigningKey,
}

impl std::fmt::Debug for ReviewerKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewerKey")
            .field("alias", &self.alias)
            .field("public_key", &self.public_key())
            .finish()
    }
}

impl ReviewerKey {
    pub fn public_key(&self) -> String {
        B64.encode(self.key.verifying_key().to_bytes())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Format(#[from] FormatError),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// Verification folder under the config folder.
pub fn dir(config_dir: &Path) -> PathBuf {
    config_dir.join("verification")
}

pub fn reviewer_path(dir: &Path) -> PathBuf {
    dir.join("reviewer.json")
}

pub fn coverage_path(dir: &Path) -> PathBuf {
    dir.join("coverage.json")
}

pub fn outbox_dir(dir: &Path) -> PathBuf {
    dir.join("outbox")
}

pub fn sent_dir(dir: &Path) -> PathBuf {
    dir.join("sent")
}

/// Reads the reviewer, if created.
pub fn load_reviewer(dir: &Path) -> Result<Option<ReviewerKey>, StoreError> {
    let p = reviewer_path(dir);
    let b = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let f: ReviewerFile = serde_json::from_slice(&b)
        .map_err(|e| StoreError::Other(format!("{}: {e}", p.display())))?;
    let seed: [u8; 32] = B64
        .decode(&f.secret_key)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| StoreError::Other(format!("{}: invalid key", p.display())))?;
    Ok(Some(ReviewerKey {
        alias: f.alias,
        identity: f.identity,
        key: SigningKey::from_bytes(&seed),
    }))
}

/// Creates the reviewer or changes alias and identity; the key stays if there is one.
pub fn save_reviewer(
    dir: &Path,
    alias: &str,
    identity: &Identity,
) -> Result<ReviewerKey, StoreError> {
    check_alias(alias)?;
    let identity = Identity {
        name: identity.name.trim().to_string(),
        organisation: identity.organisation.trim().to_string(),
        contact: identity.contact.trim().to_string(),
    };
    check_identity(&identity)?;
    let key = match load_reviewer(dir)? {
        Some(r) => r.key,
        None => {
            let mut seed = [0u8; 32];
            getrandom::fill(&mut seed)
                .map_err(|e| StoreError::Other(format!("random source: {e}")))?;
            SigningKey::from_bytes(&seed)
        }
    };
    let f = ReviewerFile {
        alias: alias.to_string(),
        identity: identity.clone(),
        secret_key: B64.encode(key.to_bytes()),
    };
    let bytes = serde_json::to_vec_pretty(&f).map_err(|e| StoreError::Other(e.to_string()))?;
    write_private(&reviewer_path(dir), &bytes)?;
    Ok(ReviewerKey {
        alias: alias.to_string(),
        identity,
        key,
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// The last fetched or imported snapshot, if present and readable.
pub fn load_coverage(dir: &Path) -> Option<Coverage> {
    let b = std::fs::read(coverage_path(dir)).ok()?;
    Coverage::parse(&b).ok()
}

/// Checks and stores a snapshot.
pub fn save_coverage(dir: &Path, bytes: &[u8]) -> Result<Coverage, StoreError> {
    let c = Coverage::parse(bytes)?;
    write_atomic(&coverage_path(dir), bytes)?;
    Ok(c)
}

/// Puts a signed submission into the outbox.
pub fn put_outbox(dir: &Path, s: &Submission) -> Result<PathBuf, StoreError> {
    s.validate()?;
    s.verify_signature()?;
    let p = outbox_dir(dir).join(format!("{}.json", s.id));
    write_atomic(&p, s.to_pretty().as_bytes())?;
    Ok(p)
}

/// Submissions in the outbox (path, content), sorted by name. Unreadable ones are skipped
/// and reported as errors.
pub fn outbox(dir: &Path) -> (Vec<(PathBuf, Submission)>, Vec<String>) {
    let mut ok = vec![];
    let mut errors = vec![];
    let Ok(rd) = std::fs::read_dir(outbox_dir(dir)) else {
        return (ok, errors);
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    for p in paths {
        match std::fs::read(&p)
            .map_err(|e| e.to_string())
            .and_then(|b| Submission::parse_verified(&b).map_err(|e| e.to_string()))
        {
            Ok(s) => ok.push((p, s)),
            Err(e) => errors.push(format!("{}: {e}", p.display())),
        }
    }
    (ok, errors)
}

/// Moves an uploaded submission to `sent/`.
pub fn mark_sent(dir: &Path, outbox_file: &Path) -> std::io::Result<PathBuf> {
    let name = outbox_file
        .file_name()
        .ok_or_else(|| std::io::Error::other("file name missing"))?;
    let to = sent_dir(dir).join(name);
    std::fs::create_dir_all(sent_dir(dir))?;
    std::fs::rename(outbox_file, &to)?;
    Ok(to)
}

/// Where the submission with this ID is: `"outbox"`, `"sent"` or nowhere. The outbox takes
/// precedence: a reopened and newly finished session keeps its ID; the new version waits
/// in the outbox, even if an older one has already been uploaded.
pub fn submission_state(dir: &Path, id: &str) -> Option<&'static str> {
    let name = format!("{id}.json");
    if outbox_dir(dir).join(&name).is_file() {
        Some("outbox")
    } else if sent_dir(dir).join(&name).is_file() {
        Some("sent")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_keeps_key_on_update() {
        let t = tempfile::tempdir().expect("tmp");
        let d = dir(t.path());
        assert!(load_reviewer(&d).expect("load").is_none());
        let id = Identity {
            name: "Erika".into(),
            organisation: String::new(),
            contact: String::new(),
        };
        let a = save_reviewer(&d, "lab-1", &id).expect("save");
        let b = save_reviewer(&d, "lab-2", &id).expect("save");
        assert_eq!(a.public_key(), b.public_key());
        let c = load_reviewer(&d).expect("load").expect("some");
        assert_eq!(c.alias, "lab-2");
        assert_eq!(c.public_key(), a.public_key());
        assert!(save_reviewer(&d, "x y", &id).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(reviewer_path(&d)).expect("meta");
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
    }

    /// A leftover temp file readable by all must not pass its permissions on to the
    /// key file.
    #[cfg(unix)]
    #[test]
    fn stale_temp_file_does_not_widen_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().expect("tmp");
        let d = dir(t.path());
        std::fs::create_dir_all(&d).expect("dir");
        let tmp = reviewer_path(&d).with_extension("tmp");
        std::fs::write(&tmp, b"alt").expect("tmp");
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let id = Identity {
            name: "Erika".into(),
            organisation: String::new(),
            contact: String::new(),
        };
        save_reviewer(&d, "lab-1", &id).expect("save");
        let m = std::fs::metadata(reviewer_path(&d)).expect("meta");
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
    }
}
