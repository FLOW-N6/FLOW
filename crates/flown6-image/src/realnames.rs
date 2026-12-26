//! Images with real files or folders called `[deleted]` (ADR 0064 addendum 2026-12-26).
//!
//! `[deleted]/<state>/…` is FLOW's own tree of deleted files, so such a real name is written
//! `[[deleted]]` ([`crate::versions::real_name`]). Cases of runs before 2026-12-26 hold the bare
//! name: [`wrap`] keeps their paths openable and adds a note that explains the brackets.

use crate::versions::{real_names_note, source_path};
use crate::{
    CarveSummary, Entry, HashAlgos, Hashes, ImageSource, ReadSeek, Result, Volume, crypt, prefixed,
};
use std::collections::HashMap;

struct RealNames {
    inner: Box<dyn ImageSource>,
    /// Path in the source → path in `inner`, only for files with such a name.
    old: HashMap<String, String>,
    note: String,
}

/// `src` with the note and with the paths of older cases openable; `src` itself if no path holds
/// such a name (the normal case). [`crate::open_image_opts`] does this for every image.
pub fn wrap(src: Box<dyn ImageSource>) -> Box<dyn ImageSource> {
    let Some(note) = real_names_note(src.entries()) else {
        return src;
    };
    let old = src
        .entries()
        .iter()
        .filter_map(|e| Some((source_path(&e.path)?, e.path.clone())))
        .collect();
    Box::new(RealNames {
        inner: src,
        old,
        note,
    })
}

impl RealNames {
    /// A path that exists as it is comes first (a deleted file FLOW found).
    fn path<'a>(&'a self, path: &'a str) -> &'a str {
        match self.old.get(path) {
            Some(new) if self.inner.entry(path).is_none() => new,
            _ => path,
        }
    }
}

impl ImageSource for RealNames {
    fn kind(&self) -> String {
        self.inner.kind()
    }
    fn warnings(&self) -> Vec<String> {
        let mut w = self.inner.warnings();
        w.push(self.note.clone());
        w
    }
    fn encrypted(&self) -> Vec<crypt::EncryptedVolume> {
        self.inner.encrypted()
    }
    fn carving(&self) -> Option<CarveSummary> {
        self.inner.carving()
    }
    fn volumes(&self) -> Vec<Volume> {
        self.inner.volumes()
    }
    fn entries(&self) -> &[Entry] {
        self.inner.entries()
    }
    fn empty_folders(&self) -> &[Entry] {
        self.inner.empty_folders()
    }
    fn prefixed(&self) -> Option<&prefixed::PrefixedImages> {
        self.inner.prefixed()
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        self.inner.open(self.path(path))
    }
    fn entry(&self, path: &str) -> Option<&Entry> {
        self.inner.entry(self.path(path))
    }
    fn hash_with_readers(&self, path: &str, algos: HashAlgos, readers: usize) -> Result<Hashes> {
        self.inner
            .hash_with_readers(self.path(path), algos, readers)
    }
    fn image_hash(&self) -> Result<String> {
        self.inner.image_hash()
    }
    fn allocated(&self, path: &str) -> Option<u64> {
        self.inner.allocated(self.path(path))
    }
    fn host_path(&self, path: &str) -> Option<std::path::PathBuf> {
        self.inner.host_path(self.path(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn read(src: &dyn ImageSource, p: &str) -> Vec<u8> {
        let mut v = Vec::new();
        src.open(p)
            .expect("open")
            .read_to_end(&mut v)
            .expect("read");
        v
    }

    /// A folder and archives with a real `[deleted]`: current files, no deleted ones; the path of
    /// an older case still opens them.
    #[test]
    fn real_folder_is_not_the_deleted_tree() {
        let d = tempfile::tempdir().expect("tmp");
        let root = d.path().join("live");
        std::fs::create_dir_all(root.join("[deleted]/mft")).expect("dir");
        std::fs::write(root.join("[deleted]/mft/a.txt"), b"alive").expect("a");
        std::fs::write(root.join("b.txt"), b"b").expect("b");
        let zip = d.path().join("x.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zip).expect("zip"));
        z.start_file(
            "[deleted]/mft/a.txt",
            zip::write::SimpleFileOptions::default(),
        )
        .expect("start");
        std::io::Write::write_all(&mut z, b"alive").expect("write");
        z.finish().expect("finish");
        let tar = d.path().join("x.tar");
        let mut t = tar::Builder::new(std::fs::File::create(&tar).expect("tar"));
        t.append_path_with_name(root.join("b.txt"), "b.txt")
            .expect("b");
        t.append_path_with_name(root.join("[deleted]/mft/a.txt"), "[deleted]/mft/a.txt")
            .expect("a");
        t.finish().expect("finish");
        for p in [&root, &zip, &tar] {
            let src = crate::open_image(p).expect("open");
            let e = src
                .entries()
                .iter()
                .find(|e| e.path.ends_with("a.txt"))
                .expect("a.txt");
            assert_eq!(e.path, "[[deleted]]/mft/a.txt", "{}", p.display());
            assert_eq!(
                crate::versions::locate(e).0,
                crate::versions::StateKind::Current
            );
            assert_eq!(read(src.as_ref(), &e.path), b"alive");
            assert_eq!(read(src.as_ref(), "[deleted]/mft/a.txt"), b"alive");
            assert!(src.entry("[deleted]/mft/a.txt").is_some());
            assert!(
                src.warnings().iter().any(|w| w.contains("[[deleted]]")),
                "{:?}",
                src.warnings()
            );
        }
        // Without such a name nothing changes.
        std::fs::remove_dir_all(root.join("[deleted]")).expect("rm");
        assert!(
            crate::open_image(&root)
                .expect("open")
                .warnings()
                .is_empty()
        );
    }
}
