//! Own importers (ADR 0089): description files that a user or an organisation adds without
//! changing FLOW. Every `*.yaml` in an importer folder is loaded for every run:
//!
//! 1. `importer/` next to the program (for everyone who uses this installation),
//! 2. `importer/` in the user's configuration folder,
//! 3. the folders in the environment variable `FLOWN6_IMPORTERS` (separated like `PATH`).
//!
//! Never from the evidence or the case: a prepared exhibit must not bring its own importer.
//!
//! An importer is an ordinary description file with less to write. Missing fields get defaults:
//! `schema: 1`, `version: 1`, `platform: windows`, `category: other`,
//! `app: { package: custom.<folder>, versions: [] }`, `fixtures: []`, `ground_truth: []` and
//! `id: <platform>/<package>/<file name>`. The package must start with `custom.`; such
//! descriptions run on every image (platform neutral) and never collide with the official
//! catalog. The case file names them in `meta.local_descriptions` with status `custom`.

use crate::load::{Catalog, CatalogError, CheckContext, Issue, Loaded};
use std::path::{Path, PathBuf};

/// Folder name next to the program and in the configuration folder.
pub const DIR: &str = "importer";
/// Every importer package starts with this.
pub const PACKAGE_PREFIX: &str = "custom.";
/// Status in `meta.local_descriptions`.
pub const STATUS: &str = "custom";
/// Environment variable with further importer folders.
pub const ENV: &str = "FLOWN6_IMPORTERS";
/// Files per folder tree at most (a mistaken folder must not load a disk).
const MAX_FILES: usize = 2000;
const MAX_DEPTH: usize = 4;

/// The importer folders that exist, in loading order.
pub fn dirs(config_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        out.push(dir.join(DIR));
    }
    if let Some(c) = config_dir {
        out.push(c.join(DIR));
    }
    if let Some(v) = std::env::var_os(ENV) {
        out.extend(std::env::split_paths(&v));
    }
    let mut seen = Vec::new();
    out.retain(|d| {
        let key = std::fs::canonicalize(d).unwrap_or_else(|_| d.clone());
        let keep = d.is_dir() && !seen.contains(&key);
        seen.push(key);
        keep
    });
    out
}

/// `*.yaml` / `*.yml` below `dir` (sorted, at most [`MAX_FILES`], hidden folders skipped).
pub fn files(dir: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > MAX_DEPTH || out.len() >= MAX_FILES {
            return;
        }
        let Ok(rd) = std::fs::read_dir(d) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            // Symlinks are not followed (as for directory images).
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                walk(&p, depth + 1, out);
            } else if ft.is_file()
                && (name.ends_with(".yaml") || name.ends_with(".yml"))
                && out.len() < MAX_FILES
            {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out
}

fn slug(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let t = t.trim_matches('_').to_string();
    if t.is_empty() { "importer".into() } else { t }
}

/// Loads one importer file: defaults filled in, then the same checks as for the catalog
/// (schema, field rules), without fixtures and ground truth.
pub fn load_file(path: &Path, importer_dir: &Path) -> Result<Loaded, CatalogError> {
    let invalid = |issues: Vec<Issue>| CatalogError::Invalid {
        path: path.to_path_buf(),
        issues,
    };
    let bytes = std::fs::read(path).map_err(|source| CatalogError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let yaml = String::from_utf8(bytes)
        .map_err(|_| invalid(vec![Issue::new("schema", "", "file is not UTF-8")]))?;
    let sha256 = crate::sha256_hex(yaml.as_bytes());
    let mut v: serde_json::Value = serde_yaml::from_str(&yaml).map_err(|e| {
        invalid(vec![Issue::new(
            "schema",
            "",
            format!("not valid YAML: {e}"),
        )])
    })?;
    let Some(o) = v.as_object_mut() else {
        return Err(invalid(vec![Issue::new("schema", "", "not a mapping")]));
    };
    // Package: given, or `custom.<folder below the importer folder, else "importer">`.
    let folder = path
        .parent()
        .filter(|p| *p != importer_dir)
        .and_then(|p| p.file_name())
        .map(|n| slug(&n.to_string_lossy()))
        .unwrap_or_else(|| "importer".into());
    let app = o
        .entry("app")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid(vec![Issue::new("schema", "app", "app must be a mapping")]))?;
    let package = app
        .entry("package")
        .or_insert_with(|| serde_json::Value::String(format!("{PACKAGE_PREFIX}{folder}")))
        .as_str()
        .unwrap_or_default()
        .to_string();
    app.entry("versions")
        .or_insert_with(|| serde_json::json!([]));
    if !package.starts_with(PACKAGE_PREFIX) {
        return Err(invalid(vec![Issue::new(
            "schema",
            "app.package",
            format!(
                "an own importer's package must start with `{PACKAGE_PREFIX}` (e.g. `{PACKAGE_PREFIX}{folder}`), not `{package}`"
            ),
        )]));
    }
    o.entry("schema").or_insert(serde_json::json!(1));
    o.entry("version").or_insert(serde_json::json!(1));
    o.entry("category").or_insert(serde_json::json!("other"));
    o.entry("fixtures").or_insert(serde_json::json!([]));
    o.entry("ground_truth").or_insert(serde_json::json!([]));
    let platform = o
        .entry("platform")
        .or_insert(serde_json::json!("windows"))
        .as_str()
        .unwrap_or("windows")
        .to_string();
    let stem = path
        .file_stem()
        .map(|s| slug(&s.to_string_lossy()))
        .unwrap_or_else(|| "importer".into());
    let id = o
        .entry("id")
        .or_insert_with(|| serde_json::Value::String(format!("{platform}/{package}/{stem}")))
        .as_str()
        .unwrap_or_default()
        .to_string();
    let wanted_prefix = format!("{platform}/{package}/");
    if !id.starts_with(&wanted_prefix) {
        return Err(invalid(vec![Issue::new(
            "schema",
            "id",
            format!(
                "id must start with `{wanted_prefix}` (platform and package of the file), not `{id}`"
            ),
        )]));
    }
    if let Some(why) = crate::level::too_new(&v) {
        return Err(CatalogError::TooNew {
            path: path.to_path_buf(),
            id: Some(id),
            sha256,
            why,
        });
    }
    let desc = crate::load::parse_value(v).map_err(invalid)?;
    let ctx = CheckContext {
        catalog_root: importer_dir,
        enforce_path: false,
        third_party_licenses: None,
    };
    let mut issues = Vec::new();
    crate::load::check_variants(&desc, &ctx, &mut issues);
    if !issues.is_empty() {
        return Err(invalid(issues));
    }
    Ok(Loaded {
        desc,
        yaml,
        sha256,
        file: path.to_path_buf(),
    })
}

/// An error with all its findings (the plain message of an invalid file names only the file).
pub fn describe(e: &CatalogError) -> String {
    match e {
        CatalogError::Invalid { issues, .. } => issues
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "),
        other => other.to_string(),
    }
}

/// What [`add`] did.
#[derive(Debug, Default)]
pub struct Report {
    /// The folders that were searched.
    pub dirs: Vec<PathBuf>,
    /// Loaded importers: id and file.
    pub added: Vec<(String, PathBuf)>,
    /// Files that could not be loaded, with the reason (the run goes on without them).
    pub errors: Vec<(PathBuf, String)>,
    /// Ids that occur twice; the first file wins.
    pub duplicates: Vec<(String, PathBuf)>,
}

/// Adds the importers of `dirs` to `catalog`.
pub fn add(catalog: &mut Catalog, dirs: &[PathBuf]) -> Report {
    let mut r = Report {
        dirs: dirs.to_vec(),
        ..Default::default()
    };
    for dir in dirs {
        for f in files(dir) {
            match load_file(&f, dir) {
                Ok(l) => {
                    if catalog.descriptions.iter().any(|d| d.desc.id == l.desc.id) {
                        r.duplicates.push((l.desc.id.clone(), f));
                        continue;
                    }
                    crate::local::set_status(&l.desc.id, &l.sha256, STATUS);
                    r.added.push((l.desc.id.clone(), f));
                    catalog.descriptions.push(l);
                }
                Err(e) => r.errors.push((f, describe(&e))),
            }
        }
    }
    catalog
        .descriptions
        .sort_by(|a, b| a.desc.id.cmp(&b.desc.id).then(a.file.cmp(&b.file)));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().expect("dir")).expect("mkdir");
        std::fs::write(p, text).expect("write");
    }

    const MINIMAL: &str = "title: Zeiterfassung\ncategory: activity\nsource: { kind: table, path_glob: \"**/zeiten*.csv\" }\nfields:\n  timestamp: { from: Datum, type: datetime, format: pattern, pattern: \"%d.%m.%Y %H:%M\", tz: utc }\n  person: { from: Mitarbeiter, type: string }\n";

    #[test]
    fn defaults_and_ids() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path();
        write(&dir.join("zeiten.yaml"), MINIMAL);
        write(
            &dir.join("Firma X/rechnungen.yml"),
            &MINIMAL.replace("Zeiterfassung", "Rechnungen"),
        );
        write(&dir.join("bad.yaml"), "source: { kind: nope }\n");
        write(
            &dir.join("foreign.yaml"),
            &format!("app: {{ package: com.example }}\n{MINIMAL}"),
        );
        write(&dir.join(".hidden/x.yaml"), MINIMAL);
        let mut cat = Catalog {
            root: dir.to_path_buf(),
            descriptions: Vec::new(),
            skipped: Vec::new(),
        };
        let r = add(&mut cat, &[dir.to_path_buf()]);
        let ids: Vec<&str> = r.added.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(
            ids,
            [
                "windows/custom.firma_x/rechnungen",
                "windows/custom.importer/zeiten"
            ]
        );
        assert_eq!(r.errors.len(), 2, "{:?}", r.errors);
        assert!(r.errors.iter().any(|(_, e)| e.contains("custom.")));
        assert_eq!(cat.descriptions.len(), 2);
        let st = crate::local::local_descriptions(&Catalog {
            root: PathBuf::from("/elsewhere"),
            descriptions: cat.descriptions.clone(),
            skipped: Vec::new(),
        });
        assert!(st.iter().all(|v| v["status"] == STATUS), "{st:?}");
    }

    #[test]
    fn explicit_id_must_match_package() {
        let tmp = tempfile::tempdir().expect("tmp");
        let f = tmp.path().join("a.yaml");
        write(
            &f,
            &format!("id: windows/custom.x/a\napp: {{ package: custom.y }}\n{MINIMAL}"),
        );
        assert!(load_file(&f, tmp.path()).is_err());
        write(
            &f,
            &format!("id: windows/custom.y/eigene_id\napp: {{ package: custom.y }}\n{MINIMAL}"),
        );
        assert_eq!(
            load_file(&f, tmp.path()).expect("ok").desc.id,
            "windows/custom.y/eigene_id"
        );
    }
}
