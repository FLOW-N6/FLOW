//! Quick preview (ADR 0061): process selected files or a whole volume directly,
//! without acquiring first. The source is then the running system itself – the case is a
//! **preview**: format chain `vorschau+…`, no image hash, not reproducible.

use crate::browse::Browser;
use crate::logical::Part;
use flown6_image::{Entry, ImageError, ImageSource, ReadSeek, Result};
use std::sync::Arc;

/// Marker at the start of a preview's `image_kind` (persisted, stays German).
pub const PREVIEW_KIND: &str = "vorschau";

/// Files from one or more sources as one [`ImageSource`].
pub struct PreviewSource {
    browsers: Vec<Arc<Browser>>,
    entries: Vec<Entry>,
    /// Parallel to `entries`: (source, path in the source).
    targets: Vec<(usize, String)>,
    kind: String,
    /// Selected entries that could not be taken (`Browser::collect`), for the warnings.
    skipped: Vec<String>,
}

/// At most this many skipped entries are named one by one in the warnings.
const SKIPPED_LISTED: usize = 50;

impl PreviewSource {
    /// `open` returns the browser per source (in the UI the ones already opened).
    pub fn new(
        parts: &[Part],
        open: &mut dyn FnMut(&Part) -> std::io::Result<Arc<Browser>>,
    ) -> std::io::Result<PreviewSource> {
        let parts: Vec<&Part> = parts.iter().filter(|p| !p.paths.is_empty()).collect();
        if parts.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Preview: nothing selected",
            ));
        }
        let mut browsers = Vec::new();
        for p in &parts {
            browsers.push(open(p)?);
        }
        let names = crate::logical::part_names_for(&parts);
        let multi = parts.len() > 1;
        let mut items: Vec<(Entry, (usize, String))> = Vec::new();
        let mut all_skipped = Vec::new();
        for (i, (b, p)) in browsers.iter().zip(&parts).enumerate() {
            let mut skipped = Vec::new();
            let files = b.collect(&p.paths, &mut skipped);
            all_skipped.extend(skipped.into_iter().map(|s| {
                if multi {
                    format!("{}: {s}", names[i])
                } else {
                    s
                }
            }));
            for f in files {
                let path = if multi {
                    format!("{}/{}", names[i], f.path)
                } else {
                    f.path.clone()
                };
                if f.dir {
                    all_skipped.push(format!("{path}: empty folder"));
                    continue;
                }
                let mut e = Entry::new(path, f.size);
                e.mtime = f.mtime;
                e.atime = f.atime;
                e.ctime = f.ctime;
                e.btime = f.btime;
                e.deleted = f.deleted.clone();
                e.attributes = f.attributes;
                e.stream = f.stream.clone();
                items.push((e, (i, f.path)));
            }
        }
        items.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        items.dedup_by(|a, b| a.0.path == b.0.path);
        let mut kinds: Vec<String> = browsers.iter().map(|b| b.kind.clone()).collect();
        kinds.dedup();
        let (entries, targets) = items.into_iter().unzip();
        Ok(PreviewSource {
            browsers,
            entries,
            targets,
            kind: format!("{PREVIEW_KIND}+{}", kinds.join(",")),
            skipped: all_skipped,
        })
    }
}

impl ImageSource for PreviewSource {
    fn kind(&self) -> String {
        self.kind.clone()
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = vec![
            "Preview: read directly from the running system, not acquired – not reproducible; acquire first for analysis.".to_string(),
        ];
        for b in &self.browsers {
            w.extend(b.warnings.iter().cloned());
        }
        // Selected but not taken (unreadable folder, not found …): never silently missing.
        w.extend(
            self.skipped
                .iter()
                .take(SKIPPED_LISTED)
                .map(|s| format!("Preview: not taken: {s}")),
        );
        if self.skipped.len() > SKIPPED_LISTED {
            w.push(format!(
                "Preview: {} more selected entries not taken",
                self.skipped.len() - SKIPPED_LISTED
            ));
        }
        w
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let i = self
            .entries
            .binary_search_by(|e| e.path.as_str().cmp(path))
            .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
        let (b, p) = &self.targets[i];
        Ok(self.browsers[*b].open_file(p)?)
    }

    /// A preview has no image hash: the source is the running system.
    fn image_hash(&self) -> Result<String> {
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn preview_of_two_sources() {
        let d = tempfile::tempdir().expect("tmp");
        let a = d.path().join("a");
        let b = d.path().join("b");
        std::fs::create_dir_all(a.join("x")).expect("mkdir");
        std::fs::create_dir_all(&b).expect("mkdir");
        std::fs::write(a.join("x/1.txt"), b"eins").expect("w");
        std::fs::write(b.join("2.txt"), b"zwei").expect("w");
        let parts = vec![
            Part {
                source: a.clone(),
                paths: vec!["x".into()],
                ..Part::default()
            },
            Part {
                source: b.clone(),
                paths: vec![String::new()],
                ..Part::default()
            },
        ];
        let src = PreviewSource::new(&parts, &mut |p| {
            Ok(Arc::new(Browser::open(
                &p.source,
                None,
                None,
                &Default::default(),
            )?))
        })
        .expect("vorschau");
        assert!(src.kind().starts_with("vorschau+"));
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["a/x/1.txt", "b/2.txt"]);
        let mut s = String::new();
        src.open("b/2.txt")
            .expect("open")
            .read_to_string(&mut s)
            .expect("read");
        assert_eq!(s, "zwei");
        assert_eq!(src.image_hash().expect("hash"), "");
    }

    /// A selected entry the browser cannot take is named in the warnings, not dropped silently.
    #[test]
    fn skipped_selection_is_reported() {
        let d = tempfile::tempdir().expect("tmp");
        std::fs::write(d.path().join("1.txt"), b"eins").expect("w");
        let parts = vec![Part {
            source: d.path().to_path_buf(),
            paths: vec!["1.txt".into(), "gone.txt".into()],
            ..Part::default()
        }];
        let src = PreviewSource::new(&parts, &mut |p| {
            Ok(Arc::new(Browser::open(
                &p.source,
                None,
                None,
                &Default::default(),
            )?))
        })
        .expect("preview");
        assert_eq!(src.entries().len(), 1);
        let w = src.warnings();
        assert!(
            w.iter()
                .any(|m| m.starts_with("Preview: not taken: gone.txt")),
            "{w:?}"
        );
    }
}
