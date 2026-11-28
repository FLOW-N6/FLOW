//! Media store `case.media/<aa>/<sha256>` next to the case file: files byte-identical,
//! no renaming, no transcoding.

use std::path::{Path, PathBuf};

/// `<stem of the case file><suffix>` next to the case file (`case.db` → `case<suffix>`).
pub(crate) fn sibling(case_path: &Path, suffix: &str) -> PathBuf {
    let stem = case_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "case".into());
    case_path.with_file_name(format!("{stem}{suffix}"))
}

/// Default store path for a case file: `<case>.media` → `case.media/` next to `case.db`.
pub fn default_store(case_path: &Path) -> PathBuf {
    sibling(case_path, ".media")
}

/// Path of a medium in the store.
pub fn media_path(store: &Path, sha256: &str) -> Option<PathBuf> {
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    Some(store.join(&sha256[..2]).join(sha256))
}

/// Location of a medium: file, offset of the data in it and size. In the folder the offset is 0, in the
/// ZIP (ADR 0036) the start of the entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaLoc {
    pub file: PathBuf,
    pub offset: u64,
    pub len: u64,
}

impl MediaLoc {
    /// Reader over exactly the bytes of the medium.
    pub fn open(&self) -> std::io::Result<std::io::Take<std::fs::File>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&self.file)?;
        if self.offset > 0 {
            f.seek(SeekFrom::Start(self.offset))?;
        }
        Ok(f.take(self.len))
    }

    /// Readable and seekable section: position 0 is the start of the medium, end after `len`.
    pub fn region(&self) -> std::io::Result<Region> {
        let mut f = std::fs::File::open(&self.file)?;
        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(self.offset))?;
        Ok(Region {
            file: f,
            offset: self.offset,
            len: self.len,
            pos: 0,
        })
    }

    /// Whole content; `None` if larger than `max` or not readable.
    pub fn read(&self, max: u64) -> Option<Vec<u8>> {
        use std::io::Read;
        if self.len > max {
            return None;
        }
        let mut v = Vec::with_capacity(self.len as usize);
        self.open().ok()?.read_to_end(&mut v).ok()?;
        (v.len() as u64 == self.len).then_some(v)
    }

    /// Is the medium in the ZIP?
    pub fn in_zip(&self) -> bool {
        self.file.extension().is_some_and(|e| e == "zip")
    }
}

/// Section of a file (a medium in the ZIP), see [`MediaLoc::region`].
#[derive(Debug)]
pub struct Region {
    file: std::fs::File,
    offset: u64,
    len: u64,
    pos: u64,
}

impl std::io::Read for Region {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let n = (buf.len() as u64).min(left) as usize;
        if n == 0 {
            return Ok(0);
        }
        let k = self.file.read(&mut buf[..n])?;
        self.pos += k as u64;
        Ok(k)
    }
}

impl std::io::Seek for Region {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        use std::io::SeekFrom;
        let new = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        }
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let abs = self
            .offset
            .checked_add(new)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        self.file.seek(SeekFrom::Start(abs))?;
        self.pos = new;
        Ok(new)
    }
}

/// Media store of a case file: folder `case.media/`, ZIP `case.media.zip` (ADR 0036) or
/// both. The folder takes precedence; this way media can be added to a packed case later.
#[derive(Debug)]
pub struct MediaStore {
    base: PathBuf,
    zip: crate::media_zip::ZipStore,
}

impl MediaStore {
    /// `store` is the path without extension (`…/case.media`), as [`default_store`] returns it.
    pub fn new(store: &Path) -> Self {
        MediaStore {
            base: store.to_path_buf(),
            zip: crate::media_zip::ZipStore::new(store),
        }
    }

    pub fn for_case(case_path: &Path) -> Self {
        Self::new(&default_store(case_path))
    }

    /// Path without extension (`…/case.media`).
    pub fn base(&self) -> &Path {
        &self.base
    }

    pub fn has_dir(&self) -> bool {
        self.base.is_dir()
    }

    pub fn has_zip(&self) -> bool {
        self.zip.exists()
    }

    pub fn zip(&self) -> &crate::media_zip::ZipStore {
        &self.zip
    }

    /// Does the store exist (folder or ZIP)?
    pub fn available(&self) -> bool {
        self.has_dir() || self.has_zip()
    }

    /// Location of a medium: first in the folder, then in the ZIP.
    pub fn locate(&self, sha256: &str) -> Option<MediaLoc> {
        if let Some(p) = media_path(&self.base, sha256)
            && let Ok(m) = std::fs::metadata(&p)
            && m.is_file()
        {
            return Some(MediaLoc {
                file: p,
                offset: 0,
                len: m.len(),
            });
        }
        if !self.has_zip() {
            return None;
        }
        let (offset, len) = self.zip.locate(sha256)?;
        Some(MediaLoc {
            file: self.zip.path().to_path_buf(),
            offset,
            len,
        })
    }

    pub fn contains(&self, sha256: &str) -> bool {
        self.locate(sha256).is_some()
    }
}

/// Default path of the sidecar: `case.notes.db` next to `case.db`.
pub fn default_notes(case_path: &Path) -> PathBuf {
    sibling(case_path, ".notes.db")
}

/// Canonical absolute form of `p` for provenance records (run report, case meta): symbolic links
/// and `..` resolved, without the Windows `\\?\` prefix (`\\?\C:\x` → `C:\x`, `\\?\UNC\s\x` →
/// `\\s\x`). If `p` does not exist, its absolute form; if even that fails, `p` as given.
pub fn canonical_path(p: &Path) -> PathBuf {
    let Ok(c) = p.canonicalize() else {
        return std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    };
    let s = c.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    c
}

/// File name of the run report of a case file called `case.db` (the usual name: FLOW Process,
/// exhibits of a case). Also the name of run reports written before reports were named per case
/// file.
pub const RUN_REPORT: &str = "run.json";
/// File name of the compact error log next to a case file called `case.db` (see [`RUN_REPORT`]).
pub const ERRORS_LOG: &str = "errors.jsonl";

/// Is the case file named `case.db` (its run report keeps the folder-wide name `run.json`)?
fn is_default_name(case_path: &Path) -> bool {
    case_path.file_name() == Some(std::ffi::OsStr::new("case.db"))
}

/// Path of the run report a run writes for `case_path`: `run.json` next to `case.db`,
/// `<stem>.run.json` next to any other case file (`a.db` → `a.run.json`), so that several case
/// files in one folder each keep their own report.
pub fn default_run_report(case_path: &Path) -> PathBuf {
    if is_default_name(case_path) {
        case_path.with_file_name(RUN_REPORT)
    } else {
        sibling(case_path, ".run.json")
    }
}

/// Path of the compact error log a run writes for `case_path` (ADR 0065): `errors.jsonl` next to
/// `case.db`, `<stem>.errors.jsonl` next to any other case file.
pub fn default_errors_log(case_path: &Path) -> PathBuf {
    if is_default_name(case_path) {
        case_path.with_file_name(ERRORS_LOG)
    } else {
        sibling(case_path, ".errors.jsonl")
    }
}

/// Does the run report `v` name the case file `case` in `case.path`? Only the file name is
/// compared: the report may have been written on another machine (either separator) or with a
/// relative path. A report without `case.path` (hand-made, very old) counts only under the case
/// file's own name (`own`), never as a legacy folder-wide `run.json`.
fn names_case(v: &serde_json::Value, case: &Path, own: bool) -> bool {
    report_matches(v["case"]["path"].as_str(), case, !own)
}

/// May a run report with `case.path` = `named`, found at a candidate of
/// [`run_report_candidates`] (`legacy` as there), be used for `case`? See [`run_report_of`].
pub fn report_matches(named: Option<&str>, case: &Path, legacy: bool) -> bool {
    match named {
        Some(named) => report_names_case(named, case),
        None => !legacy,
    }
}

/// Does `named` (`case.path` of a run report) name the case file `case`? Compared by file name
/// (either separator).
pub fn report_names_case(named: &str, case: &Path) -> bool {
    named
        .rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| Some(std::ffi::OsStr::new(name)) == case.file_name())
}

/// Where the run report of `case` may be, in the order readers try them: the report under the
/// case file's own name ([`default_run_report`]), then (not for `case.db`) a legacy `run.json`
/// in the same folder (`true`). A reader that parses the report itself takes the first that
/// exists and names `case` ([`report_names_case`]).
pub fn run_report_candidates(case: &Path) -> Vec<(PathBuf, bool)> {
    let mut v = vec![(default_run_report(case), false)];
    if !is_default_name(case) {
        v.push((case.with_file_name(RUN_REPORT), true));
    }
    v
}

/// The fields of a run report that identify it (case file, image). A real report holds the
/// statistics of every description and reaches tens of MB; everything else is skipped while
/// parsing.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ReportHead {
    case: ReportHeadCase,
    image: ReportHeadImage,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ReportHeadCase {
    path: Option<String>,
    sha256: Option<String>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ReportHeadImage {
    path: Option<String>,
    kind: Option<String>,
    stored_hashes: Option<serde_json::Value>,
}

/// The run report that belongs to a case file ([`run_report_of`]).
#[derive(Debug, Clone)]
pub struct RunReportFile {
    pub path: PathBuf,
    /// Only the identifying fields: `{case: {path, sha256}, image: {path, kind, stored_hashes}}`
    /// (absent ones are `null`).
    pub json: serde_json::Value,
    /// Found under the folder-wide name `run.json` although the case file is not `case.db` (a
    /// report from before reports were named per case file). It counts only because it names
    /// this case file; a reader that knows the case file's SHA-256 must also compare it
    /// ([`RunReportFile::belongs_to`]).
    pub legacy: bool,
}

impl RunReportFile {
    /// `case.sha256` of the report, lower-case hex, if well-formed.
    pub fn sha256(&self) -> Option<String> {
        let sha = self.json["case"]["sha256"]
            .as_str()?
            .trim()
            .to_ascii_lowercase();
        (sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
    }

    /// May the report be used for a case file with the SHA-256 `case_sha256`? A report under the
    /// case file's own name always (a different hash then means the case file was changed after
    /// the run); a legacy `run.json` only if it records exactly this hash (otherwise it is the
    /// report of another run that happened to use the same file name in this folder).
    pub fn belongs_to(&self, case_sha256: &str) -> bool {
        !self.legacy
            || self
                .sha256()
                .is_some_and(|s| s.eq_ignore_ascii_case(case_sha256))
    }

    /// Image path the run recorded (`image.path`).
    pub fn image_path(&self) -> Option<String> {
        self.json["image"]["path"].as_str().map(str::to_string)
    }
}

/// Path of the run report of `case` (see [`run_report_of`]) and whether it is a legacy
/// `run.json` ([`RunReportFile::legacy`]).
pub fn run_report_path(case: &Path) -> Option<(PathBuf, bool)> {
    run_report_of(case).map(|r| (r.path, r.legacy))
}

/// The run report of `case`, parsed: the report under the case file's own name
/// ([`default_run_report`]) if it names the file, otherwise a legacy `run.json` in the same folder
/// if it names this case file in `case.path`. A report that does not name this case file never
/// counts: in a folder with several case files it belongs to another one.
pub fn run_report_of(case: &Path) -> Option<RunReportFile> {
    let read = |p: &Path| -> Option<serde_json::Value> {
        let bytes = std::fs::read(p).ok()?;
        let h: ReportHead = serde_json::from_slice(&bytes).ok()?;
        Some(serde_json::json!({
            "case": { "path": h.case.path, "sha256": h.case.sha256 },
            "image": { "path": h.image.path, "kind": h.image.kind, "stored_hashes": h.image.stored_hashes },
        }))
    };
    run_report_candidates(case)
        .into_iter()
        .find_map(|(path, legacy)| {
            let json = read(&path).filter(|v| names_case(v, case, !legacy))?;
            Some(RunReportFile { path, json, legacy })
        })
}

/// The error log of `case`: under the case file's own name ([`default_errors_log`]) if it exists,
/// otherwise the folder-wide `errors.jsonl` only if the legacy `run.json` next to it belongs to
/// this case file (the two are written together).
pub fn errors_log_of(case: &Path) -> Option<PathBuf> {
    let own = default_errors_log(case);
    if own.is_file() {
        return Some(own);
    }
    if is_default_name(case) {
        return None;
    }
    let legacy = case.with_file_name(ERRORS_LOG);
    (legacy.is_file() && run_report_path(case).is_some_and(|(_, l)| l)).then_some(legacy)
}

/// `case.sha256` from the run report of `case` ([`run_report_of`]), only if the report names this
/// file (a run report of a different case file in the same folder does not count). Lower case
/// hex. A caller that hashes the case file checks a legacy report with
/// [`RunReportFile::belongs_to`].
pub fn run_report_sha256(case: &Path) -> Option<String> {
    run_report_of(case)?.sha256()
}

/// The SHA-256 the run report of `case` recorded, and whether that report is a legacy
/// folder-wide `run.json` ([`RunReportFile::legacy`]).
pub fn run_report_sha256_with_origin(case: &Path) -> Option<(String, bool)> {
    let r = run_report_of(case)?;
    Some((r.sha256()?, r.legacy))
}

/// The SHA-256 to compare the case file `case` (hashed: `actual`) against: the one its run report
/// recorded. A legacy `run.json` that records another hash is not this case file's report (it
/// belongs to another run that used the same file name), so it gives `None` instead of a false
/// "changed after processing".
pub fn recorded_sha256_for(case: &Path, actual: &str) -> Option<String> {
    let (sha, legacy) = run_report_sha256_with_origin(case)?;
    (!legacy || sha.eq_ignore_ascii_case(actual)).then_some(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let h = "ab".repeat(32);
        assert_eq!(
            media_path(Path::new("/x/case.media"), &h),
            Some(PathBuf::from(format!("/x/case.media/ab/{h}")))
        );
        assert_eq!(media_path(Path::new("/x"), "../etc"), None);
        assert_eq!(
            default_store(Path::new("/x/case.db")),
            PathBuf::from("/x/case.media")
        );
        assert_eq!(
            default_notes(Path::new("/x/case.db")),
            PathBuf::from("/x/case.notes.db")
        );
    }

    /// `case.db` keeps `run.json`/`errors.jsonl`; every other case file gets its own names.
    #[test]
    fn run_report_names() {
        assert_eq!(
            default_run_report(Path::new("/x/case.db")),
            PathBuf::from("/x/run.json")
        );
        assert_eq!(
            default_errors_log(Path::new("/x/case.db")),
            PathBuf::from("/x/errors.jsonl")
        );
        assert_eq!(
            default_run_report(Path::new("/x/a.db")),
            PathBuf::from("/x/a.run.json")
        );
        assert_eq!(
            default_errors_log(Path::new("/x/a.db")),
            PathBuf::from("/x/a.errors.jsonl")
        );
    }

    fn report(path: &str, sha: &str) -> String {
        serde_json::json!({ "case": { "path": path, "sha256": sha }, "image": { "path": "/img" } })
            .to_string()
    }

    /// Readers take the report under the case file's own name; a folder-wide `run.json` only if
    /// it names the case file, and hashing readers a legacy one only with the same SHA-256.
    #[test]
    fn run_report_lookup() {
        let d = tempfile::tempdir().expect("test");
        let (a, b) = (d.path().join("a.db"), d.path().join("b.db"));
        let (sa, sb) = ("a".repeat(64), "b".repeat(64));
        // Legacy: one run.json for the last run (b.db) in the folder.
        std::fs::write(d.path().join("run.json"), report("out\\b.db", &sb)).expect("test");
        std::fs::write(d.path().join("errors.jsonl"), "{}").expect("test");
        assert!(run_report_of(&a).is_none());
        assert_eq!(run_report_sha256(&a), None);
        assert_eq!(errors_log_of(&a), None);
        let rb = run_report_of(&b).expect("test");
        assert!(rb.legacy);
        assert!(rb.belongs_to(&sb) && !rb.belongs_to(&sa));
        assert_eq!(run_report_sha256(&b), Some(sb.clone()));
        assert_eq!(errors_log_of(&b), Some(d.path().join("errors.jsonl")));
        // The report under the own name wins over the legacy one.
        std::fs::write(default_run_report(&a), report("/elsewhere/a.db", &sa)).expect("test");
        let ra = run_report_of(&a).expect("test");
        assert!(!ra.legacy && ra.path == d.path().join("a.run.json"));
        assert!(ra.belongs_to(&"c".repeat(64)));
        assert_eq!(ra.image_path().as_deref(), Some("/img"));
        // An own-named report that names another file does not count.
        std::fs::write(default_run_report(&b), report("x.db", &sb)).expect("test");
        assert!(run_report_of(&b).is_some_and(|r| r.legacy));
        // case.db: only run.json, and only if it names case.db.
        let c = d.path().join("case.db");
        assert!(run_report_of(&c).is_none());
        std::fs::write(d.path().join("run.json"), report("case.db", &sa)).expect("test");
        assert!(run_report_of(&c).is_some_and(|r| !r.legacy));
        assert_eq!(errors_log_of(&c), Some(d.path().join("errors.jsonl")));
    }

    /// A legacy `run.json` counts for comparisons only with the case file's own hash; a report
    /// without `case.path` only under the case file's own name.
    #[test]
    fn legacy_report_needs_path_and_hash() {
        let d = tempfile::tempdir().expect("test");
        let x = d.path().join("x.db");
        let sx = "d".repeat(64);
        std::fs::write(d.path().join("run.json"), report("x.db", &sx)).expect("test");
        assert_eq!(recorded_sha256_for(&x, &sx), Some(sx.clone()));
        assert_eq!(recorded_sha256_for(&x, &"e".repeat(64)), None);
        assert_eq!(run_report_sha256_with_origin(&x), Some((sx.clone(), true)));
        // Own report: a different hash is a changed case file, not a foreign report.
        std::fs::write(default_run_report(&x), report("x.db", &sx)).expect("test");
        assert_eq!(recorded_sha256_for(&x, &"e".repeat(64)), Some(sx.clone()));
        // Without `case.path`: only under the own name.
        let y = d.path().join("y.db");
        let bare = serde_json::json!({ "image": { "path": "/img" } }).to_string();
        std::fs::write(d.path().join("run.json"), &bare).expect("test");
        assert!(run_report_of(&y).is_none());
        std::fs::write(default_run_report(&y), &bare).expect("test");
        assert!(run_report_of(&y).is_some_and(|r| !r.legacy));
        let c = d.path().join("case.db");
        assert!(
            run_report_of(&c).is_some(),
            "case.db: run.json is its own name"
        );
        assert!(report_matches(None, &c, false) && !report_matches(None, &c, true));
    }

    /// Canonical paths: absolute, `..` resolved, also for a path that does not exist.
    #[test]
    fn canonical_paths_are_absolute() {
        let d = tempfile::tempdir().expect("test");
        let sub = d.path().join("a");
        std::fs::create_dir(&sub).expect("test");
        let c = canonical_path(&sub.join("..").join("a"));
        // Windows: `canonicalize` gives `\\?\C:\…`; `canonical_path` drops that prefix on purpose.
        let base = d.path().canonicalize().expect("test");
        let base = base
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .map_or(base.clone(), PathBuf::from);
        assert_eq!(c, base.join("a"));
        assert!(canonical_path(Path::new("does-not-exist")).is_absolute());
    }
}
