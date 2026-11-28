//! Several images under path prefixes (case with several exhibits, ADR 0033).
//!
//! The case index lists the files of each exhibit under `<id>/…`. This image forwards
//! every path to the exhibit's image (without the prefix). The images are only opened on first
//! access: so a case opens immediately, even if an image is slow to read (E01 with
//! file system) or currently missing.
//!
//! Opening an image fully also reads its shadow copies and the disk images inside it (on a
//! large Windows image one minute instead of five seconds). Single files (raw source, media)
//! are first looked up in a *light* opening without both; only paths that are not there open
//! the image fully.

use crate::crypt::Keys;
use crate::{Entry, ImageError, ImageSource, ReadSeek, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

type Opened = OnceLock<Option<Box<dyn ImageSource>>>;

struct Part {
    prefix: String,
    path: PathBuf,
    image: Opened,
    /// Without shadow copies and images in the image; for single files.
    light: Opened,
    /// A background opening ([`PrefixedImages::prepare_in_background`]) was started.
    preparing: AtomicBool,
    error: Mutex<Option<String>>,
}

pub struct PrefixedImages {
    keys: Keys,
    parts: Vec<Arc<Part>>,
    entries: OnceLock<Vec<Entry>>,
}

impl PrefixedImages {
    /// `parts`: (prefix, path of the image). Prefixes without `/`.
    pub fn new(parts: Vec<(String, PathBuf)>, keys: Keys) -> PrefixedImages {
        PrefixedImages {
            keys,
            parts: parts
                .into_iter()
                .map(|(prefix, path)| {
                    Arc::new(Part {
                        prefix,
                        path,
                        image: OnceLock::new(),
                        light: OnceLock::new(),
                        preparing: AtomicBool::new(false),
                        error: Mutex::new(None),
                    })
                })
                .collect(),
            entries: OnceLock::new(),
        }
    }

    /// Prefixes of the exhibits, in order.
    pub fn prefixes(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().map(|p| p.prefix.as_str())
    }

    /// Image of one exhibit (paths without the prefix), opened on first access; `None` if the
    /// prefix is unknown or the image is missing or unreadable (then in [`ImageSource::warnings`]).
    /// Unlike [`ImageSource::entries`] this touches no other exhibit.
    pub fn part_image(&self, prefix: &str) -> Option<&dyn ImageSource> {
        self.image(self.part(prefix)?)
    }

    /// Is the image of the exhibit that `path` lies in already open (or `path` in none)?
    /// Opening enumerates the whole file system of the image (seconds to minutes).
    pub fn is_open(&self, path: &str) -> bool {
        let prefix = path.split('/').next().unwrap_or_default();
        self.part(prefix).is_none_or(|p| p.image.get().is_some())
    }

    /// Can `path` be read without opening an image (or is it in none)?
    pub fn is_ready(&self, path: &str) -> bool {
        let Some((prefix, rest)) = path.split_once('/') else {
            return true;
        };
        let Some(p) = self.part(prefix) else {
            return true;
        };
        p.image.get().is_some()
            || p.light
                .get()
                .is_some_and(|l| l.as_ref().is_some_and(|l| l.entry(rest).is_some()))
    }

    /// Opens what reading `path` needs (blocks; seconds to minutes).
    pub fn prepare(&self, path: &str) {
        let _ = self.route(path);
    }

    /// Opens the light image of the exhibit `path` lies in on a background thread (once per
    /// exhibit), so that a later read of a single file finds it open.
    pub fn prepare_in_background(&self, path: &str) {
        let prefix = path.split('/').next().unwrap_or_default();
        let Some(p) = self.parts.iter().find(|p| p.prefix == prefix) else {
            return;
        };
        if p.image.get().is_some() || p.preparing.swap(true, Ordering::Relaxed) {
            return;
        }
        let (p, keys) = (p.clone(), self.keys.clone());
        let _ = std::thread::Builder::new()
            .name("flown6-prepare".into())
            .spawn(move || {
                light(&p, &keys);
            });
    }

    fn part(&self, prefix: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.prefix == prefix).map(|p| &**p)
    }

    fn image<'a>(&'a self, p: &'a Part) -> Option<&'a dyn ImageSource> {
        p.image
            .get_or_init(|| match crate::open_image_with(&p.path, &self.keys) {
                Ok(i) => Some(i),
                Err(e) => {
                    *p.error.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(format!("{}: {e}", p.prefix));
                    None
                }
            })
            .as_deref()
    }

    /// Light image of the exhibit (see the module docs); `None` if it cannot be opened (the
    /// full opening then reports the error).
    fn light<'a>(&'a self, p: &'a Part) -> Option<&'a dyn ImageSource> {
        light(p, &self.keys)
    }

    /// Image and the path inside it for a path with prefix: the full image if it is open,
    /// otherwise the light one if the path is in it, otherwise the full one.
    fn route<'s, 'p>(&'s self, path: &'p str) -> Option<(&'s dyn ImageSource, &'p str)> {
        let (prefix, rest) = path.split_once('/')?;
        let part = self.part(prefix)?;
        if part.image.get().is_none()
            && let Some(l) = self.light(part)
            && l.entry(rest).is_some()
        {
            return Some((l, rest));
        }
        Some((self.image(part)?, rest))
    }
}

fn light<'a>(p: &'a Part, keys: &Keys) -> Option<&'a dyn ImageSource> {
    p.light
        .get_or_init(|| {
            let opts = crate::OpenOptions {
                keys: keys.clone(),
                skip_snapshots: true,
                skip_nested: true,
                ..Default::default()
            };
            crate::open_image_opts(&p.path, &opts, &mut |_| {}).ok()
        })
        .as_deref()
}

impl ImageSource for PrefixedImages {
    fn kind(&self) -> String {
        "fall".into()
    }

    fn prefixed(&self) -> Option<&PrefixedImages> {
        Some(self)
    }

    fn warnings(&self) -> Vec<String> {
        self.parts
            .iter()
            .filter_map(|p| p.error.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .collect()
    }

    fn volumes(&self) -> Vec<crate::Volume> {
        let mut v = Vec::new();
        for p in &self.parts {
            if let Some(img) = self.image(p) {
                v.extend(img.volumes().into_iter().map(|mut x| {
                    x.location = if x.location.is_empty() {
                        p.prefix.clone()
                    } else {
                        format!("{}/{}", p.prefix, x.location)
                    };
                    x
                }));
            }
        }
        v
    }

    /// All files of all images with prefix; assembled once, on the first call.
    fn entries(&self) -> &[Entry] {
        self.entries.get_or_init(|| {
            let mut all = vec![];
            for p in &self.parts {
                if let Some(img) = self.image(p) {
                    all.extend(img.entries().iter().map(|e| {
                        let mut e = e.clone();
                        e.path = format!("{}/{}", p.prefix, e.path);
                        e
                    }));
                }
            }
            crate::finalize_entries(all)
        })
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match self.route(path) {
            Some((img, rest)) => img.open(rest),
            None => Err(ImageError::NoSuchFile(path.into())),
        }
    }

    /// Entry of the exhibit image; its path is the one without the prefix.
    fn entry(&self, path: &str) -> Option<&Entry> {
        let (img, rest) = self.route(path)?;
        img.entry(rest)
    }

    fn image_hash(&self) -> Result<String> {
        Err(ImageError::Unsupported(
            "hash over several images; per exhibit in the case file".into(),
        ))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let (img, rest) = self.route(path)?;
        img.allocated(rest)
    }

    fn host_path(&self, path: &str) -> Option<PathBuf> {
        let (img, rest) = self.route(path)?;
        img.host_path(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_by_prefix() {
        let a = tempfile::tempdir().expect("a");
        let b = tempfile::tempdir().expect("b");
        std::fs::create_dir_all(a.path().join("data")).expect("dir");
        std::fs::write(a.path().join("data/x.txt"), b"aaa").expect("x");
        std::fs::write(b.path().join("y.txt"), b"bb").expect("y");
        let img = PrefixedImages::new(
            vec![
                ("A1".into(), a.path().to_path_buf()),
                ("B".into(), b.path().to_path_buf()),
                ("C".into(), a.path().join("missing")),
            ],
            Keys::default(),
        );
        assert_eq!(img.entry("A1/data/x.txt").map(|e| e.size), Some(3));
        assert_eq!(img.entry("B/y.txt").map(|e| e.size), Some(2));
        assert!(img.entry("A1/y.txt").is_none());
        assert!(img.entry("C/y.txt").is_none());
        let mut s = String::new();
        std::io::Read::read_to_string(&mut img.open("B/y.txt").expect("open"), &mut s)
            .expect("read");
        assert_eq!(s, "bb");
        let paths: Vec<&str> = img.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["A1/data/x.txt", "B/y.txt"]);
        assert_eq!(img.warnings().len(), 1, "missing image reported");
        let p = img.prefixed().expect("fall");
        assert_eq!(p.prefixes().collect::<Vec<_>>(), ["A1", "B", "C"]);
        assert_eq!(p.part_image("B").map(|i| i.entries().len()), Some(1));
        assert!(p.part_image("C").is_none() && p.part_image("D").is_none());
    }

    #[test]
    fn single_files_from_the_light_image() {
        let a = tempfile::tempdir().expect("a");
        std::fs::write(a.path().join("x.txt"), b"aaa").expect("x");
        let img = PrefixedImages::new(vec![("A1".into(), a.path().to_path_buf())], Keys::default());
        assert!(!img.is_ready("A1/x.txt"));
        assert!(img.is_ready("Z/x.txt"), "path in no exhibit");
        img.prepare_in_background("A1/x.txt");
        let t = std::time::Instant::now();
        while !img.is_ready("A1/x.txt") {
            assert!(t.elapsed().as_secs() < 30, "background opening");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!img.is_open("A1/x.txt"), "only the light image");
        assert!(!img.is_ready("A1/missing.txt"));
        assert_eq!(img.entry("A1/x.txt").map(|e| e.size), Some(3));
        assert!(!img.is_open("A1/x.txt"));
        assert!(img.entry("A1/missing.txt").is_none());
        assert!(img.is_open("A1/x.txt"), "missing path opens the full image");
    }
}
