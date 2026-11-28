//! Key files of the extraction (iOS keychain, Android keystore) lying next to the image,
//! as additional files of the image.
//!
//! Extractions often put the keychain as a separate file next to the file archive
//! (`…_files_full.zip` + `…_keychain.plist`). The descriptions of the keychain entries
//! (`*keychain.plist`) only find it if it is in the image. Passed with `--keychain`/`--keystore`,
//! it therefore appears under [`KEY_DIR`]`/<file name>` as a file of the image, provided
//! the image contains no file with this name. It is read directly from the host.

use flown6_image::{Entry, ImageSource, ReadSeek, Result};
use std::path::{Path, PathBuf};

/// Folder in the image under which passed key files appear.
pub const KEY_DIR: &str = "_key_files";

/// Image plus passed key files.
pub struct WithKeyFiles<'a> {
    base: &'a dyn ImageSource,
    entries: Vec<Entry>,
    extra: Vec<(String, PathBuf)>,
}

impl<'a> WithKeyFiles<'a> {
    /// `None` if no file is added (none passed, or the image already contains a
    /// file with the same name).
    pub fn new(base: &'a dyn ImageSource, files: &[PathBuf]) -> Option<WithKeyFiles<'a>> {
        let mut extra: Vec<(Entry, PathBuf)> = Vec::new();
        for host in files {
            let Some(name) = host.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let in_image = base
                .entries()
                .iter()
                .any(|e| e.path.rsplit('/').next() == Some(name));
            if in_image {
                continue;
            }
            let Ok(meta) = std::fs::metadata(host) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let path = format!("{KEY_DIR}/{name}");
            if extra.iter().any(|(e, _)| e.path == path) {
                continue;
            }
            let mut e = Entry::new(path, meta.len());
            let secs = |t: std::io::Result<std::time::SystemTime>| {
                t.ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|d| i64::try_from(d.as_secs()).ok())
            };
            e.mtime = secs(meta.modified());
            e.atime = secs(meta.accessed());
            e.btime = secs(meta.created());
            extra.push((e, host.clone()));
        }
        if extra.is_empty() {
            return None;
        }
        let mut entries: Vec<Entry> = base.entries().to_vec();
        entries.extend(extra.iter().map(|(e, _)| e.clone()));
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        entries.dedup_by(|a, b| a.path == b.path);
        Some(WithKeyFiles {
            base,
            entries,
            extra: extra.into_iter().map(|(e, p)| (e.path, p)).collect(),
        })
    }

    fn host(&self, path: &str) -> Option<&Path> {
        self.extra
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, h)| h.as_path())
    }
}

impl ImageSource for WithKeyFiles<'_> {
    fn kind(&self) -> String {
        self.base.kind()
    }

    fn warnings(&self) -> Vec<String> {
        self.base.warnings()
    }

    fn encrypted(&self) -> Vec<flown6_image::crypt::EncryptedVolume> {
        self.base.encrypted()
    }

    // Without these forwardings, with `--keychain`/`--keystore` the carving summary in the
    // run report and the volumes would be missing (trait default: empty).
    fn carving(&self) -> Option<flown6_image::CarveSummary> {
        self.base.carving()
    }

    fn volumes(&self) -> Vec<flown6_image::Volume> {
        self.base.volumes()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match self.host(path) {
            Some(h) => Ok(Box::new(std::fs::File::open(h)?)),
            None => self.base.open(path),
        }
    }

    fn image_hash(&self) -> Result<String> {
        self.base.image_hash()
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        match self.host(path) {
            Some(_) => None,
            None => self.base.allocated(path),
        }
    }

    fn host_path(&self, path: &str) -> Option<PathBuf> {
        match self.host(path) {
            Some(h) => Some(h.to_path_buf()),
            None => self.base.host_path(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn adds_key_file_unless_present() {
        let img = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(img.path().join("private/var")).expect("mkdir");
        std::fs::write(img.path().join("private/var/a.txt"), b"a").expect("w");
        let side = tempfile::tempdir().expect("tmp");
        let kc = side.path().join("X_keychain.plist");
        std::fs::write(&kc, b"plist").expect("w");
        let base = flown6_image::open_image(img.path()).expect("open");
        let w = WithKeyFiles::new(base.as_ref(), std::slice::from_ref(&kc)).expect("added");
        let paths: Vec<&str> = w.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["_key_files/X_keychain.plist", "private/var/a.txt"]);
        let mut s = String::new();
        w.open("_key_files/X_keychain.plist")
            .expect("open")
            .read_to_string(&mut s)
            .expect("read");
        assert_eq!(s, "plist");
        assert_eq!(
            w.entry("_key_files/X_keychain.plist").map(|e| e.size),
            Some(5)
        );
        // If a file of the same name is in the image, nothing is added.
        std::fs::write(img.path().join("X_keychain.plist"), b"in image").expect("w");
        let base = flown6_image::open_image(img.path()).expect("open");
        assert!(WithKeyFiles::new(base.as_ref(), &[kc]).is_none());
    }
}
