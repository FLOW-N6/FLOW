//! Installed models in the models folder (ADR 0071):
//!
//! ```text
//! <models>/<id>/flow-model.json   manifest: catalog entry, files with size and SHA-256
//! <models>/<id>/<files>           as on the model host
//! <models>/<id>/.partial/         downloads in progress (resumed)
//! ```
//!
//! A model counts as installed only with a complete manifest. The **model hash** (SHA-256 over the
//! sorted lines `name:sha256`) identifies exactly these files and is recorded with every result.
//!
//! Packages (`.flowmodel`, an uncompressed ZIP of the folder) carry models to machines without
//! internet; on import every file is checked against the manifest.

use crate::catalog::{self, Engine, Task};
use crate::{AiError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const MANIFEST: &str = "flow-model.json";
const PARTIAL: &str = ".partial";
pub const PACKAGE_EXT: &str = "flowmodel";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format: String,
    pub id: String,
    pub task: String,
    pub engine: String,
    pub title: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub license: String,
    pub files: Vec<ModelFile>,
    /// `catalog` (downloaded) or `import` (package or own folder).
    pub origin: String,
    pub installed_ms: i64,
}

impl Manifest {
    /// SHA-256 over the sorted lines `name:sha256\n`.
    pub fn model_sha256(&self) -> String {
        let mut lines: Vec<String> = self
            .files
            .iter()
            .map(|f| format!("{}:{}\n", f.name, f.sha256))
            .collect();
        lines.sort();
        crate::sha256_hex(lines.concat().as_bytes())
    }

    pub fn engine(&self) -> Option<Engine> {
        match self.engine.as_str() {
            "whisper" => Some(Engine::Whisper),
            "whispercpp" => Some(Engine::WhisperCpp),
            "t5" => Some(Engine::T5),
            _ => None,
        }
    }

    pub fn task(&self) -> Option<Task> {
        match self.task.as_str() {
            "transcribe" => Some(Task::Transcribe),
            "translate" => Some(Task::Translate),
            _ => None,
        }
    }
}

const FORMAT: &str = "flown6-model/1";

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !id.starts_with('.')
}

fn valid_file_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 200
        && !n.starts_with('.')
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn model_dir(models: &Path, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        return Err(AiError::Input(format!("invalid model name: {id}")));
    }
    Ok(models.join(id))
}

pub fn read_manifest(dir: &Path) -> Option<Manifest> {
    let m: Manifest = serde_json::from_slice(&std::fs::read(dir.join(MANIFEST)).ok()?).ok()?;
    (m.format == FORMAT && m.files.iter().all(|f| valid_file_name(&f.name))).then_some(m)
}

/// Installed model by id.
pub fn installed(models: &Path, id: &str) -> Option<(PathBuf, Manifest)> {
    let dir = model_dir(models, id).ok()?;
    let m = read_manifest(&dir)?;
    Some((dir, m))
}

/// All installed models.
pub fn list(models: &Path) -> Vec<Manifest> {
    let mut v: Vec<Manifest> = std::fs::read_dir(models)
        .map(|rd| {
            rd.flatten()
                // `.import-…`: leftovers of an interrupted import.
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().is_dir())
                .filter_map(|e| read_manifest(&e.path()))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

/// Bytes already downloaded of a model in progress.
pub fn partial_bytes(models: &Path, id: &str) -> u64 {
    model_dir(models, id)
        .ok()
        .and_then(|d| std::fs::read_dir(d.join(PARTIAL)).ok())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

pub fn delete(models: &Path, id: &str) -> Result<()> {
    let dir = model_dir(models, id)?;
    if !dir.exists() {
        return Ok(());
    }
    // Only a model (or a download of one): the models folder is a setting and may be a folder
    // that holds other things too; `id` must never remove one of those.
    if !(dir.join(MANIFEST).is_file() || dir.join(PARTIAL).is_dir()) {
        return Err(AiError::Input(format!("not a model folder: {id}")));
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

fn file_sha256(p: &Path) -> Result<(u64, String)> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((n, flown6_catalog::hex(&h.finalize())))
}

/// Checks every file of an installed model against its manifest (size and SHA-256).
pub fn verify(dir: &Path, m: &Manifest) -> Result<()> {
    for f in &m.files {
        let p = dir.join(&f.name);
        let (size, sha) =
            file_sha256(&p).map_err(|e| AiError::Model(format!("{}: {e}", f.name)))?;
        if size != f.size || sha != f.sha256 {
            return Err(AiError::Model(format!(
                "{} does not match the manifest (damaged or changed)",
                f.name
            )));
        }
    }
    Ok(())
}

/// Progress of a download: file, bytes of the model so far, total size.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub file: String,
    pub done: u64,
    pub total: u64,
}

fn source_base(source: &str) -> String {
    let s = source.trim().trim_end_matches('/');
    if s.is_empty() {
        crate::settings::DEFAULT_MODEL_SOURCE.to_string()
    } else {
        s.to_string()
    }
}

/// Git blob id of a file: SHA-1 over `blob <size>\0` followed by the content.
fn file_git_blob(p: &Path) -> Result<String> {
    use sha1::{Digest, Sha1};
    let mut f = std::fs::File::open(p)?;
    let len = f.metadata()?.len();
    let mut h = Sha1::new();
    h.update(format!("blob {len}\0").as_bytes());
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
    }
    Ok(flown6_catalog::hex(&h.finalize()))
}

/// Checks a downloaded file against its pin in the catalog (size and digest). Returns size and
/// SHA-256 for the manifest.
fn check_pinned(p: &Path, f: &catalog::CatalogFile) -> Result<(u64, String)> {
    let (size, sha) = file_sha256(p)?;
    if size != f.size {
        return Err(AiError::Model(format!(
            "{}: size {size} instead of {} (pinned in the catalog); the download was discarded",
            f.name, f.size
        )));
    }
    let (got, expected) = match f.digest {
        catalog::FileDigest::Sha256(d) => (sha.clone(), d),
        catalog::FileDigest::GitBlob(d) => (file_git_blob(p)?, d),
    };
    if got != expected {
        return Err(AiError::Model(format!(
            "{}: digest {got} instead of {expected} (pinned in the catalog); the download was discarded",
            f.name
        )));
    }
    Ok((size, sha))
}

/// Downloads a catalog model (resumes an interrupted download). Every file is fetched from the
/// pinned commit and checked against the size and digest pinned in the catalog (not against what
/// the host reports); a mismatch discards the file. The manifest is written last.
pub fn download(
    models: &Path,
    id: &str,
    source: &str,
    progress: &mut (dyn FnMut(&Progress) + Send),
    cancel: &AtomicBool,
) -> Result<Manifest> {
    let m = catalog::get(id).ok_or_else(|| AiError::Input(format!("unknown model: {id}")))?;
    let dir = model_dir(models, id)?;
    let partial = dir.join(PARTIAL);
    std::fs::create_dir_all(&partial)?;
    let rt = crate::runtime()?;
    let total: u64 = m.files.iter().map(|f| f.size).sum();
    let mut files = vec![];
    let mut before = 0u64;
    for pin in m.files {
        if cancel.load(Ordering::Relaxed) {
            return Err(AiError::Cancelled);
        }
        let f = &pin.name;
        let tmp = partial.join(f);
        let done_path = dir.join(f);
        // Already complete from an earlier attempt.
        if std::fs::metadata(&done_path).is_ok_and(|x| x.len() == pin.size)
            && let Ok((size, sha)) = check_pinned(&done_path, pin)
        {
            files.push(ModelFile {
                name: f.to_string(),
                size,
                sha256: sha,
            });
            before += size;
            continue;
        }
        let url = format!(
            "{}/{}/resolve/{}/{}",
            source_base(source),
            m.repo,
            m.revision,
            f
        );
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&tmp)?;
        // A leftover larger than the pinned file can never become it: start over.
        if file.metadata()?.len() > pin.size {
            file.set_len(0)?;
        }
        let base = before;
        let name = f.to_string();
        let mut last = std::time::Instant::now();
        let mut cb = |done: u64, _t: Option<u64>| {
            if last.elapsed() >= Duration::from_millis(300) {
                last = std::time::Instant::now();
                progress(&Progress {
                    file: name.clone(),
                    done: base + done,
                    total,
                });
            }
        };
        let mut attempt = 0;
        loop {
            // Resume after what is already on disk (earlier attempt or interrupted run).
            let have = file.metadata()?.len();
            match rt.block_on(flown6_net::download::download_to(
                &url,
                &mut file,
                have,
                &mut cb,
                cancel,
                Duration::from_secs(60),
            )) {
                Ok(_) => break,
                Err(_) if cancel.load(Ordering::Relaxed) => return Err(AiError::Cancelled),
                Err(e) if attempt < 3 => {
                    attempt += 1;
                    flown6_log::report_any!(e);
                    flown6_log::warn!(
                        crate::diag::codes::MODEL_DOWNLOAD_RETRY,
                        attempt = flown6_log::tech(attempt)
                    );
                    std::thread::sleep(Duration::from_secs(2 * attempt));
                }
                Err(e) => return Err(e.into()),
            }
        }
        drop(file);
        let (size, sha) = match check_pinned(&tmp, pin) {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        std::fs::rename(&tmp, &done_path)?;
        before += size;
        progress(&Progress {
            file: f.to_string(),
            done: before,
            total,
        });
        files.push(ModelFile {
            name: f.to_string(),
            size,
            sha256: sha,
        });
    }
    let man = Manifest {
        format: FORMAT.into(),
        id: m.id.into(),
        task: serde_json::to_value(m.task)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
        engine: serde_json::to_value(m.engine)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
        title: m.title.into(),
        repo: m.repo.into(),
        revision: m.revision.into(),
        license: m.license.into(),
        files,
        origin: "catalog".into(),
        installed_ms: crate::now_ms(),
    };
    write_manifest(&dir, &man)?;
    let _ = std::fs::remove_dir_all(&partial);
    Ok(man)
}

fn write_manifest(dir: &Path, m: &Manifest) -> Result<()> {
    let tmp = dir.join(format!("{MANIFEST}.tmp"));
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(m).map_err(|e| AiError::Model(e.to_string()))?,
    )?;
    std::fs::rename(tmp, dir.join(MANIFEST))?;
    Ok(())
}

/// Writes an installed model as a package (uncompressed ZIP: manifest + files).
pub fn export(models: &Path, id: &str, dest: &Path) -> Result<u64> {
    let (dir, m) = installed(models, id)
        .ok_or_else(|| AiError::Input(format!("model not installed: {id}")))?;
    let tmp = dest.with_extension("partial");
    let f = std::fs::File::create(&tmp)?;
    let mut z = zip::ZipWriter::new(std::io::BufWriter::new(f));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);
    let mut names = vec![MANIFEST.to_string()];
    names.extend(m.files.iter().map(|f| f.name.clone()));
    for n in names {
        z.start_file(format!("{id}/{n}"), opts)
            .map_err(|e| AiError::Io(std::io::Error::other(e)))?;
        let mut src = std::fs::File::open(dir.join(&n))?;
        std::io::copy(&mut src, &mut z)?;
    }
    let mut w = z
        .finish()
        .map_err(|e| AiError::Io(std::io::Error::other(e)))?;
    w.flush()?;
    drop(w);
    std::fs::rename(&tmp, dest)?;
    Ok(std::fs::metadata(dest)?.len())
}

/// Imports a package (`.flowmodel`) or a folder with `flow-model.json`. Files are checked against
/// the manifest before the model counts as installed. Returns the manifest.
pub fn import(models: &Path, src: &Path) -> Result<Manifest> {
    if src.is_dir() {
        let m = read_manifest(src).ok_or_else(|| {
            AiError::Input(format!("{MANIFEST} missing or invalid in this folder"))
        })?;
        verify(src, &m)?;
        let dir = model_dir(models, &m.id)?;
        // The folder of the installed model itself: nothing to copy.
        if let (Ok(a), Ok(b)) = (std::fs::canonicalize(src), std::fs::canonicalize(&dir))
            && a == b
        {
            return Ok(m);
        }
        let staging = models.join(format!(".import-{}", m.id));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)?;
        let copied = m
            .files
            .iter()
            .map(|f| f.name.as_str())
            .chain([MANIFEST])
            .try_for_each(|f| std::fs::copy(src.join(f), staging.join(f)).map(|_| ()))
            .map_err(AiError::Io)
            .and_then(|()| verify(&staging, &m))
            .and_then(|()| replace_model(&staging, &dir));
        if copied.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        return copied.map(|()| m);
    }
    let f = std::fs::File::open(src)?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f))
        .map_err(|e| AiError::Input(format!("not a model package: {e}")))?;
    let man_name = (0..z.len())
        .filter_map(|i| {
            z.name_for_index(i)
                .and_then(|r| r.ok())
                .map(|n| n.to_string())
        })
        .find(|n| n.ends_with(&format!("/{MANIFEST}")))
        .ok_or_else(|| AiError::Input(format!("{MANIFEST} missing in the package")))?;
    let prefix = man_name.trim_end_matches(MANIFEST).to_string();
    let mut man_bytes = vec![];
    z.by_name(&man_name)
        .map_err(|e| AiError::Input(e.to_string()))?
        .read_to_end(&mut man_bytes)?;
    let m: Manifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| AiError::Input(format!("{MANIFEST}: {e}")))?;
    if m.format != FORMAT || !m.files.iter().all(|f| valid_file_name(&f.name)) {
        return Err(AiError::Input(format!("{MANIFEST}: unknown format")));
    }
    let dir = model_dir(models, &m.id)?;
    let staging = models.join(format!(".import-{}", m.id));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    for f in &m.files {
        let mut e = z
            .by_name(&format!("{prefix}{}", f.name))
            .map_err(|_| AiError::Input(format!("{} missing in the package", f.name)))?;
        let mut out = std::fs::File::create(staging.join(&f.name))?;
        std::io::copy(&mut e, &mut out)?;
    }
    if let Err(e) = verify(&staging, &m) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let mut m = m;
    m.origin = "import".into();
    write_manifest(&staging, &m)?;
    replace_model(&staging, &dir)?;
    Ok(m)
}

/// Puts the finished folder `staging` in place of the model folder `dir`. The installed model
/// is only removed once the new one is there.
fn replace_model(staging: &Path, dir: &Path) -> Result<()> {
    if !dir.exists() {
        std::fs::rename(staging, dir)?;
        return Ok(());
    }
    let mut old = staging.as_os_str().to_os_string();
    old.push("-old");
    let old = PathBuf::from(old);
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(dir, &old)?;
    if let Err(e) = std::fs::rename(staging, dir) {
        std::fs::rename(&old, dir)?;
        return Err(e.into());
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Registers an own folder (`config.json`, `tokenizer.json`, weights; for whisper.cpp one `.bin`
/// file) as a model of the given engine; the files are hashed and a manifest is written into a copy in the models folder.
pub fn import_own(models: &Path, src: &Path, id: &str, engine: Engine) -> Result<Manifest> {
    let names: Vec<String> = std::fs::read_dir(src)?
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| valid_file_name(n))
        .collect();
    let weights: Vec<String> = if engine == Engine::WhisperCpp {
        // whisper.cpp: exactly one GGML model file (`ggml-*.bin`).
        let bins: Vec<String> = names.into_iter().filter(|n| n.ends_with(".bin")).collect();
        if bins.len() != 1 {
            return Err(AiError::Input(
                "the folder must contain exactly one whisper.cpp model file (.bin)".into(),
            ));
        }
        bins
    } else {
        let weights: Vec<String> = names
            .into_iter()
            .filter(|n| {
                n.ends_with(".safetensors")
                    || n.ends_with(".gguf")
                    || n == "config.json"
                    || n == "tokenizer.json"
            })
            .collect();
        for need in ["config.json", "tokenizer.json"] {
            if !weights.iter().any(|n| n == need) {
                return Err(AiError::Input(format!("{need} missing in the folder")));
            }
        }
        if !weights
            .iter()
            .any(|n| n.ends_with(".safetensors") || n.ends_with(".gguf"))
        {
            return Err(AiError::Input(
                "no weights (.safetensors or .gguf) in the folder".into(),
            ));
        }
        weights
    };
    let dir = model_dir(models, id)?;
    std::fs::create_dir_all(&dir)?;
    let mut files = vec![];
    for n in &weights {
        std::fs::copy(src.join(n), dir.join(n))?;
        let (size, sha256) = file_sha256(&dir.join(n))?;
        files.push(ModelFile {
            name: n.clone(),
            size,
            sha256,
        });
    }
    let (task, engine_s) = match engine {
        Engine::Whisper => ("transcribe", "whisper"),
        Engine::WhisperCpp => ("transcribe", "whispercpp"),
        Engine::T5 => ("translate", "t5"),
    };
    let m = Manifest {
        format: FORMAT.into(),
        id: id.into(),
        task: task.into(),
        engine: engine_s.into(),
        title: id.into(),
        repo: String::new(),
        revision: String::new(),
        license: String::new(),
        files,
        origin: "import".into(),
        installed_ms: crate::now_ms(),
    };
    write_manifest(&dir, &m)?;
    Ok(m)
}

/// Catalog with the install state per model, for the UI.
pub fn catalog_json(models: Option<&Path>) -> J {
    let installed: Vec<Manifest> = models.map(list).unwrap_or_default();
    let mut items: Vec<J> = catalog::MODELS
        .iter()
        .map(|c| {
            let mut v = serde_json::to_value(c).unwrap_or(J::Null);
            let inst = installed.iter().find(|m| m.id == c.id);
            v["installed"] = J::Bool(inst.is_some());
            v["modelSha256"] = inst.map(|m| J::String(m.model_sha256())).unwrap_or(J::Null);
            v["partialBytes"] = J::from(models.map(|d| partial_bytes(d, c.id)).unwrap_or(0));
            v
        })
        .collect();
    // Imported models that are not in the catalog.
    for m in installed.iter().filter(|m| catalog::get(&m.id).is_none()) {
        items.push(serde_json::json!({
            "id": m.id, "task": m.task, "engine": m.engine, "title": m.title,
            "license": m.license, "installed": true, "imported": true,
            "modelSha256": m.model_sha256(),
            "sizeMb": m.files.iter().map(|f| f.size).sum::<u64>() / (1 << 20),
        }));
    }
    J::Array(items)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn pinned_files_are_checked_by_size_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, b"hello\n").unwrap();
        // `git hash-object` of "hello\n" and its SHA-256.
        let blob = "ce013625030ba8dba906f756967f9e9ca394464a";
        let sha = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
        assert_eq!(file_git_blob(&p).unwrap(), blob);
        let pin = |size, digest| catalog::CatalogFile {
            name: "f",
            size,
            digest,
        };
        let ok = check_pinned(&p, &pin(6, catalog::FileDigest::GitBlob(blob))).unwrap();
        assert_eq!(ok, (6, sha.to_string()));
        check_pinned(&p, &pin(6, catalog::FileDigest::Sha256(sha))).unwrap();
        // Wrong size, wrong digest: refused.
        assert!(check_pinned(&p, &pin(7, catalog::FileDigest::Sha256(sha))).is_err());
        let other = "0".repeat(64);
        let other: &'static str = Box::leak(other.into_boxed_str());
        assert!(check_pinned(&p, &pin(6, catalog::FileDigest::Sha256(other))).is_err());
        assert!(check_pinned(&p, &pin(6, catalog::FileDigest::GitBlob(&other[..40]))).is_err());
    }

    #[test]
    fn own_folder_package_roundtrip_and_tamper_check() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("config.json"), b"{}").unwrap();
        std::fs::write(src.join("tokenizer.json"), b"{}").unwrap();
        std::fs::write(src.join("model.safetensors"), vec![7u8; 5000]).unwrap();
        std::fs::write(src.join("README.md"), b"ignored").unwrap();
        let models = dir.path().join("models");
        let m = import_own(&models, &src, "my-whisper", Engine::Whisper).unwrap();
        assert_eq!(m.files.len(), 3);
        assert_eq!(list(&models).len(), 1);
        let (d, m2) = installed(&models, "my-whisper").unwrap();
        verify(&d, &m2).unwrap();
        let sha = m2.model_sha256();
        // Package and import into another folder.
        let pkg = dir.path().join("x.flowmodel");
        export(&models, "my-whisper", &pkg).unwrap();
        let other = dir.path().join("other");
        let m3 = import(&other, &pkg).unwrap();
        assert_eq!(m3.model_sha256(), sha);
        // Importing the installed folder itself keeps it; a copy elsewhere replaces it.
        import(&models, &models.join("my-whisper")).unwrap();
        import(&other, &models.join("my-whisper")).unwrap();
        for m in [&models, &other] {
            let (d, man) = installed(m, "my-whisper").unwrap();
            verify(&d, &man).unwrap();
            assert_eq!(std::fs::read_dir(m).unwrap().count(), 1);
        }
        // Tampered file: verification fails.
        std::fs::write(
            other.join("my-whisper").join("model.safetensors"),
            vec![8u8; 5000],
        )
        .unwrap();
        let (d3, m4) = installed(&other, "my-whisper").unwrap();
        assert!(verify(&d3, &m4).is_err());
        assert!(model_dir(&models, "../x").is_err());
        // A folder that is not a model stays.
        std::fs::create_dir_all(models.join("Documents")).unwrap();
        assert!(delete(&models, "Documents").is_err());
        assert!(models.join("Documents").is_dir());
        delete(&models, "my-whisper").unwrap();
        assert!(list(&models).is_empty());
        let cat = catalog_json(Some(&models));
        assert!(
            cat.as_array()
                .unwrap()
                .iter()
                .all(|m| m["installed"] == false)
        );
    }
}
