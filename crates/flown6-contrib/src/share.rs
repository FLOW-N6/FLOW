//! Verification packages (section 9, rule 4): `flowN6 share --staging <dir> --level 1|2`.
//!
//! Only the source files touched by the staged description files go into the package.
//! Level 1: redacted copy ([`flown6_engine::synth::Mode::Redact`]) – structure stays, contents
//! replaced, blobs set to zero bytes; the PII gate runs over the whole package. Level 2: unredacted,
//! only after the test-device declaration and a second, separate confirmation. Both opt-in; without
//! a choice (Enter) nothing is shared. Stored in `staging/verification/<package>/<version>/` (Git
//! LFS in the repo).

use crate::prompt::{Prompter, confirm};
use crate::staging::{Staging, walk};
use crate::{ContribError, Result};
use flown6_catalog::truth::{TruthEntry, load_truth, write_truth};
use flown6_engine::redact::REDACTOR_VERSION;
use flown6_engine::synth::{Mode, SynthOptions, synthesize_file};
use flown6_image::ImageSource;
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_SIZE: u64 = 100 << 20;
pub const PUBLIC_SENTENCE: &str =
    "These files become part of the public repo. This cannot be undone.";
pub const CHOICE_LINE: &str = "[1] share redacted [2] share raw (test device) [n] do not share";
pub const DECLARATION: &str = "I confirm: the data comes from a pure test device without third-party data (fake accounts, no real contacts).";

#[derive(Debug, Clone, Serialize)]
pub struct PackageFile {
    /// Path on the device (= path in the package).
    pub path: String,
    pub size: u64,
    pub sha256: String,
    /// Up to five sample rows (level 1: redacted; level 2: real – never sent to a model).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Manifest {
    pub manifest_version: u32,
    pub level: u8,
    pub raw: bool,
    pub package: String,
    pub app_version: String,
    pub descriptions: Vec<String>,
    pub files: Vec<ManifestFile>,
    pub redactor_version: Option<&'static str>,
    pub engine_version: &'static str,
    pub declaration: Option<String>,
    pub truth: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// A fully built package not yet stored (in `staging/private/tmp`).
pub struct Built {
    pub level: u8,
    pub package: String,
    pub app_version: String,
    pub files: Vec<PackageFile>,
    pub total_size: u64,
    pub dir: PathBuf,
    pub truth_entries: usize,
    _tmp: tempfile::TempDir,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShareResult {
    pub shared: bool,
    pub level: Option<u8>,
    pub package: String,
    pub app_version: String,
    pub dir: Option<String>,
    pub files: Vec<PackageFile>,
    pub total_size: u64,
}

/// Source files (paths in the image) matched by the staged description files.
pub fn touched_files(
    st: &Staging,
    image: &dyn ImageSource,
    raw: bool,
) -> Result<(Vec<String>, String, String, Vec<String>)> {
    let mut files = std::collections::BTreeSet::new();
    let mut package = None;
    let mut version = None;
    let mut ids = Vec::new();
    for f in st.descriptions() {
        let loaded = flown6_catalog::load_file(&f)
            .map_err(|e| ContribError::Input(format!("{}: {e}", f.display())))?;
        let d = &loaded.desc;
        ids.push(d.id.clone());
        package.get_or_insert_with(|| d.app.package.clone());
        if version.is_none() {
            version = d.app.versions.last().cloned();
        }
        let matched = flown6_engine::runner::matched_files(&loaded, image.entries())
            .map_err(|e| ContribError::Input(e.to_string()))?;
        for e in matched {
            files.insert(e.path.clone());
            if raw && d.source.kind == flown6_catalog::SourceKind::Sqlite {
                for s in ["-wal", "-journal"] {
                    let side = format!("{}{s}", e.path);
                    if image.entry(&side).is_some() {
                        files.insert(side);
                    }
                }
            }
            if d.source.kind == flown6_catalog::SourceKind::Leveldb {
                let dir = flown6_engine::extract::leveldb::parent_dir(&e.path);
                for x in image.entries().iter().filter(|x| {
                    x.path
                        .strip_prefix(&format!("{dir}/"))
                        .is_some_and(|n| !n.contains('/') && n != "LOCK")
                }) {
                    files.insert(x.path.clone());
                }
            }
        }
    }
    let session = st.session();
    let package = package.or(session.package).ok_or_else(|| {
        ContribError::Input("no description files in staging/descriptions".into())
    })?;
    let version = session
        .app_version
        .or(version)
        .unwrap_or_else(|| "unknown".into());
    crate::staging::check_segment("package", &package)?;
    crate::staging::check_segment("app_version", &version)?;
    if files.is_empty() {
        return Err(ContribError::Input(
            "the staged description files match no file in the image".into(),
        ));
    }
    Ok((files.into_iter().collect(), package, version, ids))
}

/// Copies a file from the image block by block (never fully in memory).
fn copy_image_file(image: &dyn ImageSource, path: &str, out: &Path) -> Result<()> {
    let mut f = image.open(path)?;
    let mut w = std::io::BufWriter::new(std::fs::File::create(out)?);
    std::io::copy(&mut f, &mut w)?;
    w.flush()?;
    Ok(())
}

/// Gets redacted and therefore only has its size after writing; everything else has the size of
/// the source (level 2 raw, media as zero bytes of the same length).
fn is_synthesized(ty: &str) -> bool {
    matches!(ty, "sqlite" | "json" | "plist" | "xml" | "segb" | "leveldb")
}

fn too_big(total: u64, max_size: u64, list: impl Iterator<Item = (String, u64)>) -> ContribError {
    let list: Vec<String> = list.map(|(p, n)| format!("{p} ({n} bytes)")).collect();
    ContribError::Input(format!(
        "Package is {total} bytes, limit {max_size}. Which files or tables can be left out?\n  {}",
        list.join("\n  ")
    ))
}

/// Merges the rewrites of several files: a field counts as rewritten as soon as one file has
/// changed it.
fn merge_truth(original: &[TruthEntry], rewrites: &[Vec<TruthEntry>]) -> Vec<TruthEntry> {
    let mut out = original.to_vec();
    for rw in rewrites {
        for (o, (orig, new)) in out.iter_mut().zip(original.iter().zip(rw)) {
            for (k, v) in &new.matcher {
                if orig.matcher.get(k) != Some(v) {
                    o.matcher.insert(k.clone(), v.clone());
                }
            }
            for (k, v) in &new.expect {
                if orig.expect.get(k) != Some(v) {
                    o.expect.insert(k.clone(), v.clone());
                }
            }
        }
    }
    out
}

/// Builds the package in a temp directory under `staging/private/tmp`.
pub fn build(
    st: &Staging,
    image: &dyn ImageSource,
    level: u8,
    max_size: u64,
    declaration: Option<&str>,
) -> Result<Built> {
    if level != 1 && level != 2 {
        return Err(ContribError::Input("--level must be 1 or 2".into()));
    }
    let raw = level == 2;
    if raw && declaration.is_none() {
        return Err(ContribError::Input(
            "Level 2 only with the test-device declaration".into(),
        ));
    }
    let (paths, package, app_version, ids) = touched_files(st, image, raw)?;
    let tmp = st.tempdir()?;
    let dir = tmp.path().join(&package).join(&app_version);
    std::fs::create_dir_all(&dir)?;
    let truth: Vec<TruthEntry> = if st.private_truth().is_file() {
        load_truth(&st.private_truth()).map_err(|e| ContribError::Input(e.to_string()))?
    } else {
        Vec::new()
    };
    // Determine file types once; check files of known size against the limit before writing
    // (level 2 and media) so nothing large is copied first and then discarded.
    let types: Vec<&str> = paths
        .iter()
        .map(|p| {
            if raw {
                "raw"
            } else {
                flown6_engine::inspect::file_type(image, p)
            }
        })
        .collect();
    let known: Vec<(String, u64)> = paths
        .iter()
        .zip(&types)
        .filter(|(_, ty)| !is_synthesized(ty))
        .map(|(p, _)| (p.clone(), image.entry(p).map_or(0, |e| e.size)))
        .collect();
    let known_total: u64 = known.iter().map(|(_, n)| n).sum();
    if known_total > max_size {
        return Err(too_big(known_total, max_size, known.into_iter()));
    }
    let mut rewrites = Vec::new();
    let opts = SynthOptions {
        mode: Mode::Redact,
        ..SynthOptions::default()
    };
    for (p, &ty) in paths.iter().zip(&types) {
        let norm = flown6_image::normalize_path(p)
            .ok_or_else(|| ContribError::Input(format!("invalid path {p}")))?;
        // Windows: a segment `C:` from the image would replace the target when joined.
        if cfg!(windows) && norm.contains(':') {
            return Err(ContribError::Input(format!("invalid path {p}")));
        }
        let out = dir.join(&norm);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if raw {
            copy_image_file(image, p, &out)?;
            continue;
        }
        match ty {
            "sqlite" | "json" | "plist" | "xml" | "segb" => {
                let (_, rw) = synthesize_file(image, p, &out, Some(&truth), &opts)?;
                rewrites.extend(rw);
            }
            "leveldb" => {
                // A LevelDB directory is redacted once as a whole (via CURRENT).
                if p.ends_with("/CURRENT") {
                    let ldb_dir = out.parent().map(Path::to_path_buf).unwrap_or_default();
                    let tmp_ldb = tmp.path().join("ldb-tmp");
                    let _ = std::fs::remove_dir_all(&tmp_ldb);
                    let (_, rw) = synthesize_file(image, p, &tmp_ldb, Some(&truth), &opts)?;
                    rewrites.extend(rw);
                    for f in walk(&tmp_ldb) {
                        if let Some(name) = f.file_name() {
                            std::fs::copy(&f, ldb_dir.join(name))?;
                        }
                    }
                    let _ = std::fs::remove_dir_all(&tmp_ldb);
                }
            }
            // Media and unknown formats: zero bytes of the same length (like blobs).
            _ => {
                let size = image.entry(p).map_or(0, |e| e.size);
                if !out.exists() {
                    std::fs::File::create(&out)?.set_len(size)?;
                }
            }
        }
    }
    let truth_out = if raw {
        truth.clone()
    } else {
        merge_truth(&truth, &rewrites)
    };
    let truth_entries = truth_out.len();
    if !truth_out.is_empty() {
        std::fs::write(dir.join("truth.jsonl"), write_truth(&truth_out))?;
    }
    let mut files = Vec::new();
    let mut total = 0u64;
    for f in walk(&dir) {
        let rel = f
            .strip_prefix(&dir)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if rel == "truth.jsonl" || rel == "manifest.json" {
            continue;
        }
        let size = std::fs::metadata(&f)?.len();
        total += size;
        files.push(PackageFile {
            path: rel,
            size,
            sha256: String::new(),
            samples: None,
        });
    }
    // Redacted files are only known now; only a package that fits gets hashed.
    if total > max_size {
        return Err(too_big(
            total,
            max_size,
            files.iter().map(|f| (f.path.clone(), f.size)),
        ));
    }
    let only_sha = flown6_image::HashAlgos {
        md5: false,
        sha1: false,
    };
    for f in &mut files {
        let mut r = std::fs::File::open(dir.join(&f.path))?;
        f.sha256 = flown6_image::hash_reader_with(&mut r, only_sha, Some(f.size))?.sha256;
    }
    // PII gate over level 1 too.
    if !raw {
        let mut hits = Vec::new();
        for f in walk(&dir) {
            hits.extend(flown6_engine::validate::pii_scan_file(
                &f,
                &f.strip_prefix(&dir).unwrap_or(&f).display().to_string(),
            ));
        }
        if !hits.is_empty() {
            let lines: Vec<String> = hits
                .iter()
                .take(20)
                .map(|h| format!("{} in {}", h.kind, h.location))
                .collect();
            return Err(ContribError::Validation(format!(
                "PII gate triggered in the redacted package:\n  {}",
                lines.join("\n  ")
            )));
        }
    }
    // Sample rows from the built package (so level 1 is already redacted).
    let pkg_image = flown6_image::open_image(&dir)?;
    for f in &mut files {
        if let Ok(s) = flown6_engine::sample::sample_file(pkg_image.as_ref(), &f.path, 5, false) {
            f.samples = serde_json::to_value(&s).ok();
        }
    }
    let manifest = Manifest {
        manifest_version: 1,
        level,
        raw,
        package: package.clone(),
        app_version: app_version.clone(),
        descriptions: ids,
        files: files
            .iter()
            .map(|f| ManifestFile {
                path: f.path.clone(),
                size: f.size,
                sha256: f.sha256.clone(),
            })
            .collect(),
        redactor_version: (!raw).then_some(REDACTOR_VERSION),
        engine_version: flown6_engine::ENGINE_VERSION,
        declaration: declaration.map(str::to_string),
        truth: (truth_entries > 0).then(|| "truth.jsonl".to_string()),
    };
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest)
            .map_err(|e| ContribError::Internal(e.to_string()))?,
    )?;
    Ok(Built {
        level,
        package,
        app_version,
        files,
        total_size: total,
        dir,
        truth_entries,
        _tmp: tmp,
    })
}

/// Preview without storing (agent tool `flown6_share_package`): level 2 without sample rows.
pub fn preview(
    st: &Staging,
    image: &dyn ImageSource,
    level: u8,
    max_size: u64,
) -> Result<ShareResult> {
    let built = build(st, image, 1, max_size, None)?;
    let mut files = built.files.clone();
    if level == 2 {
        for f in &mut files {
            f.samples = None;
        }
    }
    Ok(ShareResult {
        shared: false,
        level: Some(level),
        package: built.package,
        app_version: built.app_version,
        dir: None,
        files,
        total_size: built.total_size,
    })
}

fn show(p: &mut dyn Prompter, b: &Built) {
    p.say(&format!(
        "Verification package level {} for {} {}:",
        b.level, b.package, b.app_version
    ));
    for f in &b.files {
        p.say(&format!("  {:>12} bytes  {}", f.size, f.path));
        if let Some(s) = &f.samples {
            for t in s
                .get("tables")
                .and_then(|t| t.as_array())
                .into_iter()
                .flatten()
            {
                let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("");
                for row in t
                    .get("rows")
                    .and_then(|r| r.as_array())
                    .into_iter()
                    .flatten()
                    .take(5)
                {
                    p.say(&format!("      {name}: {row}"));
                }
            }
            if let Some(tree) = s.get("tree") {
                let text = tree.to_string();
                p.say(&format!(
                    "      {}",
                    text.chars().take(400).collect::<String>()
                ));
            }
        }
    }
    p.say(&format!(
        "Total: {} bytes, {} ground-truth rows",
        b.total_size, b.truth_entries
    ));
}

fn place(st: &Staging, b: &Built) -> Result<PathBuf> {
    let target = st
        .root
        .join("verification")
        .join(&b.package)
        .join(&b.app_version);
    if target.exists() {
        std::fs::remove_dir_all(&target)?;
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&b.dir, &target)?;
    Ok(target)
}

/// Interactive flow: show content, sentence, choice without preselection; Enter = do not share.
pub fn share_interactive(
    st: &Staging,
    image: &dyn ImageSource,
    level: u8,
    max_size: u64,
    p: &mut dyn Prompter,
) -> Result<ShareResult> {
    let preview = build(st, image, 1, max_size, None)?;
    let mut shown = preview;
    if level == 2 {
        // Show real rows only after the declaration.
        p.say(DECLARATION);
        if !confirm(p, "Is that correct?")? {
            return Err(ContribError::Abort(
                "Level 2 is not possible without the test-device declaration".into(),
            ));
        }
        shown = build(st, image, 2, max_size, Some(DECLARATION))?;
    }
    show(p, &shown);
    p.say(PUBLIC_SENTENCE);
    p.say(CHOICE_LINE);
    let choice = p.line("Choice: ")?;
    let not_shared = |b: &Built| ShareResult {
        shared: false,
        level: None,
        package: b.package.clone(),
        app_version: b.app_version.clone(),
        dir: None,
        files: Vec::new(),
        total_size: 0,
    };
    let built = match choice.trim() {
        "1" => {
            if shown.level == 1 {
                shown
            } else {
                build(st, image, 1, max_size, None)?
            }
        }
        "2" => {
            if shown.level != 2 {
                p.say(DECLARATION);
                if !confirm(p, "Is that correct?")? {
                    return Ok(not_shared(&shown));
                }
            }
            // Second, separate confirmation.
            if !confirm(
                p,
                "The files go unredacted into the public repo. Really share raw?",
            )? {
                return Ok(not_shared(&shown));
            }
            if shown.level == 2 {
                shown
            } else {
                build(st, image, 2, max_size, Some(DECLARATION))?
            }
        }
        _ => return Ok(not_shared(&shown)),
    };
    let dir = place(st, &built)?;
    Ok(ShareResult {
        shared: true,
        level: Some(built.level),
        package: built.package.clone(),
        app_version: built.app_version.clone(),
        dir: Some(dir.display().to_string()),
        files: built
            .files
            .iter()
            .map(|f| PackageFile {
                samples: None,
                ..f.clone()
            })
            .collect(),
        total_size: built.total_size,
    })
}
