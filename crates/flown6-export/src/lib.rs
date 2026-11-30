//! Exporters for the case file (section 8 of the implementation guide): JSONL, Parquet and
//! CASE/UCO JSON-LD. All exporters read only the case file (and never the image) and are
//! deterministic: same case file → byte-identical output. The only timestamp is
//! `meta.created_at` from the case file itself.
//!
//! The HTML export belongs to `flown6-view` (section 7).

pub mod case;
pub mod diag;
pub mod fixture_check;
pub mod jsonl;
pub mod parquet_out;
pub mod source;
pub mod time;

pub use case::annotations::AnnotationCount;
pub use case::light::validate_case_light;
pub use case::{CASE_VERSION, UCO_VERSION, export_case, export_case_value, export_case_with};
pub use fixture_check::{CaseCheck, check_fixture_case};
pub use jsonl::export_jsonl;
pub use parquet_out::export_parquet;
pub use source::CaseFile;

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("Case file: {0}")]
    Case(#[from] flown6_case::CaseError),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Arrow: {0}")]
    Arrow(#[from] arrow::error::ArrowError),
    #[error("Parquet: {0}")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("Output path: {0}")]
    Output(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, ExportError>;

/// Export formats of this crate (`html` lives in `flown6-view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Jsonl,
    Parquet,
    Case,
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s {
            "jsonl" => Some(Format::Jsonl),
            "parquet" => Some(Format::Parquet),
            "case" => Some(Format::Case),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Format::Jsonl => "jsonl",
            Format::Parquet => "parquet",
            Format::Case => "case",
        }
    }
}

/// A written file.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExportedFile {
    pub path: PathBuf,
    pub sha256: String,
    /// Rows (artifacts), or for CASE nodes in the `@graph`.
    pub rows: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    pub format: Format,
    pub out: PathBuf,
    /// SHA-256 of the exported case file (identity of the source of the export).
    pub case_sha256: String,
    pub artifacts: u64,
    pub files: Vec<ExportedFile>,
    /// Checksum file of the export (`sha256sum -c` format): `<file>.sha256` next to a JSONL or
    /// CASE file, `SHA256SUMS.txt` in the Parquet directory. Written by [`export`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// CASE with `--annotations` only: the examiner annotations written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<AnnotationCount>,
}

/// Exports `case` in the format `format` to `out`.
///
/// `jsonl` and `case` write one file (`out` is the file path; if `out` is an existing directory,
/// the file is called `artifacts.jsonl` or `case.jsonld`). `parquet` writes a directory (see
/// [`parquet_out`]).
pub fn export(case: &Path, format: Format, out: &Path) -> Result<ExportReport> {
    export_with(case, format, out, None)
}

/// [`export`]; `annotations`: for `case`, the sidecar whose tags and comments go into the export
/// as `uco-core:Annotation` objects (ignored by the other formats).
pub fn export_with(
    case: &Path,
    format: Format,
    out: &Path,
    annotations: Option<&Path>,
) -> Result<ExportReport> {
    match format {
        Format::Jsonl => check_out_path(case, &file_target(out, "artifacts.jsonl"))?,
        Format::Parquet => check_out_path(case, out)?,
        Format::Case => check_out_path(case, &file_target(out, "case.jsonld"))?,
    }
    let mut report = match format {
        Format::Jsonl => export_jsonl(case, &file_target(out, "artifacts.jsonl")),
        Format::Parquet => export_parquet(case, out),
        Format::Case => export_case_with(case, &file_target(out, "case.jsonld"), annotations),
    }?;
    let (manifest, base) = match format {
        Format::Parquet => (out.join("SHA256SUMS.txt"), out.to_path_buf()),
        Format::Jsonl | Format::Case => {
            let file = &report.files[0].path;
            let mut m = file.as_os_str().to_owned();
            m.push(".sha256");
            (
                PathBuf::from(m),
                file.parent().map(Path::to_path_buf).unwrap_or_default(),
            )
        }
    };
    check_out_path(case, &manifest)?;
    write_sums(&manifest, &base, &report.files)?;
    report.manifest = Some(manifest);
    Ok(report)
}

/// Writes the SHA-256 of the exported files in the format of `sha256sum -c` (`<sha256>  <path>`,
/// path relative to `base`, `/` as separator), atomically.
fn write_sums(manifest: &Path, base: &Path, files: &[ExportedFile]) -> Result<()> {
    let mut text = String::new();
    for f in files {
        let rel = f.path.strip_prefix(base).unwrap_or(&f.path);
        let rel = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        text.push_str(&format!("{}  {rel}\n", f.sha256));
    }
    write_atomic(manifest, |w| Ok(w.write_all(text.as_bytes())?))?;
    Ok(())
}

/// Resolves `p` even if `p` does not exist (yet): the longest existing ancestor is canonicalised,
/// the rest appended.
fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |d| d.join(p))
    };
    // Via components instead of parent()/file_name(): `..` has no file_name().
    let mut comps: Vec<std::path::Component> = abs.components().collect();
    let mut rest = Vec::new();
    loop {
        let cur: PathBuf = comps.iter().collect();
        if let Ok(c) = cur.canonicalize() {
            // The rest does not exist (so contains no symlinks): `.` and `..` lexically.
            let mut out = c;
            for part in rest.iter().rev() {
                match part {
                    std::path::Component::CurDir => {}
                    std::path::Component::ParentDir => {
                        out.pop();
                    }
                    other => out.push(other),
                }
            }
            return out;
        }
        if comps.len() <= 1 {
            return abs;
        }
        rest.extend(comps.pop());
    }
}

/// Refuses output targets that would hit the case file itself, its sidecar `case.notes.db`, its
/// embeddings `case.vectors`, the SQLite companion files (`-wal`, `-shm`, `-journal`) or the media store `case.media/`. `out`
/// is the file to write or the output directory; paths are compared canonicalised (even if `out`
/// does not exist yet).
pub fn check_out_path(case: &Path, out: &Path) -> Result<()> {
    let case_c = resolve(case);
    let target = resolve(out);
    let mut protected = vec![
        case_c.clone(),
        resolve(&flown6_case::store::default_notes(&case_c)),
        // Embeddings (ADR 0080): derived, but computing them again takes hours.
        resolve(&flown6_case::vectors::default_vectors(&case_c)),
    ];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut s = case_c.clone().into_os_string();
        s.push(suffix);
        protected.push(PathBuf::from(s));
    }
    if protected.contains(&target) {
        return Err(ExportError::Output(format!(
            "{} would overwrite the case file or its sidecar",
            out.display()
        )));
    }
    let store = resolve(&flown6_case::store::default_store(&case_c));
    // Packed store (ADR 0036): ZIP and index next to the case file.
    for p in [
        flown6_case::media_zip::zip_path(&store),
        flown6_case::media_zip::index_path(&store),
    ] {
        if target == p {
            return Err(ExportError::Output(format!(
                "{} would overwrite the media store",
                out.display()
            )));
        }
    }
    if target.starts_with(&store) {
        return Err(ExportError::Output(format!(
            "{} is inside the media store {}",
            out.display(),
            store.display()
        )));
    }
    Ok(())
}

fn file_target(out: &Path, default_name: &str) -> PathBuf {
    if out.is_dir() {
        out.join(default_name)
    } else {
        out.to_path_buf()
    }
}

/// Writes atomically: first `<target>.tmp`, then rename. Returns the SHA-256 of the content.
pub(crate) fn write_atomic(
    path: &Path,
    f: impl FnOnce(&mut (dyn std::io::Write + Send)) -> Result<()>,
) -> Result<String> {
    write_atomic_with(path, true, f)
}

/// Like [`write_atomic`]; `sync = false` skips the `fsync` before the rename. For exports with
/// hundreds of small files (Parquet per description) the `fsync`s dominate the run time
/// (about 10 ms each); readers still never see a half-written file under the final name.
pub(crate) fn write_atomic_with(
    path: &Path,
    sync: bool,
    f: impl FnOnce(&mut (dyn std::io::Write + Send)) -> Result<()>,
) -> Result<String> {
    use std::io::Write;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    // Via `OsString`: paths need not be UTF-8 (`display()` would be lossy).
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let file = std::fs::File::create(&tmp)?;
    let mut w = HashingWriter {
        inner: std::io::BufWriter::new(file),
        hasher: <sha2::Sha256 as sha2::Digest>::new(),
    };
    let res = f(&mut w);
    if let Err(e) = res {
        drop(w);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    w.flush()?;
    let HashingWriter { inner, hasher } = w;
    let file = inner
        .into_inner()
        .map_err(|e| ExportError::Io(e.into_error()))?;
    if sync {
        file.sync_all()?;
    }
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(flown6_catalog::hex(&sha2::Digest::finalize(hasher)))
}

struct HashingWriter<W: std::io::Write> {
    inner: W,
    hasher: sha2::Sha256,
}

impl<W: std::io::Write> std::io::Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        sha2::Digest::update(&mut self.hasher, &buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
