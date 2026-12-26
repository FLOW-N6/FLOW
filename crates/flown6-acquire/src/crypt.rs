//! Encrypted sources (ADR 0023): detect, unlock with a known key and read as a
//! decrypted source – the whole disk with the same partition table, only the
//! unlocked volumes are replaced by their plaintext.

use crate::source::{Source, SourceInfo};
use flown6_image::BlockDevice;
use flown6_image::crypt::{DecryptedDisk, EncryptedVolume, Found, Keys, scan};
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::Arc;

/// Which images are created when the source contains encrypted volumes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decrypt {
    /// Only the image of the source as it is (encrypted).
    #[default]
    None,
    /// Only the decrypted image.
    Only,
    /// Both: first the encrypted image, then the decrypted one from it.
    Both,
}

impl Decrypt {
    pub fn parse(s: &str) -> Option<Decrypt> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" | "no" | "nein" | "encrypted" | "verschluesselt" => Decrypt::None,
            "only" | "decrypted" | "entschluesselt" => Decrypt::Only,
            "both" | "beide" | "beides" => Decrypt::Both,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Decrypt::None => "none",
            Decrypt::Only => "only",
            Decrypt::Both => "both",
        }
    }
}

/// A [`Source`] as block device for the readers from `flown6-image` (aligned to sectors, with a
/// block cache); one type for browsing and for decryption.
pub use crate::browse::SourceDevice;

/// The decrypted view of a source.
pub struct DecryptedSource {
    info: SourceInfo,
    inner: Arc<SourceDevice>,
    view: DecryptedDisk,
    /// Decrypted volumes (start, end) on the source.
    volumes: Vec<(u64, u64)>,
}

/// Marks a note about unreadable ranges inside a decrypted volume.
pub(crate) const DAMAGE_IN_VOLUME: &str = "inside a decrypted volume";

impl DecryptedSource {
    pub fn set_path(&mut self, path: String) {
        self.info.path = path;
    }
}

impl Source for DecryptedSource {
    fn info(&self) -> &SourceInfo {
        &self.info
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.view.read_exact_at(offset, buf)
    }

    fn reopen(&mut self) -> io::Result<()> {
        self.inner.with(|s| s.reopen())
    }

    fn set_direct(&mut self, direct: bool) {
        self.inner.with(|s| s.set_direct(direct));
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = self.inner.with(|s| s.warnings());
        let hit = |(o, l): &&(u64, u64)| {
            self.volumes
                .iter()
                .any(|(s, e)| *o < *e && o.saturating_add(*l) > *s)
        };
        let ranges = self.inner.with(|s| s.damaged_ranges());
        let n = ranges.iter().filter(hit).count();
        if n > 0 {
            w.push(format!(
                "{n} unreadable range(s) of the source lie {DAMAGE_IN_VOLUME}: the data there is meaningless, not zeros"
            ));
        }
        w
    }

    /// Only ranges outside the decrypted volumes: inside, offsets and content differ from the
    /// source (see [`DecryptedSource::warnings`]).
    fn damaged_ranges(&self) -> Vec<crate::util::BadRange> {
        let mut out = Vec::new();
        for (o, l) in self.inner.with(|s| s.damaged_ranges()) {
            let (mut pos, end) = (o, o.saturating_add(l));
            for (s, e) in &self.volumes {
                if *s >= end || *e <= pos {
                    continue;
                }
                if *s > pos {
                    out.push((pos, s - pos));
                }
                pos = pos.max(*e);
            }
            if pos < end {
                out.push((pos, end - pos));
            }
        }
        out
    }
}

/// Searches a source for encrypted volumes and unlocks them with `keys`.
pub fn scan_source(
    src: Box<dyn Source>,
    keys: &Keys,
) -> io::Result<(Arc<SourceDevice>, Vec<Found>)> {
    let dev = Arc::new(SourceDevice::new(src));
    let as_block: Arc<dyn BlockDevice> = dev.clone();
    let found = scan(&as_block, keys).map_err(|e| io::Error::other(e.to_string()))?;
    Ok((dev, found))
}

/// Like [`scan_source`], but an error while searching (damaged disk, unreadable
/// partition table) prevents nothing: the source is kept, the error comes back as a note.
pub fn scan_source_lenient(
    src: Box<dyn Source>,
    keys: &Keys,
) -> (Arc<SourceDevice>, Vec<Found>, Option<String>) {
    let dev = Arc::new(SourceDevice::new(src));
    let as_block: Arc<dyn BlockDevice> = dev.clone();
    match scan(&as_block, keys) {
        Ok(found) => (dev, found, None),
        Err(e) => (dev, Vec::new(), Some(e.to_string())),
    }
}

/// Only the descriptions (without devices), e.g. for the UI.
pub fn volumes(found: &[Found]) -> Vec<EncryptedVolume> {
    found.iter().map(|f| f.volume.clone()).collect()
}

/// Builds the decrypted source; `None` if no volume is unlocked.
pub fn decrypted_source(dev: Arc<SourceDevice>, found: &[Found]) -> Option<DecryptedSource> {
    let base: Arc<dyn BlockDevice> = dev.clone();
    let view = DecryptedDisk::new(base, found);
    if view.unlocked() == 0 {
        return None;
    }
    let mut info = dev.info();
    info.path = format!("{} (decrypted)", info.path);
    let mut volumes: Vec<(u64, u64)> = found
        .iter()
        .filter(|f| f.device.is_some())
        .map(|f| (f.volume.start, f.volume.start.saturating_add(f.volume.len)))
        .collect();
    volumes.sort_unstable();
    Some(DecryptedSource {
        info,
        inner: dev,
        view,
        volumes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Damaged(SourceInfo);

    impl Source for Damaged {
        fn info(&self) -> &SourceInfo {
            &self.0
        }
        fn read_at(&mut self, _offset: u64, buf: &mut [u8]) -> io::Result<()> {
            buf.fill(0);
            Ok(())
        }
        fn warnings(&self) -> Vec<String> {
            vec!["chunk missing".into()]
        }
        fn damaged_ranges(&self) -> Vec<crate::util::BadRange> {
            vec![(0, 512), (3584, 1024), (9000, 100)]
        }
    }

    /// Damage of the source reaches the report of the decrypted image; inside a decrypted
    /// volume it is not called zeros.
    #[test]
    fn damage_of_the_source_is_passed_on() {
        let inner = Arc::new(SourceDevice::new(Box::new(Damaged(SourceInfo {
            size: 16384,
            sector_size: 512,
            ..SourceInfo::default()
        }))));
        let base: Arc<dyn BlockDevice> = inner.clone();
        let mut d = DecryptedSource {
            info: inner.info(),
            inner,
            view: DecryptedDisk::new(base, &[]),
            volumes: vec![(4096, 8192)],
        };
        assert_eq!(d.damaged_ranges(), [(0, 512), (3584, 512), (9000, 100)]);
        let w = d.warnings();
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[1].contains(DAMAGE_IN_VOLUME));
        d.volumes.clear();
        assert_eq!(d.warnings(), ["chunk missing"]);
    }
}
