//! Loading of description files and catalogs, schema check (check 1 from section 6).

use crate::glob::Glob;
use crate::model::{Description, Field, FieldType, Requires, SourceKind, Status};
use crate::sql::check_select_only;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const SCHEMA_JSON: &str = include_str!("../../../catalog/schema/description.v1.json");

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}: invalid description file")]
    Invalid { path: PathBuf, issues: Vec<Issue> },
    #[error("Catalog directory not found: {0}")]
    NoCatalog(PathBuf),
    /// Needs a newer FLOW (ADR 0078): `requires` above the catalog level or a newer `schema`.
    #[error("{path}: {why}")]
    TooNew {
        path: PathBuf,
        id: Option<String>,
        sha256: String,
        why: crate::level::TooNew,
    },
}

/// A finding of a check, with location in the document.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Issue {
    pub check: &'static str,
    pub at: String,
    pub message: String,
}

impl Issue {
    pub fn new(check: &'static str, at: impl Into<String>, message: impl Into<String>) -> Issue {
        Issue {
            check,
            at: at.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.at.is_empty() {
            write!(f, "[{}] {}", self.check, self.message)
        } else {
            write!(f, "[{}] {}: {}", self.check, self.at, self.message)
        }
    }
}

/// A loaded description file with original text and hash.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub desc: Description,
    pub yaml: String,
    pub sha256: String,
    /// File path on the host (only for messages and relative resolution).
    pub file: PathBuf,
}

impl Loaded {
    /// Catalog root of this description, against which relative paths (`.ksy`, fixtures) apply: the
    /// folder above `descriptions/`. Local descriptions (ADR 0060) are in their own
    /// staging folder, not under `catalog_root`; without `descriptions/` in the path, `catalog_root` applies.
    pub fn root<'a>(&'a self, catalog_root: &'a Path) -> &'a Path {
        if self.file.starts_with(catalog_root) {
            return catalog_root;
        }
        self.file
            .ancestors()
            .find(|p| p.file_name().is_some_and(|n| n == "descriptions"))
            .and_then(Path::parent)
            .unwrap_or(catalog_root)
    }
}

/// A catalog: root directory (`catalog/`) and all description files, sorted by `id`.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub root: PathBuf,
    pub descriptions: Vec<Loaded>,
    /// Files this engine cannot read because they need a newer FLOW (ADR 0078), sorted by file.
    pub skipped: Vec<Skipped>,
}

/// A description file skipped while loading because it needs a newer FLOW (ADR 0078).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Skipped {
    /// `id` from the file, if it could be read; otherwise the file path.
    pub id: String,
    /// Needed catalog level; 0 = newer description schema (`schema` above 1).
    pub requires: u64,
    pub sha256: String,
    #[serde(skip)]
    pub file: PathBuf,
    /// Human-readable reason.
    #[serde(skip)]
    pub why: String,
}

impl Skipped {
    /// Entry for `meta.skipped_descriptions`: `{id, requires, sha256}`.
    pub fn meta_json(&self) -> serde_json::Value {
        serde_json::json!({ "id": self.id, "requires": self.requires, "sha256": self.sha256 })
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

/// Formats of `kind: table` that `layout` can force (ADR 0089); without it the format is detected.
pub const TABLE_LAYOUTS: &[&str] = &["csv", "tsv", "semicolon", "pipe", "xlsx"];

/// Structures of `kind: export` (ADR 0085).
pub const EXPORT_LAYOUTS: &[&str] = &[
    "whatsapp_txt",
    "telegram_json",
    "takeout_records",
    "takeout_semantic",
    "meta_messages",
];

fn schema_validator() -> Result<&'static jsonschema::Validator, String> {
    static V: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    V.get_or_init(|| {
        let schema: serde_json::Value =
            serde_json::from_str(SCHEMA_JSON).map_err(|e| e.to_string())?;
        jsonschema::validator_for(&schema).map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Parses YAML text and checks it against the JSON schema; returns all schema findings.
/// A file that needs a newer FLOW (ADR 0078) yields one finding saying so.
pub fn parse_yaml(yaml: &str) -> Result<Description, Vec<Issue>> {
    match parse_checked(yaml) {
        Ok(d) => Ok(d),
        Err(Parse::Issues(i)) => Err(i),
        Err(Parse::TooNew(why, _)) => Err(vec![Issue::new("schema", "requires", why.to_string())]),
    }
}

enum Parse {
    Issues(Vec<Issue>),
    /// Too new for this engine; `id` from the raw document if present.
    TooNew(crate::level::TooNew, Option<String>),
}

fn parse_checked(yaml: &str) -> Result<Description, Parse> {
    let value: serde_json::Value = match serde_yaml::from_str(yaml) {
        Ok(v) => v,
        Err(e) => {
            return Err(Parse::Issues(vec![Issue::new(
                "schema",
                "",
                format!("not valid YAML: {e}"),
            )]));
        }
    };
    // Before the schema check: a newer file may contain fields this engine does not know.
    if let Some(why) = crate::level::too_new(&value) {
        let id = value.get("id").and_then(|v| v.as_str()).map(str::to_string);
        return Err(Parse::TooNew(why, id));
    }
    parse_value(value).map_err(Parse::Issues)
}

pub(crate) fn parse_value(value: serde_json::Value) -> Result<Description, Vec<Issue>> {
    let validator = schema_validator().map_err(|e| {
        vec![Issue::new(
            "schema",
            "",
            format!("schema cannot be loaded: {e}"),
        )]
    })?;
    let issues: Vec<Issue> = validator
        .iter_errors(&value)
        .map(|e| Issue::new("schema", e.instance_path().to_string(), e.to_string()))
        .collect();
    if !issues.is_empty() {
        return Err(issues);
    }
    let mut desc = serde_json::from_value::<Description>(value)
        .map_err(|e| vec![Issue::new("schema", "", e.to_string())])?;
    add_raw_fields(&mut desc);
    Ok(desc)
}

/// Every decoded column stays in the record as a tree, including what no field names.
fn add_raw_fields(d: &mut Description) {
    // Only whole columns; nested paths (`payload.8`) are already in the tree of their column.
    // Steps that yield text (`url`, `html`, `typedstream`) produce no tree: no raw field.
    let tree = |steps: &crate::model::DecodeSteps| {
        steps.steps().iter().any(|s| {
            !matches!(
                s,
                crate::model::Decode::Url
                    | crate::model::Decode::Html
                    | crate::model::Decode::Typedstream
                    | crate::model::Decode::Rot13
                    | crate::model::Decode::Base64
                    | crate::model::Decode::Utf16le
            )
        })
    };
    let columns: Vec<String> = d
        .source
        .decode
        .iter()
        .filter(|(k, v)| !k.contains('.') && tree(v))
        .map(|(k, _)| k.clone())
        .collect();
    for column in &columns {
        // Field names are lowercase (`^[a-z][a-z0-9_]*$`): `cachedData` → `cacheddata_raw`.
        let name: String = column
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let name = if name.starts_with(|c: char| c.is_ascii_lowercase()) {
            name
        } else {
            format!("c{name}")
        };
        d.fields
            .entry(format!("{name}_raw"))
            .or_insert_with(|| Field {
                from: column.clone(),
                ty: FieldType::Json,
                key: false,
                nullable: true,
                format: None,
                tz: None,
                raw: None,
                magnitude: None,
                pattern: None,
                label: None,
                zigzag: false,
                binary_as_hex: false,
                zero_null: false,
                values: indexmap::IndexMap::new(),
            });
    }
}

/// Loads a single description file (without context checks).
pub fn load_file(path: &Path) -> Result<Loaded, CatalogError> {
    let bytes = crate::pack::read(path).map_err(|source| CatalogError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let yaml = String::from_utf8(bytes).map_err(|_| CatalogError::Invalid {
        path: path.to_path_buf(),
        issues: vec![Issue::new("schema", "", "file is not UTF-8")],
    })?;
    let sha256 = sha256_hex(yaml.as_bytes());
    let desc = parse_checked(&yaml).map_err(|e| match e {
        Parse::Issues(issues) => CatalogError::Invalid {
            path: path.to_path_buf(),
            issues,
        },
        Parse::TooNew(why, id) => CatalogError::TooNew {
            path: path.to_path_buf(),
            id,
            sha256: sha256.clone(),
            why,
        },
    })?;
    Ok(Loaded {
        desc,
        yaml,
        sha256,
        file: path.to_path_buf(),
    })
}

/// The `.ksy` files a source refers to, itself and in its variants.
pub(crate) fn ksy_paths(s: &crate::model::Source) -> impl Iterator<Item = &String> {
    s.ksy
        .iter()
        .chain(s.variants.iter().filter_map(|v| v.ksy.as_ref()))
}

/// SHA-256 of a `.ksy` below `root`; `-` if it is missing.
pub(crate) fn ksy_sha256(root: &Path, ksy: &str) -> String {
    crate::pack::read(&root.join(ksy)).map_or_else(|_| "-".to_string(), |b| sha256_hex(&b))
}

impl Catalog {
    /// Loads all `descriptions/**/*.yaml` under `root`. Invalid files abort loading,
    /// with all findings; a catalog is either entirely valid or not at all.
    ///
    /// `root` is the folder `catalog/` or a packed catalog (`catalog.zip`, [`crate::pack`]); the
    /// files of a packed catalog carry the virtual path `<archive>/descriptions/…`.
    pub fn load(root: &Path) -> Result<Catalog, CatalogError> {
        if crate::pack::is_pack(root) {
            let pack = crate::pack::open(root).map_err(|source| CatalogError::Io {
                path: root.to_path_buf(),
                source,
            })?;
            if !pack.has_descriptions() {
                return Err(CatalogError::NoCatalog(root.to_path_buf()));
            }
            let mut files: Vec<PathBuf> = pack
                .description_files()
                .into_iter()
                .map(|rel| {
                    rel.split('/')
                        .fold(root.to_path_buf(), |p, part| p.join(part))
                })
                .collect();
            files.sort();
            return Catalog::from_files(root, &files);
        }
        let dir = root.join("descriptions");
        if !dir.is_dir() {
            return Err(CatalogError::NoCatalog(root.to_path_buf()));
        }
        Catalog::from_files(root, &description_files(&dir)?)
    }

    /// A catalog from explicitly given files (e.g. `staging/`), root for fixtures separately.
    /// Files that need a newer FLOW are skipped and listed in [`Catalog::skipped`] (ADR 0078);
    /// every other invalid file aborts loading.
    pub fn from_files(root: &Path, files: &[PathBuf]) -> Result<Catalog, CatalogError> {
        let mut descriptions = Vec::with_capacity(files.len());
        let mut skipped = Vec::new();
        for f in files {
            match load_file(f) {
                Ok(l) => descriptions.push(l),
                Err(CatalogError::TooNew {
                    path,
                    id,
                    sha256,
                    why,
                }) => skipped.push(Skipped {
                    id: id.unwrap_or_else(|| path.display().to_string()),
                    requires: why.level(),
                    sha256,
                    why: why.to_string(),
                    file: path,
                }),
                Err(e) => return Err(e),
            }
        }
        check_and_sort(root, &mut descriptions)?;
        skipped.sort_by(|a, b| a.file.cmp(&b.file));
        Ok(Catalog {
            root: root.to_path_buf(),
            descriptions,
            skipped,
        })
    }

    /// Only the files whose `id` is in `only` (empty = all).
    pub fn filter(&self, only: &[String]) -> Catalog {
        let descriptions = if only.is_empty() {
            self.descriptions.clone()
        } else {
            self.descriptions
                .iter()
                .filter(|d| only.iter().any(|o| o == &d.desc.id))
                .cloned()
                .collect()
        };
        let skipped = self
            .skipped
            .iter()
            .filter(|s| only.is_empty() || only.iter().any(|o| o == &s.id))
            .cloned()
            .collect();
        Catalog {
            root: self.root.clone(),
            descriptions,
            skipped,
        }
    }

    /// Content catalog version: SHA-256 over the sorted list `id sha256`, followed by
    /// `ksy <path> <sha256>` per referenced `.ksy` (sorted, without duplicates; the same path in
    /// two roots with different content: both; missing file:
    /// `-` instead of hash). Without `.ksy` the hash is the same as before.
    pub fn content_hash(&self) -> String {
        let mut h = Sha256::new();
        // Path as in the description (hash unchanged for the official catalog), read
        // relative to the root of the description (local descriptions, ADR 0060).
        let mut ksy = std::collections::BTreeSet::new();
        for d in &self.descriptions {
            h.update(d.desc.id.as_bytes());
            h.update(b" ");
            h.update(d.sha256.as_bytes());
            h.update(b"\n");
            let s = &d.desc.source;
            let root = d.root(&self.root);
            // By root and path: two local descriptions can have different files of one name.
            ksy.extend(ksy_paths(s).map(|k| (k.clone(), root.to_path_buf())));
        }
        let files: std::collections::BTreeSet<(String, String)> = ksy
            .into_iter()
            .map(|(k, root)| {
                let file = ksy_sha256(&root, &k);
                (k, file)
            })
            .collect();
        for (k, file) in files {
            h.update(format!("ksy {k} {file}\n").as_bytes());
        }
        hex(&h.finalize())
    }

    /// Git commit of the repo containing the catalog, without starting a process.
    pub fn git_commit(&self) -> Option<String> {
        read_git_head(&self.git_dir()?)
    }

    /// The `.git` folder of the repo containing the catalog.
    fn git_dir(&self) -> Option<PathBuf> {
        // A packed catalog (ADR 0093) is not a checkout, wherever the file lies: content hash.
        if crate::pack::is_pack(&self.root) {
            return None;
        }
        let mut dir = std::fs::canonicalize(&self.root).ok()?;
        loop {
            let git = dir.join(".git");
            if git.is_dir() {
                return Some(git);
            }
            if !dir.pop() {
                return None;
            }
        }
    }

    /// Catalog version for `meta.catalog_commit`: git commit, otherwise content hash. If the
    /// catalog differs from the commit (changed or new files under the root), the commit carries the
    /// suffix `-dirty`; the content is then only in `catalog_content_hash`. A repo that git must not
    /// be run in ([`GitDirty::Untrusted`]) counts as without git: content hash.
    pub fn version(&self) -> String {
        match self.git_commit() {
            Some(c) => match self.git_status(&owned_by_current_user) {
                GitDirty::Dirty => format!("{c}-dirty"),
                GitDirty::Clean | GitDirty::Unknown => c,
                GitDirty::Untrusted => format!("content:{}", self.content_hash()),
            },
            None => format!("content:{}", self.content_hash()),
        }
    }

    /// Does the catalog have uncommitted changes? `None` if `git` cannot (or must not) be called.
    pub fn git_dirty(&self) -> Option<bool> {
        match self.git_status(&owned_by_current_user) {
            GitDirty::Dirty => Some(true),
            GitDirty::Clean => Some(false),
            GitDirty::Unknown | GitDirty::Untrusted => None,
        }
    }

    /// `git status` of the catalog, only if the repo is trustworthy: a catalog can come from
    /// elsewhere together with its `.git`, and the repo's own config can make git start programs
    /// (fsmonitor, filter drivers, includes). Git only runs if the repo (folder, `.git`,
    /// `.git/config`) belongs to the current user (`owned`) and its config names nothing that
    /// starts a program ([`git_config_runs_programs`]); the user's own global config still applies.
    fn git_status(&self, owned: &dyn Fn(&Path) -> bool) -> GitDirty {
        let Some(git) = self.git_dir() else {
            return GitDirty::Unknown;
        };
        let top = git.parent().unwrap_or(&git);
        let config = git.join("config");
        let mut checked = vec![top, git.as_path(), self.root.as_path()];
        if config.exists() {
            checked.push(&config);
        }
        if !checked.iter().all(|p| owned(p)) {
            return GitDirty::Untrusted;
        }
        for name in ["config", "config.worktree"] {
            if std::fs::read_to_string(git.join(name)).is_ok_and(|c| git_config_runs_programs(&c)) {
                return GitDirty::Untrusted;
            }
        }
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        // `--no-optional-locks`: the query does not rewrite the repo's index. The `-c` overrides
        // keep git from starting helpers (fsmonitor, hooks) or fetching anything; the system
        // config is skipped.
        let out = std::process::Command::new("git")
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c"])
            .arg(format!("core.hooksPath={null}"))
            .args(["-c", "protocol.allow=never", "-C"])
            .arg(&self.root)
            .args([
                "status",
                "--porcelain",
                "--untracked-files=normal",
                "--",
                ".",
            ])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() && o.stdout.is_empty() => GitDirty::Clean,
            Ok(o) if o.status.success() => GitDirty::Dirty,
            _ => GitDirty::Unknown,
        }
    }
}

/// Result of [`Catalog::git_status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitDirty {
    Clean,
    Dirty,
    /// No repo, git missing or failed.
    Unknown,
    /// Git was not run: repo of another user or config that starts programs.
    Untrusted,
}

/// Does a repo config (`.git/config`) contain settings that make `git status` start a program
/// or read further config? Filter drivers (`[filter "x"]`, run for files marked in
/// `.gitattributes`), fsmonitor, includes, and the usual command settings. Matching is coarse
/// (section and key names, case-insensitive): a false positive only costs the git version.
fn git_config_runs_programs(config: &str) -> bool {
    const SUSPECT: [&str; 13] = [
        "[filter",
        "[include",
        "fsmonitor",
        "hookspath",
        "textconv",
        "sshcommand",
        "askpass",
        "gitproxy",
        "pager",
        "editor",
        "helper",
        "command",
        "program",
    ];
    // Section headers may carry spaces (`[ filter "x" ]`): compare without whitespace.
    let compact: String = config
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    SUSPECT.iter().any(|s| compact.contains(s))
}

/// Does `path` belong to the current user? Windows: no owner check (ACLs), always true.
fn owned_by_current_user(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        std::fs::symlink_metadata(path).is_ok_and(|m| m.uid() == me)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// Sorted by `id`; an `id` may occur only once in the catalog. Variants must already be
/// right at load time (source kind fits, `query` per SQLite variant, `.ksy` present), otherwise
/// a variant would silently drop out only during the run.
fn check_and_sort(root: &Path, descriptions: &mut [Loaded]) -> Result<(), CatalogError> {
    let ctx = CheckContext {
        catalog_root: root,
        enforce_path: false,
        third_party_licenses: None,
    };
    for l in descriptions.iter() {
        let mut issues = Vec::new();
        check_variants(&l.desc, &ctx, &mut issues);
        if !issues.is_empty() {
            return Err(CatalogError::Invalid {
                path: l.file.clone(),
                issues,
            });
        }
    }
    descriptions.sort_by(|a, b| a.desc.id.cmp(&b.desc.id).then(a.file.cmp(&b.file)));
    for w in descriptions.windows(2) {
        if w[0].desc.id == w[1].desc.id {
            return Err(CatalogError::Invalid {
                path: w[1].file.clone(),
                issues: vec![Issue::new(
                    "schema",
                    "id",
                    format!(
                        "id `{}` occurs twice (also in {})",
                        w[0].desc.id,
                        w[0].file.display()
                    ),
                )],
            });
        }
    }
    Ok(())
}

/// A commit ID (SHA-1 or SHA-256, hex) – nothing else is recorded as the catalog version.
fn is_commit_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_git_head(git: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(r) = head.strip_prefix("ref: ") {
        // Only refs under `.git/refs/`: a bundled `.git/HEAD` must not point to an
        // arbitrary file on the machine (its content would otherwise appear as the version in the case file).
        if !r.starts_with("refs/") || r.split(['/', '\\']).any(|seg| seg == "..") {
            return None;
        }
        if let Ok(c) = std::fs::read_to_string(git.join(r)) {
            return Some(c.trim().to_string()).filter(|c| is_commit_id(c));
        }
        let packed = std::fs::read_to_string(git.join("packed-refs")).ok()?;
        return packed
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(_, name)| name.trim() == r)
            .map(|(c, _)| c.trim().to_string())
            .filter(|c| is_commit_id(c));
    }
    Some(head.to_string()).filter(|c| is_commit_id(c))
}

/// All description files (`*.yaml`, `*.yml`) below `dir`, sorted. The same selection as
/// [`Catalog::load`] uses, so that `validate` checks exactly what a run would load.
pub fn description_files(dir: &Path) -> Result<Vec<PathBuf>, CatalogError> {
    let mut files = Vec::new();
    collect_yaml(dir, &mut files)?;
    files.sort();
    Ok(files)
}

/// The catalog directory above a description file: the nearest folder that contains
/// `schema/description.v1.json`.
pub fn find_catalog_root(file: &Path) -> Option<PathBuf> {
    let mut dir = std::fs::canonicalize(file).ok()?;
    while dir.pop() {
        if dir.join("schema").join("description.v1.json").is_file() {
            return Some(dir);
        }
    }
    None
}

/// Content of `THIRD_PARTY_LICENSES` next to the catalog directory (repository root), if present;
/// used by the static checks for `derived_from`.
pub fn third_party_licenses(catalog_root: &Path) -> Option<String> {
    std::fs::read_to_string(catalog_root.join("..").join("THIRD_PARTY_LICENSES")).ok()
}

fn collect_yaml(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CatalogError> {
    let rd = std::fs::read_dir(dir).map_err(|source| CatalogError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for e in rd {
        let e = e.map_err(|source| CatalogError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let p = e.path();
        if p.is_dir() {
            collect_yaml(&p, out)?;
        } else if p.extension().is_some_and(|x| x == "yaml" || x == "yml") {
            out.push(p);
        }
    }
    Ok(())
}

/// Context for the static checks.
pub struct CheckContext<'a> {
    /// `catalog/` directory against which fixtures, ground truth and `.ksy` are resolved.
    pub catalog_root: &'a Path,
    /// If set, `id` must match the file path under `descriptions/`.
    pub enforce_path: bool,
    /// Content of `THIRD_PARTY_LICENSES`, if present (for `derived_from`).
    pub third_party_licenses: Option<&'a str>,
}

/// `source.variants`: what a variant must and may specify depends on the source kind.
pub(crate) fn check_variants(d: &Description, ctx: &CheckContext<'_>, out: &mut Vec<Issue>) {
    let c = "schema";
    let kind = d.source.kind;
    if !d.source.variants.is_empty() && kind == SourceKind::File {
        out.push(Issue::new(
            c,
            "source.variants",
            "variants is not possible with file",
        ));
    }
    let mut names = std::collections::HashSet::new();
    for (i, v) in d.source.variants.iter().enumerate() {
        let at = format!("source.variants[{i}]");
        if !names.insert(v.name.as_str()) {
            out.push(Issue::new(
                c,
                &at,
                format!("name `{}` occurs twice", v.name),
            ));
        }
        let empty = match (&v.requires, kind) {
            (Requires::Tables(t), SourceKind::Sqlite) => t.is_empty(),
            (Requires::Paths(p), k) if k != SourceKind::Sqlite => p.is_empty(),
            (Requires::Tables(_), _) => {
                out.push(Issue::new(c, &at, "requires is a list of paths here"));
                false
            }
            (Requires::Paths(_), _) => {
                out.push(Issue::new(
                    c,
                    &at,
                    "requires is a mapping table → columns with sqlite",
                ));
                false
            }
        };
        if empty {
            out.push(Issue::new(c, &at, "requires must not be empty"));
        }
        if kind == SourceKind::Sqlite {
            match &v.query {
                Some(q) => {
                    if let Err(e) = check_select_only(q) {
                        out.push(Issue::new(c, format!("{at}.query"), e.to_string()));
                    }
                }
                None => out.push(Issue::new(c, &at, "sqlite requires query per variant")),
            }
            if !v.map.is_empty() {
                out.push(Issue::new(
                    c,
                    &at,
                    "map does not exist with sqlite, use `AS` there",
                ));
            }
        } else if v.query.is_some() {
            out.push(Issue::new(c, &at, "query is only allowed with sqlite"));
        }
        match &v.when {
            Some(w) if kind == SourceKind::Sqlite => {
                if let Err(e) = check_select_only(w) {
                    out.push(Issue::new(c, format!("{at}.when"), e.to_string()));
                }
            }
            Some(_) => out.push(Issue::new(c, &at, "when is only allowed with sqlite")),
            None => {}
        }
        if matches!(kind, SourceKind::Plist | SourceKind::Json | SourceKind::Xml) {
            if v.path.is_none() && d.source.path.is_none() {
                out.push(Issue::new(c, &at, "path missing in variant and source"));
            }
        } else if v.path.is_some() {
            out.push(Issue::new(c, &at, "path is not allowed here"));
        }
        if v.key_prefix.is_some() && kind != SourceKind::Leveldb {
            out.push(Issue::new(
                c,
                &at,
                "key_prefix is only allowed with leveldb",
            ));
        }
        if v.records.is_some() && kind == SourceKind::File {
            out.push(Issue::new(c, &at, "records is not possible with file"));
        }
        match (&v.ksy, &d.source.ksy) {
            (Some(k), _) if kind == SourceKind::Binary => {
                check_catalog_file(ctx.catalog_root, k, &format!("{at}.ksy"), out, true);
            }
            (Some(_), _) => out.push(Issue::new(c, &at, "ksy is only allowed with binary")),
            (None, None) if kind == SourceKind::Binary => {
                out.push(Issue::new(c, &at, "ksy missing in variant and source"));
            }
            _ => {}
        }
    }
}

/// Check 1 beyond the JSON schema: consistency, SELECT-only, paths, provenance.
pub fn static_checks(l: &Loaded, ctx: &CheckContext<'_>) -> Vec<Issue> {
    let d = &l.desc;
    let mut out = Vec::new();
    let c = "schema";

    let parts: Vec<&str> = d.id.split('/').collect();
    if parts.len() == 3 {
        if parts[0] != d.platform.as_str() {
            out.push(Issue::new(
                c,
                "id",
                format!(
                    "platform in id ({}) ≠ platform ({})",
                    parts[0],
                    d.platform.as_str()
                ),
            ));
        }
        if parts[1] != d.app.package {
            out.push(Issue::new(
                c,
                "id",
                format!(
                    "package in id ({}) ≠ app.package ({})",
                    parts[1], d.app.package
                ),
            ));
        }
    }
    if ctx.enforce_path {
        let expected = ctx
            .catalog_root
            .join("descriptions")
            .join(format!("{}.yaml", d.id));
        let same = match (
            std::fs::canonicalize(&expected),
            std::fs::canonicalize(&l.file),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if !same {
            out.push(Issue::new(
                c,
                "id",
                format!(
                    "id does not match the file path; expected descriptions/{}.yaml",
                    d.id
                ),
            ));
        }
    }

    // Glob
    // The viewer shows "Media" and "Documents" by file type of the medium; a collection without
    // a `media_ref` field would be invisible there (ADR 0058).
    if matches!(d.category.as_str(), "media" | "documents")
        && !d
            .fields
            .values()
            .any(|f| f.ty == crate::model::FieldType::MediaRef)
    {
        out.push(Issue::new(
            c,
            "category",
            format!(
                "category `{}` requires a field of type media_ref (the viewer sorts there by file type); without a file choose another category",
                d.category
            ),
        ));
    }
    if let Err(e) = Glob::new(&d.source.path_glob) {
        out.push(Issue::new(c, "source.path_glob", e.to_string()));
    }

    // Source
    check_variants(d, ctx, &mut out);
    let has_variants = !d.source.variants.is_empty();
    match d.source.kind {
        SourceKind::Sqlite => match &d.source.query {
            Some(_) if has_variants => out.push(Issue::new(
                c,
                "source.query",
                "with variants, query belongs in the variants",
            )),
            Some(q) => {
                if let Err(e) = check_select_only(q) {
                    out.push(Issue::new(c, "source.query", e.to_string()));
                }
            }
            None if has_variants => {}
            None => out.push(Issue::new(c, "source.query", "sqlite requires query")),
        },
        SourceKind::Binary => match &d.source.ksy {
            Some(k) => check_catalog_file(ctx.catalog_root, k, "source.ksy", &mut out, true),
            None if has_variants => {}
            None => out.push(Issue::new(c, "source.ksy", "binary requires ksy")),
        },
        SourceKind::Text => match &d.source.pattern {
            Some(p) => match regex::Regex::new(p) {
                Ok(r) if r.capture_names().flatten().next().is_none() => out.push(Issue::new(
                    c,
                    "source.pattern",
                    "pattern needs at least one named group (?P<name>…)",
                )),
                Ok(_) => {}
                Err(e) => out.push(Issue::new(c, "source.pattern", e.to_string())),
            },
            None => out.push(Issue::new(c, "source.pattern", "text requires pattern")),
        },
        _ => {
            if d.source.query.is_some() {
                out.push(Issue::new(
                    c,
                    "source.query",
                    "query is only allowed with sqlite",
                ));
            }
        }
    }
    if d.source.records.is_some() && d.source.kind == SourceKind::File {
        out.push(Issue::new(
            c,
            "source.records",
            "records is not possible with file",
        ));
    }
    if !d.source.files.is_empty() && d.source.kind == SourceKind::File {
        out.push(Issue::new(
            c,
            "source.files",
            "files is not possible with file",
        ));
    }
    for (name, f) in &d.source.files {
        if f.decrypt.is_some() && f.key.is_none() {
            out.push(Issue::new(
                c,
                format!("source.files.{name}"),
                "decrypt requires key (column with the key)",
            ));
        }
    }
    if !d.source.unmatched.is_report() && (d.source.kind != SourceKind::Text || d.source.multiline)
    {
        out.push(Issue::new(
            c,
            "source.unmatched",
            "unmatched is only allowed with kind text without multiline",
        ));
    }
    if let Some(p) = &d.source.pattern
        && d.source.kind != SourceKind::Text
    {
        if d.source.records.is_none() {
            out.push(Issue::new(
                c,
                "source.pattern",
                "pattern requires kind text or records (matches in the text with records)",
            ));
        } else if let Err(e) = regex::Regex::new(p) {
            out.push(Issue::new(c, "source.pattern", e.to_string()));
        }
    }
    if !d.source.attach.is_empty() && d.source.kind != SourceKind::Sqlite {
        out.push(Issue::new(
            c,
            "source.attach",
            "attach is only allowed with sqlite",
        ));
    }
    if let Some(ci) = &d.source.cipher {
        use crate::model::CipherKind;
        let ok = matches!(
            (ci.kind, d.source.kind),
            (CipherKind::Sqlcipher4, SourceKind::Sqlite)
                | (CipherKind::AesGcmRecord, SourceKind::Plist)
                | (
                    CipherKind::ChachapolyRecord,
                    SourceKind::Plist | SourceKind::Json
                )
        );
        if !ok {
            out.push(Issue::new(
                c,
                "source.cipher",
                "cipher: sqlcipher4 only with sqlite, aes_gcm_record only with plist, chachapoly_record only with plist or json",
            ));
        }
        let file_ok = ci.key.file.as_deref().is_none_or(|f| {
            !f.is_empty() && !f.contains('/') && !f.contains('\\') && f != "." && f != ".."
        });
        if ci.key.keychain.is_some() == ci.key.file.is_some() || !file_ok {
            out.push(Issue::new(
                c,
                "source.cipher.key",
                "cipher.key: exactly one of keychain or file (file name only)",
            ));
        }
        if ci.key.file.is_some() && ci.kind != CipherKind::Sqlcipher4 {
            out.push(Issue::new(
                c,
                "source.cipher.key",
                "cipher.key.file only with sqlcipher4",
            ));
        }
    }
    if !d.source.decode.is_empty() && d.source.kind == SourceKind::File {
        out.push(Issue::new(
            c,
            "source.decode",
            "decode is not possible with file",
        ));
    }
    match (&d.source.layout, d.source.kind) {
        (Some(v), SourceKind::Git) if v != "jami" => {
            out.push(Issue::new(c, "source.layout", "layout must be jami"));
        }
        (Some(v), SourceKind::Export) if !EXPORT_LAYOUTS.contains(&v.as_str()) => {
            out.push(Issue::new(
                c,
                "source.layout",
                format!("layout must be one of {}", EXPORT_LAYOUTS.join(", ")),
            ));
        }
        (None, SourceKind::Export) => {
            out.push(Issue::new(c, "source.layout", "export requires layout"));
        }
        (Some(v), SourceKind::Table) if !TABLE_LAYOUTS.contains(&v.as_str()) => {
            out.push(Issue::new(
                c,
                "source.layout",
                format!("layout must be one of {}", TABLE_LAYOUTS.join(", ")),
            ));
        }
        (Some(_), k)
            if k != SourceKind::Git && k != SourceKind::Export && k != SourceKind::Table =>
        {
            out.push(Issue::new(
                c,
                "source.layout",
                "layout is only allowed with git, export and table",
            ));
        }
        _ => {}
    }
    match (d.source.rows.as_deref(), d.source.kind) {
        (Some("no_header"), k) if k != SourceKind::Table => {
            out.push(Issue::new(
                c,
                "source.rows",
                "no_header is only allowed with table",
            ));
        }
        (Some("values" | "keys"), SourceKind::Table) => {
            out.push(Issue::new(c, "source.rows", "table allows only no_header"));
        }
        _ => {}
    }
    if let Some(v) = &d.source.value {
        if d.source.kind != SourceKind::Leveldb {
            out.push(Issue::new(
                c,
                "source.value",
                "value is only allowed with leveldb",
            ));
        } else if !["blob", "json", "string"].contains(&v.as_str()) {
            out.push(Issue::new(
                c,
                "source.value",
                "value must be blob, json or string",
            ));
        }
    }

    // Fields
    for (name, f) in &d.fields {
        let at = format!("fields.{name}");
        if f.ty == FieldType::Datetime {
            if f.format.is_none() {
                out.push(Issue::new(c, &at, "datetime requires format"));
            }
            match f.tz.as_deref() {
                None => out.push(Issue::new(c, &at, "datetime requires tz")),
                Some("utc" | crate::model::TZ_LOCAL) => {}
                Some(other) => {
                    if !d.fields.contains_key(other) {
                        out.push(Issue::new(
                            c,
                            &at,
                            format!("tz `{other}` is neither `utc` nor a field name"),
                        ));
                    }
                }
            }
        } else if f.format.is_some() || f.tz.is_some() {
            out.push(Issue::new(c, &at, "format/tz only with datetime"));
        }
        match (f.format, &f.pattern) {
            (Some(crate::model::DatetimeFormat::Pattern), None) => {
                out.push(Issue::new(c, &at, "format: pattern requires pattern"));
            }
            (Some(crate::model::DatetimeFormat::Pattern), Some(p)) => {
                if let Err(e) = crate::pattern::check(p) {
                    out.push(Issue::new(c, &at, format!("pattern: {e}")));
                }
            }
            (_, Some(_)) => {
                out.push(Issue::new(c, &at, "pattern only with format: pattern"));
            }
            _ => {}
        }
        if f.zigzag && !matches!(f.ty, FieldType::Integer | FieldType::Datetime) {
            out.push(Issue::new(c, &at, "zigzag only with integer and datetime"));
        }
        if f.binary_as_hex && f.ty != FieldType::String {
            out.push(Issue::new(c, &at, "binary_as_hex only with string"));
        }
        if !f.values.is_empty() && f.ty != FieldType::String {
            out.push(Issue::new(c, &at, "values only with string"));
        }
    }

    // Views
    if let Some(v) = &d.views {
        let mut need = |field: &str, at: &str, ty: Option<&[FieldType]>| match d.fields.get(field) {
            None => out.push(Issue::new(c, at, format!("field `{field}` does not exist"))),
            Some(f) => {
                if let Some(tys) = ty
                    && !tys.contains(&f.ty)
                {
                    out.push(Issue::new(
                        c,
                        at,
                        format!(
                            "field `{field}` has type {} (expected {:?})",
                            f.ty.as_str(),
                            tys
                        ),
                    ));
                }
            }
        };
        let dt: &[FieldType] = &[FieldType::Datetime];
        let num: &[FieldType] = &[FieldType::Float, FieldType::Integer, FieldType::String];
        let media: &[FieldType] = &[FieldType::MediaRef, FieldType::Blob];
        if let Some(ch) = &v.chat {
            need(&ch.thread, "views.chat.thread", None);
            need(&ch.sender, "views.chat.sender", None);
            need(&ch.body, "views.chat.body", None);
            need(&ch.time, "views.chat.time", Some(dt));
            if let Some(x) = &ch.direction {
                need(x, "views.chat.direction", None);
            }
            if let Some(x) = &ch.recipient {
                need(x, "views.chat.recipient", None);
            }
            if let Some(x) = &ch.media {
                need(x, "views.chat.media", Some(media));
            }
        }
        if let Some(m) = &v.map {
            need(&m.lat, "views.map.lat", Some(num));
            need(&m.lon, "views.map.lon", Some(num));
            if let Some(t) = &m.time {
                need(t, "views.map.time", Some(dt));
            }
            if let Some(t) = &m.label {
                need(t, "views.map.label", None);
            }
        }
        if let Some(g) = &v.gallery {
            need(&g.media, "views.gallery.media", Some(media));
            if let Some(t) = &g.time {
                need(t, "views.gallery.time", Some(dt));
            }
        }
        if let Some(tl) = &v.timeline {
            for t in tl {
                need(t, "views.timeline", Some(dt));
            }
        }
    }

    // Fixtures and ground truth: mandatory, relative, inside the catalog.
    if d.fixtures.is_empty() {
        out.push(Issue::new(
            c,
            "fixtures",
            "at least one fixture is mandatory",
        ));
    }
    if d.ground_truth.is_empty() {
        out.push(Issue::new(
            c,
            "ground_truth",
            "ground truth is mandatory; a description file without ground truth does not exist",
        ));
    }
    for (i, f) in d.fixtures.iter().enumerate() {
        check_catalog_file(
            ctx.catalog_root,
            f,
            &format!("fixtures[{i}]"),
            &mut out,
            false,
        );
        if !f.starts_with("fixtures/") {
            out.push(Issue::new(
                c,
                format!("fixtures[{i}]"),
                "fixtures go under fixtures/",
            ));
        }
    }
    for (i, f) in d.ground_truth.iter().enumerate() {
        check_catalog_file(
            ctx.catalog_root,
            f,
            &format!("ground_truth[{i}]"),
            &mut out,
            false,
        );
        if !f.starts_with("truth/") || !f.ends_with(".jsonl") {
            out.push(Issue::new(
                c,
                format!("ground_truth[{i}]"),
                "ground truth goes under truth/ as .jsonl",
            ));
        }
    }

    // Provenance of ported files.
    if d.status() == Status::Seed {
        if d.derived_from.is_empty() {
            out.push(Issue::new(
                c,
                "derived_from",
                "status: seed requires derived_from",
            ));
        }
        if d.seeded_at.is_none() {
            out.push(Issue::new(
                c,
                "seeded_at",
                "status: seed requires seeded_at (date for the 90-day reminder)",
            ));
        }
    }
    for (i, s) in d.derived_from.iter().enumerate() {
        let at = format!("derived_from[{i}]");
        if s.path.as_deref().unwrap_or("").is_empty() {
            out.push(Issue::new(c, &at, "path missing"));
        }
        if s.commit.as_deref().unwrap_or("").is_empty() {
            out.push(Issue::new(c, &at, "commit missing"));
        }
        if let Some(tpl) = ctx.third_party_licenses
            && !tpl.contains(&s.project)
        {
            out.push(Issue::new(
                c,
                &at,
                format!("source `{}` missing from THIRD_PARTY_LICENSES", s.project),
            ));
        }
    }
    // Catalog level (ADR 0078): `requires` exactly as computed.
    out.extend(crate::level::check(d));
    out
}

fn check_catalog_file(
    root: &Path,
    rel: &str,
    at: &str,
    out: &mut Vec<Issue>,
    needs_license_header: bool,
) {
    let p = Path::new(rel);
    // No `..`, no root and no drive prefix: `C:x` is not absolute on Windows, but replaces the
    // catalog root when joined.
    if p.is_absolute()
        || rel.contains(':')
        || !p.components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        out.push(Issue::new(
            "schema",
            at,
            "path must be relative to the catalog, without `..`",
        ));
        return;
    }
    let full = root.join(p);
    // A fixture may be stored encoded (`fixture.rs`), but not in both forms.
    let encoded = rel.starts_with("fixtures/") && crate::fixture::encoded_path(&full).is_file();
    if encoded && full.is_file() {
        out.push(Issue::new(
            "schema",
            at,
            format!("{rel}: stored in plain and in encoded form, remove one"),
        ));
        return;
    }
    if !encoded && !crate::pack::is_file(&full) {
        out.push(Issue::new("schema", at, format!("file missing: {rel}")));
        return;
    }
    if needs_license_header {
        let head = crate::pack::read_to_string(&full).unwrap_or_default();
        let head: String = head.lines().take(15).collect::<Vec<_>>().join("\n");
        if !head.to_ascii_lowercase().contains("license") {
            out.push(Issue::new(
                "schema",
                at,
                "`.ksy` needs a license header (meta.license or comment)",
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_file_paths_stay_in_the_catalog() {
        let d = tempfile::tempdir().expect("tmp");
        // On Windows, joining a drive-relative path escapes the temporary directory.
        #[cfg(not(windows))]
        std::fs::write(d.path().join("C:x.ksy"), "# license: CC0").expect("w");
        std::fs::write(d.path().join("ok.ksy"), "# license: CC0").expect("w");
        for bad in [
            "/etc/passwd",
            "../x.ksy",
            "a/../../x.ksy",
            "C:x.ksy",
            "C:/x.ksy",
        ] {
            let mut out = Vec::new();
            check_catalog_file(d.path(), bad, "source.ksy", &mut out, false);
            assert_eq!(out.len(), 1, "{bad}");
            assert!(out[0].message.contains("relative to the catalog"), "{bad}");
        }
        let mut out = Vec::new();
        check_catalog_file(d.path(), "./ok.ksy", "source.ksy", &mut out, true);
        assert!(out.is_empty());
    }

    pub const SAMPLE: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: ["14.3.2"] }
platform: android
category: messaging
source:
  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msgstore*.db"
  query: SELECT id, ts, sender, body FROM messages
fields:
  id:        { from: id, type: string, key: true }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
  sender:    { from: sender, type: string }
  body:      { from: body, type: string }
views:
  timeline: [timestamp]
fixtures: [fixtures/com.example.chat/14.3.2/msgstore.db]
ground_truth: [truth/com.example.chat/14.3.2/truth.jsonl]
"#;

    fn write(dir: &Path, rel: &str, text: &str) -> PathBuf {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text).expect("write");
        p
    }

    #[test]
    fn newer_files_are_skipped_not_fatal() {
        // ADR 0078: a file for a higher catalog level (with a field this engine does not know)
        // or a newer schema is skipped; the rest of the catalog loads.
        let dir = tempfile::tempdir().expect("tmp");
        write(
            dir.path(),
            "descriptions/android/com.example.chat/messages.yaml",
            SAMPLE,
        );
        let level = crate::CATALOG_LEVEL + 1;
        let newer = SAMPLE
            .replace("schema: 1\n", &format!("schema: 1\nrequires: {level}\n"))
            .replace(
                "id: android/com.example.chat/messages",
                "id: android/com.example.chat/calls",
            )
            .replace(
                "  kind: sqlite\n",
                "  kind: some_future_kind\n  future_option: true\n",
            );
        let newer_path = write(
            dir.path(),
            "descriptions/android/com.example.chat/calls.yaml",
            &newer,
        );
        write(
            dir.path(),
            "descriptions/android/com.example.chat/zz_v2.yaml",
            "schema: 2\nid: android/com.example.chat/zz_v2\nwhatever: {}\n",
        );
        let cat = Catalog::load(dir.path()).expect("load");
        assert_eq!(cat.descriptions.len(), 1);
        assert_eq!(
            cat.descriptions[0].desc.id,
            "android/com.example.chat/messages"
        );
        assert_eq!(cat.skipped.len(), 2, "{:?}", cat.skipped);
        assert_eq!(cat.skipped[0].id, "android/com.example.chat/calls");
        assert_eq!(cat.skipped[0].requires, u64::from(level));
        assert_eq!(cat.skipped[0].sha256, sha256_hex(newer.as_bytes()));
        assert!(cat.skipped[0].why.contains("update FLOW"));
        assert_eq!(cat.skipped[1].id, "android/com.example.chat/zz_v2");
        assert_eq!(cat.skipped[1].requires, 0);
        assert_eq!(
            cat.skipped[0].meta_json(),
            serde_json::json!({"id": "android/com.example.chat/calls", "requires": level, "sha256": cat.skipped[0].sha256})
        );
        // Skipped files do not change the content hash of what was loaded.
        let only = dir.path().join("only");
        write(
            &only,
            "descriptions/android/com.example.chat/messages.yaml",
            SAMPLE,
        );
        assert_eq!(
            cat.content_hash(),
            Catalog::load(&only).expect("load").content_hash()
        );
        // A single file says why it cannot be read.
        match load_file(&newer_path) {
            Err(e @ CatalogError::TooNew { .. }) => {
                assert!(e.to_string().contains("catalog level"))
            }
            other => panic!("expected TooNew, got {other:?}"),
        }
        // A broken file without `requires` still aborts loading.
        write(
            dir.path(),
            "descriptions/android/com.example.chat/broken.yaml",
            &SAMPLE
                .replace(
                    "id: android/com.example.chat/messages",
                    "id: android/com.example.chat/broken",
                )
                .replace("  kind: sqlite\n", "  kind: some_future_kind\n"),
        );
        assert!(matches!(
            Catalog::load(dir.path()),
            Err(CatalogError::Invalid { .. })
        ));
    }

    #[test]
    fn git_head_only_yields_commit_ids() {
        let dir = tempfile::tempdir().expect("tmp");
        let git = dir.path().join("repo/.git");
        let id = "0123456789abcdef0123456789abcdef01234567";
        write(dir.path(), "secret.txt", "secret content\n");
        write(&git, "HEAD", "ref: ../../secret.txt\n");
        assert_eq!(read_git_head(&git), None, "ref outside refs/");
        write(&git, "HEAD", "ref: refs/../../secret.txt\n");
        assert_eq!(read_git_head(&git), None);
        write(&git, "HEAD", "ref: refs/heads/main\n");
        write(&git, "refs/heads/main", "no commit\n");
        assert_eq!(read_git_head(&git), None);
        write(&git, "refs/heads/main", &format!("{id}\n"));
        assert_eq!(read_git_head(&git).as_deref(), Some(id));
        std::fs::remove_file(git.join("refs/heads/main")).expect("rm");
        write(
            &git,
            "packed-refs",
            &format!(
                "# pack-refs with: peeled\n{} refs/remotes/origin/refs/heads/main\n{id} refs/heads/main\n",
                "f".repeat(40)
            ),
        );
        assert_eq!(read_git_head(&git).as_deref(), Some(id));
        write(&git, "HEAD", &format!("{id}\n"));
        assert_eq!(read_git_head(&git).as_deref(), Some(id), "detached HEAD");
    }

    /// Git runs only in a repo of the current user whose own config starts no programs; a
    /// foreign or suspicious repo counts as without git (content hash as version).
    #[test]
    fn git_status_only_in_trusted_repos() {
        let dir = tempfile::tempdir().expect("tmp");
        write(
            dir.path(),
            "descriptions/android/com.example.chat/messages.yaml",
            SAMPLE,
        );
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(dir.path())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        if !git(&["init", "-q"]) {
            return; // no git on this machine
        }
        assert!(git(&["add", "-A"]) && git(&["commit", "-q", "-m", "x"]));
        let cat = Catalog::load(dir.path()).expect("load");
        let commit = cat.git_commit().expect("commit");
        assert_eq!(cat.git_status(&|_: &Path| true), GitDirty::Clean);
        assert_eq!(cat.git_dirty(), Some(false), "own repo");
        assert_eq!(cat.version(), commit);
        write(dir.path(), "new.txt", "x");
        assert_eq!(cat.git_status(&|_: &Path| true), GitDirty::Dirty);
        assert_eq!(cat.version(), format!("{commit}-dirty"));
        // Another user's repo: git is not started.
        let foreign = |p: &Path| !p.ends_with(".git");
        assert_eq!(cat.git_status(&foreign), GitDirty::Untrusted);
        // Own repo whose config defines a filter driver: not started either.
        let marker = dir.path().join("ran");
        let cfg = std::fs::read_to_string(dir.path().join(".git/config")).expect("config");
        write(
            dir.path(),
            ".git/config",
            &format!(
                "{cfg}[filter \"x\"]\n\tclean = touch {}\n",
                marker.display()
            ),
        );
        write(dir.path(), ".gitattributes", "* filter=x\n");
        assert_eq!(cat.git_status(&|_: &Path| true), GitDirty::Untrusted);
        assert_eq!(cat.git_dirty(), None);
        assert!(cat.version().starts_with("content:"));
        assert!(!marker.exists(), "filter driver of the repo was run");
    }

    #[test]
    fn git_config_with_programs_is_recognised() {
        assert!(!git_config_runs_programs(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.org/x.git\n[branch \"main\"]\n\tremote = origin\n"
        ));
        for bad in [
            "[filter \"lfs\"]\n\tprocess = x\n",
            "[ Filter \"a\" ]\nclean=x",
            "[core]\n\tfsmonitor = ./x\n",
            "[core]\n\tFSMonitor=true",
            "[include]\n\tpath = ../x\n",
            "[includeIf \"gitdir:/\"]\n\tpath = x\n",
            "[core]\n\thooksPath = h\n",
            "[core]\n\tsshCommand = x\n",
            "[diff \"a\"]\n\ttextconv = x\n",
        ] {
            assert!(git_config_runs_programs(bad), "{bad}");
        }
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let dir = tempfile::tempdir().expect("tmp");
        write(dir.path(), "descriptions/a.yaml", SAMPLE);
        write(dir.path(), "descriptions/b/c.yaml", SAMPLE);
        let err = Catalog::load(dir.path()).expect_err("duplicate id");
        let CatalogError::Invalid { issues, .. } = err else {
            panic!("{err}")
        };
        assert!(issues[0].message.contains("occurs twice"), "{issues:?}");
        let files = [
            dir.path().join("descriptions/a.yaml"),
            dir.path().join("descriptions/b/c.yaml"),
        ];
        assert!(Catalog::from_files(dir.path(), &files).is_err());
        assert!(Catalog::from_files(dir.path(), &files[..1]).is_ok());
    }

    #[test]
    fn variants_are_checked_on_load() {
        let dir = tempfile::tempdir().expect("tmp");
        let y = SAMPLE.replace(
            "  query: SELECT id, ts, sender, body FROM messages\n",
            "  variants:\n    - { name: v1, requires: { messages: [id] } }\n",
        );
        write(dir.path(), "descriptions/a.yaml", &y);
        let err = Catalog::load(dir.path()).expect_err("query missing");
        let CatalogError::Invalid { issues, .. } = err else {
            panic!("{err}")
        };
        assert!(
            issues.iter().any(|i| i.message.contains("query")),
            "{issues:?}"
        );
    }

    #[test]
    fn content_hash_covers_ksy_files() {
        let dir = tempfile::tempdir().expect("tmp");
        let y = SAMPLE.replace("kind: sqlite", "kind: binary").replace(
            "  query: SELECT id, ts, sender, body FROM messages\n",
            "  ksy: formats/x.ksy\n",
        );
        write(dir.path(), "descriptions/a.yaml", &y);
        write(
            dir.path(),
            "formats/x.ksy",
            "# license: MIT\nmeta: { id: x }\n",
        );
        let a = Catalog::load(dir.path()).expect("load").content_hash();
        assert_eq!(a, Catalog::load(dir.path()).expect("load").content_hash());
        write(
            dir.path(),
            "formats/x.ksy",
            "# license: MIT\nmeta: { id: y }\n",
        );
        let b = Catalog::load(dir.path()).expect("load").content_hash();
        assert_ne!(a, b, "changed .ksy changes the content hash");
        // Without .ksy the hash stays as before: only `id sha256`.
        let plain = dir.path().join("plain");
        write(&plain, "descriptions/a.yaml", SAMPLE);
        let c = Catalog::load(&plain).expect("load");
        let mut h = Sha256::new();
        h.update(format!(
            "{} {}\n",
            c.descriptions[0].desc.id, c.descriptions[0].sha256
        ));
        assert_eq!(c.content_hash(), hex(&h.finalize()));
    }

    #[test]
    fn decode_adds_a_raw_field_and_keeps_an_own_one() {
        let yaml = r#"
schema: 1
id: ios/x/y
version: 1
app: { package: x, versions: [] }
platform: ios
category: other
source: { kind: segb, path_glob: "a/*", decode: { payload: protobuf, extra: protobuf } }
fields:
  name: { from: payload.1, type: string }
  extra_raw: { from: extra.1, type: string }
fixtures: [f]
ground_truth: [t]
"#;
        let d = parse_yaml(yaml).expect("yaml");
        assert_eq!(
            d.fields.keys().collect::<Vec<_>>(),
            ["name", "extra_raw", "payload_raw"]
        );
        assert_eq!(d.fields["payload_raw"].from, "payload");
        assert_eq!(d.fields["payload_raw"].ty, FieldType::Json);
        assert_eq!(d.fields["extra_raw"].ty, FieldType::String);
    }

    #[test]
    fn parses_sample() {
        let d = parse_yaml(SAMPLE).expect("valid");
        assert_eq!(d.view_name(), "android.com_example_chat.messages");
        assert_eq!(d.primary_time_field(), Some("timestamp"));
        assert_eq!(d.status(), Status::Tested);
    }

    #[test]
    fn schema_rejects_datetime_without_format() {
        let bad = SAMPLE.replace("format: unix_ms, ", "");
        let issues = parse_yaml(&bad).expect_err("invalid");
        assert!(
            issues.iter().any(|i| i.at.contains("timestamp")),
            "{issues:?}"
        );
    }

    #[test]
    fn schema_rejects_unknown_keys_and_kinds() {
        assert!(parse_yaml(&SAMPLE.replace("kind: sqlite", "kind: shell")).is_err());
        assert!(parse_yaml(&format!("{SAMPLE}\nscript: rm -rf /\n")).is_err());
    }

    #[test]
    fn static_checks_find_problems() {
        let dir = tempfile::tempdir().expect("tmp");
        let bad = SAMPLE
            .replace(
                "SELECT id, ts, sender, body FROM messages",
                "SELECT 1; DELETE FROM messages",
            )
            .replace("timeline: [timestamp]", "timeline: [body]");
        let desc = parse_yaml(&bad).expect("schema ok");
        let l = Loaded {
            desc,
            yaml: bad.clone(),
            sha256: sha256_hex(bad.as_bytes()),
            file: dir.path().join("x.yaml"),
        };
        let ctx = CheckContext {
            catalog_root: dir.path(),
            enforce_path: true,
            third_party_licenses: None,
        };
        let issues = static_checks(&l, &ctx);
        let text: Vec<String> = issues.iter().map(ToString::to_string).collect();
        assert!(text.iter().any(|t| t.contains("source.query")), "{text:?}");
        assert!(
            text.iter().any(|t| t.contains("views.timeline")),
            "{text:?}"
        );
        assert!(text.iter().any(|t| t.contains("file missing")), "{text:?}");
        assert!(text.iter().any(|t| t.contains("file path")), "{text:?}");
    }
}
