//! A fixture folder of the catalog as an image: encoded fixtures
//! ([`flown6_catalog::fixture`]) appear under their device path with the decoded content, which
//! stays in memory (no [`ImageSource::host_path`], no copy). Only for `validate`, `sample` and
//! tests; runs over evidence open images without this layer.

use flown6_catalog::fixture::{ENCODED_SUFFIX, decode};
use flown6_image::{Entry, ImageError, ImageSource, ReadSeek, Result};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

struct FixtureImage {
    base: Box<dyn ImageSource>,
    entries: Vec<Entry>,
    decoded: BTreeMap<String, Vec<u8>>,
}

/// Opens a fixture folder; without encoded fixtures this is the plain directory image.
pub fn open_fixture(root: &Path) -> Result<Box<dyn ImageSource>> {
    with_decoded(flown6_image::open_image(root)?)
}

/// Replaces the encoded fixtures of `base` by their decoded content. An encoded file that cannot
/// be decoded, or that exists in plain form as well, is an error.
pub fn with_decoded(base: Box<dyn ImageSource>) -> Result<Box<dyn ImageSource>> {
    let mut entries = Vec::with_capacity(base.entries().len());
    let mut decoded = BTreeMap::new();
    for e in base.entries() {
        let Some(path) = e.path.strip_suffix(ENCODED_SUFFIX) else {
            entries.push(e.clone());
            continue;
        };
        let fail = |m: String| ImageError::Io(std::io::Error::other(format!("{}: {m}", e.path)));
        if base.entry(path).is_some() {
            return Err(fail("the fixture also exists in plain form".into()));
        }
        let mut raw = Vec::new();
        base.open(&e.path)?.read_to_end(&mut raw)?;
        let data = decode(&raw).map_err(|x| fail(x.to_string()))?;
        let mut entry = e.clone();
        entry.path = path.to_string();
        entry.size = data.len() as u64;
        entries.push(entry);
        decoded.insert(path.to_string(), data);
    }
    if decoded.is_empty() {
        return Ok(base);
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Box::new(FixtureImage {
        base,
        entries,
        decoded,
    }))
}

impl ImageSource for FixtureImage {
    fn kind(&self) -> String {
        self.base.kind()
    }

    fn warnings(&self) -> Vec<String> {
        self.base.warnings()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        match self.decoded.get(path) {
            Some(d) => Ok(Box::new(Cursor::new(d.as_slice()))),
            None => self.base.open(path),
        }
    }

    fn image_hash(&self) -> Result<String> {
        self.base.image_hash()
    }

    fn host_path(&self, path: &str) -> Option<PathBuf> {
        if self.decoded.contains_key(path) {
            return None;
        }
        self.base.host_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog/fixtures/WebServer/seed")
    }

    /// The encoded web shell samples appear under their device path, only in memory.
    #[test]
    fn encoded_fixtures_appear_decoded_and_stay_in_memory() {
        let img = open_fixture(&seed()).expect("open");
        let path = "var/www/html/kites/up.php";
        assert_eq!(img.entry(path).expect("entry").size, 170);
        assert!(img.host_path(path).is_none());
        assert!(
            !img.entries()
                .iter()
                .any(|e| e.path.ends_with(ENCODED_SUFFIX))
        );
        let mut data = Vec::new();
        let mut r = img.open(path).expect("open");
        r.read_to_end(&mut data).expect("read");
        assert_eq!(data.len(), 170);
        // Plain files next to them are read as before.
        let plain = "inetpub/wwwroot/kites/cmd.aspx";
        assert!(img.host_path(plain).is_some_and(|p| p.is_file()));
        // An ordinary image never decodes: the file is there as it lies on the disk.
        let raw = flown6_image::open_image(&seed()).expect("open");
        assert!(raw.entry(path).is_none());
        assert!(raw.entry(&format!("{path}{ENCODED_SUFFIX}")).is_some());
    }

    #[test]
    fn damaged_or_doubled_encoded_fixture_is_an_error() {
        let d = tempfile::tempdir().expect("tmp");
        let enc = d.path().join(format!("a.txt{ENCODED_SUFFIX}"));
        std::fs::write(&enc, "{}").expect("write");
        assert!(open_fixture(d.path()).is_err());
        std::fs::write(d.path().join("a.txt"), "x").expect("write");
        let e = open_fixture(d.path()).err().expect("error").to_string();
        assert!(e.contains("plain form"), "{e}");
    }
}
