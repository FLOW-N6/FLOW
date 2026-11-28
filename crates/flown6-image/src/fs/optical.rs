//! Optical media: ISO 9660 (with Joliet/Rock Ridge) and UDF on the same device.
//!
//! UDF bridge discs (DVD-Video, many burning programs) carry both file systems, which mostly
//! point to the same data. The main tree is UDF; files only ISO 9660 knows (different
//! data area or different size) additionally appear under `[iso9660]/…` (ADR 0026, item 3).
//! Deleted entries, boot images and secondary namespaces of the ISO reader (`[deleted]/…`,
//! `[boot]/…`, `[joliet]/…`) stay at the top level.

use super::{FileSystem, iso9660, udf};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::HashSet;
use std::sync::Arc;

/// Prefix for files that only occur in the ISO 9660 tree of a UDF bridge disc.
pub(crate) const ISO_PREFIX: &str = "[iso9660]";

pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    let udf = udf::probe(dev, head)?;
    // A broken ISO next to a readable UDF does not prevent the UDF.
    let iso = match iso9660::probe(dev, head) {
        Ok(f) => f,
        Err(e) if udf.is_none() => return Err(e),
        Err(_) => None,
    };
    Ok(match (udf, iso) {
        (Some(u), Some(i)) => Some(Box::new(Bridge::new(u, i))),
        (Some(u), None) => Some(u),
        (None, Some(i)) => Some(i),
        (None, None) => None,
    })
}

/// UDF main tree plus the files only visible in ISO 9660.
struct Bridge {
    udf: Box<dyn FileSystem>,
    iso: Box<dyn FileSystem>,
    entries: Vec<Entry>,
    /// Parallel to `entries`: (true = ISO, path in the respective file system).
    targets: Vec<(bool, String)>,
}

impl Bridge {
    fn new(udf: Box<dyn FileSystem>, iso: Box<dyn FileSystem>) -> Bridge {
        let mut pairs: Vec<(Entry, (bool, String))> = udf
            .entries()
            .iter()
            .map(|e| (e.clone(), (false, e.path.clone())))
            .collect();
        let by_data: HashSet<(u64, u64)> = udf
            .entries()
            .iter()
            .filter_map(|e| Some((udf.data_offset(&e.path)?, e.size)))
            .collect();
        let by_path: HashSet<(&str, u64)> = udf
            .entries()
            .iter()
            .map(|e| (e.path.as_str(), e.size))
            .collect();
        for e in iso.entries() {
            let same = match iso.data_offset(&e.path) {
                // Empty files often have no data area; then the path counts.
                Some(off) if e.size > 0 => by_data.contains(&(off, e.size)),
                _ => by_path.contains(&(e.path.as_str(), e.size)),
            };
            if same {
                continue;
            }
            let mut out = e.clone();
            // `[deleted]/…`, `[boot]/…`, `[joliet]/…` etc. stay at the top level.
            if !e.path.starts_with('[') {
                out.path = format!("{ISO_PREFIX}/{}", e.path);
            }
            pairs.push((out, (true, e.path.clone())));
        }
        pairs.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        pairs.dedup_by(|a, b| a.0.path == b.0.path);
        let (entries, targets) = pairs.into_iter().unzip();
        Bridge {
            udf,
            iso,
            entries,
            targets,
        }
    }

    fn target(&self, path: &str) -> Option<(&dyn FileSystem, &str)> {
        let i = self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .ok()?;
        let (iso, inner) = &self.targets[i];
        let fs = if *iso { &*self.iso } else { &*self.udf };
        Some((fs, inner.as_str()))
    }
}

impl FileSystem for Bridge {
    fn kind(&self) -> &'static str {
        "udf,iso9660"
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let (fs, inner) = self
            .target(path)
            .ok_or_else(|| ImageError::NoSuchFile(path.to_string()))?;
        fs.open(inner)
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let (fs, inner) = self.target(path)?;
        fs.allocated(inner)
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let (fs, inner) = self.target(path)?;
        fs.data_offset(inner)
    }

    /// Identifiers of the UDF volume, gaps filled from the ISO 9660 volume (volume identifier).
    fn volume_info(&self) -> super::VolumeInfo {
        let (u, i) = (self.udf.volume_info(), self.iso.volume_info());
        super::VolumeInfo {
            label: u.label.or(i.label),
            serial: u.serial.or(i.serial),
            uuid: u.uuid.or(i.uuid),
        }
    }

    /// Notes from both readers (skipped damaged areas), without repetitions.
    fn warnings(&self) -> Vec<String> {
        let mut out = self.udf.warnings();
        for w in self.iso.warnings() {
            if !out.contains(&w) {
                out.push(w);
            }
        }
        out
    }
}
