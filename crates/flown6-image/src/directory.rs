//! A directory as an image (extracted FFS, app directory, single files, fixtures).
//! Symlinks are not followed: nothing outside the directory is read.

use crate::{Entry, ImageError, ImageSource, ReadSeek, Result, finalize_entries_noted};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct DirectorySource {
    root: PathBuf,
    entries: Vec<Entry>,
    /// Image path → host path (relative to the root) for files whose name cannot be written
    /// losslessly as an image path (not valid UTF-8, `\` in the name on
    /// Unix). For all others the host path follows from the image path.
    odd: HashMap<String, PathBuf>,
    /// Notes for [`ImageSource::warnings`] (e.g. encrypted backup, ADR 0065).
    warnings: Vec<String>,
}

impl DirectorySource {
    pub fn open(root: &Path) -> Result<DirectorySource> {
        if !root.is_dir() {
            return Err(ImageError::NotFound(root.display().to_string()));
        }
        let mut entries = Vec::new();
        let mut odd = HashMap::new();
        let mut unreadable = Vec::new();
        let mut skipped = Skipped::default();
        // The root itself must be readable; an unreadable subfolder is only a note.
        std::fs::read_dir(root)?;
        walk(
            root,
            root,
            &mut entries,
            &mut odd,
            &mut unreadable,
            &mut skipped,
        );
        let mut warnings = Vec::new();
        if skipped.links > 0 || skipped.special > 0 || skipped.other > 0 {
            warnings.push(format!(
                "not taken over: {} symbolic link(s) (not followed), {} special file(s) (device, FIFO, socket), {} entr(y/ies) without readable metadata or name{}",
                skipped.links,
                skipped.special,
                skipped.other,
                skipped
                    .first
                    .as_deref()
                    .map(|f| format!("; first: {f}"))
                    .unwrap_or_default()
            ));
        }
        if !unreadable.is_empty() {
            let n = unreadable.len();
            unreadable.truncate(10);
            warnings.push(format!(
                "{n} folder(s) not readable, their files are missing: {}{}",
                unreadable.join("; "),
                if n > 10 { "; …" } else { "" }
            ));
        }
        // Two host names can normalize to the same path (e.g. invalid UTF-8 replaced).
        let (entries, dup_note) = finalize_entries_noted(entries, "directory");
        warnings.extend(dup_note);
        Ok(DirectorySource {
            root: root.to_path_buf(),
            entries,
            odd,
            warnings,
        })
    }

    /// Additional note for [`ImageSource::warnings`].
    pub fn push_warning(&mut self, w: String) {
        self.warnings.push(w);
    }

    /// Host path for an image path from `entries()`.
    fn host(&self, path: &str) -> PathBuf {
        let direct = self.root.join(path);
        match self.odd.get(path) {
            // If there is also a file with exactly this path, it takes precedence.
            Some(rel) if !direct.symlink_metadata().is_ok_and(|m| m.is_file()) => {
                self.root.join(rel)
            }
            _ => direct,
        }
    }
}

/// A host time in Unix milliseconds (the host file system has sub-second precision).
fn unix_ms(t: std::io::Result<std::time::SystemTime>) -> Option<i64> {
    let t = t.ok()?;
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).ok(),
        Err(e) => i64::try_from(e.duration().as_millis()).ok().map(|s| -s),
    }
}

/// Directory entries that are not taken over as files (reported, never silently dropped).
#[derive(Default)]
struct Skipped {
    links: u64,
    special: u64,
    other: u64,
    first: Option<String>,
}

impl Skipped {
    fn add(&mut self, root: &Path, path: &Path, counter: fn(&mut Skipped) -> &mut u64) {
        *counter(self) += 1;
        if self.first.is_none() {
            let rel = path.strip_prefix(root).unwrap_or(path);
            self.first = Some(rel.display().to_string());
        }
    }
}

fn walk(
    root: &Path,
    dir: &Path,
    out: &mut Vec<Entry>,
    odd: &mut HashMap<String, PathBuf>,
    unreadable: &mut Vec<String>,
    skipped: &mut Skipped,
) {
    let mut items: Vec<_> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
        Err(e) => {
            let rel = dir.strip_prefix(root).unwrap_or(dir);
            unreadable.push(format!("{}: {e}", rel.display()));
            return;
        }
    };
    items.sort_by_key(|e| e.file_name());
    for item in items {
        let path = item.path();
        let ft = match item.file_type() {
            Ok(ft) => ft,
            Err(_) => {
                skipped.add(root, &path, |s| &mut s.other);
                continue;
            }
        };
        if ft.is_symlink() {
            skipped.add(root, &path, |s| &mut s.links);
            continue;
        }
        if ft.is_dir() {
            walk(root, &path, out, odd, unreadable, skipped);
        } else if ft.is_file() {
            let Ok(meta) = item.metadata() else {
                skipped.add(root, &path, |s| &mut s.other);
                continue;
            };
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let host_rel = rel;
            let Some(rel) = crate::normalize_path(&rel.to_string_lossy()) else {
                skipped.add(root, &path, |s| &mut s.other);
                continue;
            };
            // A real folder `[deleted]` is not FLOW's tree of deleted files; it is found again
            // through `odd`.
            let rel = crate::versions::real_path(&rel, None).unwrap_or(rel);
            let plain: Option<Vec<&str>> = host_rel
                .components()
                .map(|c| c.as_os_str().to_str())
                .collect();
            if plain.map(|p| p.join("/")).as_deref() != Some(rel.as_str()) {
                odd.entry(rel.clone())
                    .or_insert_with(|| host_rel.to_path_buf());
            }
            #[cfg(unix)]
            let (inode, ctime) = {
                use std::os::unix::fs::MetadataExt;
                (
                    Some(meta.ino().to_string()),
                    meta.ctime()
                        .checked_mul(1000)
                        .and_then(|s| s.checked_add(meta.ctime_nsec() / 1_000_000)),
                )
            };
            #[cfg(not(unix))]
            let (inode, ctime) = (None, None);
            let mut e = Entry::new(rel, meta.len());
            e.inode = inode;
            e.set_unix_ms(crate::T_M, unix_ms(meta.modified()));
            e.set_unix_ms(crate::T_C, ctime);
            e.set_unix_ms(crate::T_A, unix_ms(meta.accessed()));
            e.set_unix_ms(crate::T_B, unix_ms(meta.created()));
            out.push(e);
        } else {
            skipped.add(root, &path, |s| &mut s.special);
        }
    }
}

impl ImageSource for DirectorySource {
    fn kind(&self) -> String {
        "directory".into()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn host_path(&self, path: &str) -> Option<PathBuf> {
        self.entry(path)?;
        Some(self.host(path))
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        if self.entry(path).is_none() {
            return Err(ImageError::NoSuchFile(path.to_string()));
        }
        let f = open_evidence_file(&self.host(path))?;
        Ok(Box::new(f))
    }

    fn image_hash(&self) -> Result<String> {
        let mut sums = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            sums.push(self.hash(&e.path)?.sha256);
        }
        Ok(crate::entries_hash(&self.entries, &sums))
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[cfg(not(target_os = "macos"))]
    use std::io::Read;
    #[cfg(not(target_os = "macos"))]
    use std::os::unix::ffi::OsStrExt;

    /// On Unix `\` and non-UTF-8 bytes are allowed in file names; such files were
    /// listed but could not be opened (the image path was used as the host path).
    /// Not on macOS: APFS refuses names that are not valid UTF-8.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn odd_names_can_be_opened() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("d/a\\b.txt"), b"backslash").unwrap();
        let raw = std::ffi::OsStr::from_bytes(b"d/caf\xE9.txt");
        std::fs::write(dir.path().join(raw), b"latin1").unwrap();
        std::fs::write(dir.path().join("d/plain.txt"), b"plain").unwrap();
        let src = DirectorySource::open(dir.path()).unwrap();
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["d/a/b.txt", "d/caf\u{fffd}.txt", "d/plain.txt"]);
        for (path, want) in [
            ("d/a/b.txt", &b"backslash"[..]),
            ("d/caf\u{fffd}.txt", b"latin1"),
            ("d/plain.txt", b"plain"),
        ] {
            let mut got = Vec::new();
            src.open(path).unwrap().read_to_end(&mut got).unwrap();
            assert_eq!(got, want, "{path}");
            assert!(src.host_path(path).unwrap().is_file(), "{path}");
        }
        assert!(src.image_hash().is_ok());
    }

    /// Symbolic links are not followed, but they are reported instead of vanishing silently.
    #[test]
    fn skipped_links_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", dir.path().join("link")).unwrap();
        let src = DirectorySource::open(dir.path()).unwrap();
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["a.txt"]);
        let w = src.warnings();
        assert!(
            w.len() == 1 && w[0].contains("1 symbolic link") && w[0].contains("link"),
            "{w:?}"
        );
    }
}

/// Opens a file of a folder source for reading. On Linux without updating its access time
/// (`O_NOATIME`, allowed for own files or with the right capability; otherwise a plain read-only
/// open): reading evidence should leave its timestamps as they were.
fn open_evidence_file(p: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOATIME)
            .open(p)
        {
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => std::fs::File::open(p),
            r => r,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::fs::File::open(p)
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod unreadable_tests {
    use super::*;

    /// An unreadable subfolder leaves out its files with a note, the rest stays readable.
    #[test]
    fn unreadable_subfolder_is_a_note() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("ok")).unwrap();
        std::fs::create_dir_all(d.path().join("locked")).unwrap();
        std::fs::write(d.path().join("ok/a.txt"), b"a").unwrap();
        std::fs::write(d.path().join("locked/b.txt"), b"b").unwrap();
        let locked = d.path().join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root ignores permissions: then there is nothing to check.
        let skip = std::fs::read_dir(&locked).is_ok();
        let src = DirectorySource::open(d.path());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if skip {
            return;
        }
        let src = src.unwrap();
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["ok/a.txt"]);
        let w = src.warnings();
        assert!(w.len() == 1 && w[0].contains("locked"), "{w:?}");
    }
}
