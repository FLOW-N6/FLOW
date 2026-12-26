//! Local catalog (ADR 0060): description files that FLOW Identify wrote for a case and
//! that are not yet in the official catalog. Each root is a staging folder of the analysis
//! (`descriptions/`, `fixtures/`, `truth/`). The list is in `<config>/catalog-local.json`.
//!
//! Official wins: if an ID already exists in the catalog, the local one is dropped.
//!
//! Which entries a run loads ([`LocalCatalog::active`]): `verified` and `shared` always,
//! `pending` only on explicit request, `deviation` and `not_possible` never. Every loaded file
//! must still have the SHA-256 registered for it ([`with_local`]); a changed file is refused. The
//! same applies to the `.ksy` files it reads.

use crate::load::{Catalog, CatalogError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// File name of the list in the config folder.
pub const FILE: &str = "catalog-local.json";
const FORMAT: &str = "flown6-catalog-local/1";

/// Meta key in the case file: local descriptions of the run (`[{id, version, sha256, status}]`).
pub const META_KEY: &str = "local_descriptions";

/// Status of a local description.
pub mod status {
    /// Validated, not yet verified on the device.
    pub const PENDING: &str = "pending";
    /// Verified on the device.
    pub const VERIFIED: &str = "verified";
    /// Deviation during verification; waits for a new round.
    pub const DEVIATION: &str = "deviation";
    /// Verification not possible.
    pub const NOT_POSSIBLE: &str = "not_possible";
    /// Shared as a pull request.
    pub const SHARED: &str = "shared";

    /// May a run load a description with this status? `verified` and `shared` yes, `pending`
    /// only with `include_pending`, `deviation`, `not_possible` and unknown values never.
    pub fn loadable(status: &str, include_pending: bool) -> bool {
        match status {
            VERIFIED | SHARED => true,
            PENDING => include_pending,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Catalog root (staging folder).
    pub root: PathBuf,
    pub id: String,
    pub version: u32,
    /// SHA-256 of the description file. If it reads `.ksy` files, [`LocalCatalog::upsert`] adds
    /// `+ksy:` and the SHA-256 over them ([`ksy_hash`]).
    pub sha256: String,
    pub status: String,
    /// Case it was created for (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
    #[serde(default)]
    pub added_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalCatalog {
    pub format: String,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Default for LocalCatalog {
    fn default() -> Self {
        LocalCatalog {
            format: FORMAT.into(),
            entries: Vec::new(),
        }
    }
}

/// Result of [`with_local`].
#[derive(Debug, Default)]
pub struct Merged {
    /// Locally added descriptions (`id`).
    pub added: Vec<String>,
    /// Local descriptions the official catalog already has.
    pub superseded: Vec<String>,
    /// Roots that could not be loaded (path, reason).
    pub errors: Vec<(PathBuf, String)>,
    /// Descriptions refused because the file no longer has the registered SHA-256 (`id`,
    /// reason). They are not part of the run.
    pub refused: Vec<(String, String)>,
    /// Descriptions loaded although their entry has no SHA-256 to compare with (hand-written
    /// entry, or `<id> (format file <path>)`: registered before the `.ksy` files were included);
    /// the caller warns.
    pub unchecked: Vec<String>,
}

const KSY_MARK: &str = "+ksy:";

/// SHA-256 over the `.ksy` files of a description (`<path> <sha256>` per line, sorted); `None`
/// if it has none.
fn ksy_hash(d: &crate::load::Loaded, root: &Path) -> Option<String> {
    let files: std::collections::BTreeSet<&String> =
        crate::load::ksy_paths(&d.desc.source).collect();
    let list: String = files
        .iter()
        .map(|k| format!("{k} {}\n", crate::load::ksy_sha256(root, k)))
        .collect();
    (!files.is_empty()).then(|| crate::load::sha256_hex(list.as_bytes()))
}

/// Status of the local descriptions [`with_local`] added, by `(id, sha256)`, so that
/// [`local_descriptions`] can write it to `meta.local_descriptions` without a field in the
/// (widely constructed) catalog structs. Keyed by the file hash: the same id with another
/// content is another entry.
static STATUS: LazyLock<Mutex<HashMap<(String, String), String>>> = LazyLock::new(Default::default);

/// Records the status of a description added outside [`with_local`] (own importers, ADR 0089),
/// so that [`local_descriptions`] names it in the case file.
pub(crate) fn set_status(id: &str, sha256: &str, status: &str) {
    if let Ok(mut st) = STATUS.lock() {
        st.insert((id.to_string(), sha256.to_string()), status.to_string());
    }
}

impl LocalCatalog {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join(FILE)
    }

    /// Reads the list; if it is missing, it is empty. A damaged list is set aside (see
    /// [`LocalCatalog::load_checked`]) and reported on stderr.
    pub fn load(config_dir: &Path) -> Result<LocalCatalog, CatalogError> {
        let (lc, warning) = Self::load_checked(config_dir)?;
        if let Some(w) = warning {
            let _ = w;
            flown6_log::warn!(crate::diag::codes::LOCAL_WARNING);
        }
        Ok(lc)
    }

    /// Reads the list strictly: missing = empty; damaged = renamed to
    /// `catalog-local.json.damaged-<timestamp>` (kept) and empty, with the warning; not readable
    /// = error, so that the next save never overwrites what could not be read.
    pub fn load_checked(config_dir: &Path) -> Result<(LocalCatalog, Option<String>), CatalogError> {
        let p = Self::path(config_dir);
        let loaded = flown6_guard::files::load_strict(&p, |b| {
            serde_json::from_slice::<LocalCatalog>(b).map_err(|e| e.to_string())
        })
        .map_err(|e| CatalogError::Io { path: p, source: e })?;
        Ok(loaded.or_else(LocalCatalog::default))
    }

    pub fn save(&self, config_dir: &Path) -> Result<(), CatalogError> {
        let p = Self::path(config_dir);
        let io = |e| CatalogError::Io {
            path: p.clone(),
            source: e,
        };
        std::fs::create_dir_all(config_dir).map_err(io)?;
        let text = serde_json::to_vec_pretty(self)
            .map_err(|e| io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(io)?;
        std::fs::rename(&tmp, &p).map_err(io)
    }

    /// Adds a description or replaces the entry with the same `id`. If the file is the one the
    /// entry's SHA-256 stands for, the `.ksy` files it reads are registered with it.
    pub fn upsert(&mut self, mut e: Entry) {
        if !e.sha256.is_empty()
            && !e.sha256.contains(KSY_MARK)
            && let Ok(c) = Catalog::load(&e.root)
            && let Some(h) = c
                .descriptions
                .iter()
                .find(|d| d.desc.id == e.id && d.sha256.eq_ignore_ascii_case(&e.sha256))
                .and_then(|d| ksy_hash(d, &e.root))
        {
            e.sha256 = format!("{}{KSY_MARK}{h}", e.sha256);
        }
        self.entries.retain(|x| x.id != e.id);
        self.entries.push(e);
        self.entries.sort_by(|a, b| a.id.cmp(&b.id));
    }

    /// Removes the description `id`; `true` if it existed.
    pub fn remove(&mut self, id: &str) -> bool {
        let n = self.entries.len();
        self.entries.retain(|x| x.id != id);
        n != self.entries.len()
    }

    pub fn set_status(&mut self, id: &str, status: &str) -> bool {
        match self.entries.iter_mut().find(|x| x.id == id) {
            Some(e) => {
                e.status = status.into();
                true
            }
            None => false,
        }
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|x| x.id == id)
    }

    /// The entries a processing run loads: see [`status::loadable`].
    pub fn active(&self, include_pending: bool) -> LocalCatalog {
        LocalCatalog {
            format: self.format.clone(),
            entries: self
                .entries
                .iter()
                .filter(|e| status::loadable(&e.status, include_pending))
                .cloned()
                .collect(),
        }
    }
}

/// Adds the local descriptions to `catalog`. A root that cannot be loaded is
/// skipped and reported; the run does not fail because of it. A description whose file does not
/// have the SHA-256 registered in its entry (changed since it was validated or verified) is
/// refused and reported in [`Merged::refused`]. The status is not filtered
/// here; callers pass [`LocalCatalog::active`].
pub fn with_local(catalog: &mut Catalog, local: &LocalCatalog) -> Merged {
    let mut m = Merged::default();
    let mut roots: Vec<&Path> = local.entries.iter().map(|e| e.root.as_path()).collect();
    roots.sort();
    roots.dedup();
    for root in roots {
        let wanted: Vec<&Entry> = local.entries.iter().filter(|e| e.root == root).collect();
        let loaded = match Catalog::load(root) {
            Ok(c) => c,
            Err(e) => {
                m.errors.push((root.to_path_buf(), e.to_string()));
                continue;
            }
        };
        // Local files that need a newer FLOW are skipped like official ones (ADR 0078).
        for sk in loaded.skipped {
            if wanted.iter().any(|e| e.id == sk.id)
                && !catalog.skipped.iter().any(|x| x.id == sk.id)
            {
                catalog.skipped.push(sk);
            }
        }
        for d in loaded.descriptions {
            let Some(entry) = wanted.iter().find(|e| e.id == d.desc.id) else {
                continue;
            };
            if catalog.descriptions.iter().any(|x| x.desc.id == d.desc.id) {
                m.superseded.push(d.desc.id.clone());
                continue;
            }
            let (registered, ksy_registered) = match entry.sha256.split_once(KSY_MARK) {
                Some((yaml, ksy)) => (yaml, Some(ksy)),
                None => (entry.sha256.as_str(), None),
            };
            let ksy = ksy_hash(&d, root);
            if entry.sha256.is_empty() {
                // Registration always records the hash; an entry without one was written by hand
                // or by a test. Loaded, but named so the run log shows it was not checked.
                m.unchecked.push(d.desc.id.clone());
            } else if !registered.eq_ignore_ascii_case(&d.sha256) {
                m.refused.push((
                    d.desc.id.clone(),
                    format!(
                        "file {} changed since it was registered (SHA-256 {} instead of {})",
                        d.file.display(),
                        d.sha256,
                        registered
                    ),
                ));
                continue;
            } else if let Some(ksy) = ksy {
                let files = crate::load::ksy_paths(&d.desc.source)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                match ksy_registered {
                    Some(r) if r.eq_ignore_ascii_case(&ksy) => {}
                    Some(_) => {
                        m.refused.push((
                            d.desc.id.clone(),
                            format!("format file {files} changed since it was registered"),
                        ));
                        continue;
                    }
                    // Registered before the `.ksy` files were included: loaded as before, but
                    // named.
                    None => m
                        .unchecked
                        .push(format!("{} (format file {files})", d.desc.id)),
                }
            }
            if let Ok(mut st) = STATUS.lock() {
                st.insert((d.desc.id.clone(), d.sha256.clone()), entry.status.clone());
            }
            m.added.push(d.desc.id.clone());
            catalog.descriptions.push(d);
        }
    }
    catalog
        .descriptions
        .sort_by(|a, b| a.desc.id.cmp(&b.desc.id).then(a.file.cmp(&b.file)));
    m
}

/// Local descriptions of a catalog: all whose file is not under `catalog.root`.
/// The run writes them to `meta.local_descriptions` (`{id, version, sha256, status}`; `status`
/// as registered when [`with_local`] added it, absent if it was added another way).
pub fn local_descriptions(catalog: &Catalog) -> Vec<serde_json::Value> {
    let st = STATUS.lock().map(|m| m.clone()).unwrap_or_default();
    catalog
        .descriptions
        .iter()
        .filter(|d| !d.file.starts_with(&catalog.root))
        .map(|d| {
            let mut v = serde_json::json!({
                "id": d.desc.id,
                "version": d.desc.version,
                "sha256": d.sha256,
            });
            if let Some(s) = st.get(&(d.desc.id.clone(), d.sha256.clone())) {
                v["status"] = serde_json::Value::String(s.clone());
            }
            v
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = "schema: 1\nid: android/com.x.y/msgs\nversion: 1\napp: { package: com.x.y, versions: [\"1\"] }\nplatform: android\ncategory: other\nsource: { kind: file, path_glob: \"a\" }\nfields:\n  n: { from: name, type: string }\nfixtures: [fixtures/com.x.y/1/a]\nground_truth: [truth/com.x.y/1/truth.jsonl]\n";

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, text).expect("write");
    }

    #[test]
    fn merges_local_and_official_wins() {
        let d = tempfile::tempdir().expect("tmp");
        let base = d.path().join("catalog");
        let local = d.path().join("staging");
        std::fs::create_dir_all(base.join("descriptions")).expect("mkdir");
        write(&local, "descriptions/android/com.x.y/msgs.yaml", YAML);
        let mut cat = Catalog::load(&base).expect("base");
        let cfg = d.path().join("cfg");
        let mut lc = LocalCatalog::load(&cfg).expect("empty");
        assert!(lc.entries.is_empty());
        lc.upsert(Entry {
            root: local.clone(),
            id: "android/com.x.y/msgs".into(),
            version: 1,
            sha256: String::new(),
            status: status::PENDING.into(),
            case: None,
            added_ms: 0,
        });
        lc.save(&cfg).expect("save");
        let lc = LocalCatalog::load(&cfg).expect("load");
        let m = with_local(&mut cat, &lc);
        assert_eq!(m.added, vec!["android/com.x.y/msgs".to_string()]);
        assert_eq!(local_descriptions(&cat).len(), 1);
        // Relative paths (`.ksy`) apply from the own staging folder, not from the catalog.
        let d = &cat.descriptions[0];
        assert_eq!(d.root(&cat.root), local.as_path());
        assert_eq!(cat.content_hash(), cat.content_hash());

        // Officially present → local one is dropped.
        write(&base, "descriptions/android/com.x.y/msgs.yaml", YAML);
        let mut cat = Catalog::load(&base).expect("base2");
        let m = with_local(&mut cat, &lc);
        assert!(m.added.is_empty());
        assert_eq!(m.superseded.len(), 1);
        assert!(local_descriptions(&cat).is_empty());
    }

    fn entry(root: &Path, sha256: &str, st: &str) -> Entry {
        Entry {
            root: root.to_path_buf(),
            id: "android/com.x.y/msgs".into(),
            version: 1,
            sha256: sha256.into(),
            status: st.into(),
            case: None,
            added_ms: 0,
        }
    }

    #[test]
    fn only_verified_and_shared_by_default_pending_on_request() {
        let mut lc = LocalCatalog::default();
        for (id, st) in [
            ("a/p", status::PENDING),
            ("a/v", status::VERIFIED),
            ("a/d", status::DEVIATION),
            ("a/n", status::NOT_POSSIBLE),
            ("a/s", status::SHARED),
        ] {
            let mut e = entry(Path::new("/x"), "", st);
            e.id = id.into();
            lc.upsert(e);
        }
        let ids = |l: LocalCatalog| l.entries.into_iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids(lc.active(false)), vec!["a/s", "a/v"]);
        assert_eq!(ids(lc.active(true)), vec!["a/p", "a/s", "a/v"]);
    }

    #[test]
    fn changed_file_is_refused_and_status_goes_to_meta() {
        let d = tempfile::tempdir().expect("tmp");
        let base = d.path().join("catalog");
        let local = d.path().join("staging");
        std::fs::create_dir_all(base.join("descriptions")).expect("mkdir");
        write(&local, "descriptions/android/com.x.y/msgs.yaml", YAML);
        let sha = crate::load::sha256_hex(YAML.as_bytes());

        // Registered hash matches: loaded, the status goes into `meta.local_descriptions`.
        let mut lc = LocalCatalog::default();
        lc.upsert(entry(&local, &sha, status::VERIFIED));
        let mut cat = Catalog::load(&base).expect("base");
        let m = with_local(&mut cat, &lc);
        assert_eq!(m.added.len(), 1, "{m:?}");
        assert!(m.refused.is_empty() && m.unchecked.is_empty());
        let meta = local_descriptions(&cat);
        assert_eq!(meta[0]["status"], "verified");
        assert_eq!(meta[0]["sha256"], sha.as_str());

        // The file changes after registration: refused, not in the catalog.
        write(
            &local,
            "descriptions/android/com.x.y/msgs.yaml",
            &format!("{YAML}# edited\n"),
        );
        let mut cat = Catalog::load(&base).expect("base");
        let m = with_local(&mut cat, &lc);
        assert!(m.added.is_empty());
        assert_eq!(m.refused.len(), 1);
        assert!(m.refused[0].1.contains("changed"), "{:?}", m.refused);
        assert!(cat.descriptions.is_empty());

        // An entry without a hash (hand-written) loads but is named as unchecked.
        let mut lc = LocalCatalog::default();
        lc.upsert(entry(&local, "", status::VERIFIED));
        let mut cat = Catalog::load(&base).expect("base");
        let m = with_local(&mut cat, &lc);
        assert_eq!(m.unchecked, vec!["android/com.x.y/msgs".to_string()]);
    }

    /// The `.ksy` a description reads is registered with it: changed later, it is refused. An
    /// entry from before that still loads, but is named.
    #[test]
    fn changed_format_file_is_refused() {
        let d = tempfile::tempdir().expect("tmp");
        let base = d.path().join("catalog");
        let local = d.path().join("staging");
        std::fs::create_dir_all(base.join("descriptions")).expect("mkdir");
        let yaml = YAML.replace(
            "source: { kind: file, path_glob: \"a\" }",
            "source: { kind: binary, path_glob: \"a\", ksy: formats/a.ksy }",
        );
        write(&local, "descriptions/android/com.x.y/msgs.yaml", &yaml);
        write(&local, "formats/a.ksy", "meta: { id: a, license: CC0 }\n");
        let sha = crate::load::sha256_hex(yaml.as_bytes());
        let load = |lc: &LocalCatalog| {
            let mut cat = Catalog::load(&base).expect("base");
            let m = with_local(&mut cat, lc);
            (m, cat.content_hash())
        };
        let mut lc = LocalCatalog::default();
        lc.upsert(entry(&local, &sha, status::VERIFIED));
        let (m, before) = load(&lc);
        assert_eq!(m.added.len(), 1, "{m:?}");
        assert!(m.refused.is_empty() && m.unchecked.is_empty(), "{m:?}");

        let old = LocalCatalog {
            entries: vec![entry(&local, &sha, status::VERIFIED)],
            ..Default::default()
        };
        let (m, _) = load(&old);
        assert_eq!(m.added.len(), 1);
        assert_eq!(
            m.unchecked,
            ["android/com.x.y/msgs (format file formats/a.ksy)"]
        );

        write(&local, "formats/a.ksy", "meta: { id: b, license: CC0 }\n");
        let (m, _) = load(&lc);
        assert!(m.added.is_empty());
        assert!(m.refused[0].1.contains("formats/a.ksy"), "{m:?}");
        // The content hash sees it as well.
        assert_ne!(load(&old).1, before);
    }

    #[test]
    fn damaged_list_is_kept_and_unreadable_list_is_an_error() {
        let d = tempfile::tempdir().expect("tmp");
        let cfg = d.path();
        std::fs::write(LocalCatalog::path(cfg), b"[ broken").expect("write");
        let (lc, warning) = LocalCatalog::load_checked(cfg).expect("load");
        assert!(lc.entries.is_empty());
        assert!(warning.expect("warning").contains("damaged"));
        assert!(!LocalCatalog::path(cfg).exists());
        let kept = std::fs::read_dir(cfg)
            .expect("dir")
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("catalog-local.json.damaged-")
            })
            .count();
        assert_eq!(kept, 1);

        #[cfg(unix)]
        {
            let d = tempfile::tempdir().expect("tmp");
            std::fs::create_dir(LocalCatalog::path(d.path())).expect("mkdir");
            assert!(LocalCatalog::load(d.path()).is_err());
            assert!(LocalCatalog::path(d.path()).is_dir());
        }
    }

    #[test]
    fn missing_root_is_reported_not_fatal() {
        let d = tempfile::tempdir().expect("tmp");
        let base = d.path().join("catalog");
        std::fs::create_dir_all(base.join("descriptions")).expect("mkdir");
        let mut cat = Catalog::load(&base).expect("base");
        let mut lc = LocalCatalog::default();
        lc.upsert(Entry {
            root: d.path().join("weg"),
            id: "a/b/c".into(),
            version: 1,
            sha256: String::new(),
            status: status::PENDING.into(),
            case: None,
            added_ms: 0,
        });
        let m = with_local(&mut cat, &lc);
        assert_eq!(m.errors.len(), 1);
        assert!(cat.descriptions.is_empty());
    }
}
