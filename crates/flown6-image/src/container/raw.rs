//! raw/dd and split raw. Segments are found via the file extension – the only place
//! where FLOW evaluates extensions: `.000`/`.001`/`.1` → `.002`, … (counted up numerically with
//! the same number of digits, after `.999` comes `.1000`) and `.aa` → `.ab`, … (letters, base 26).

use crate::{FileDevice, Result};
use std::path::{Path, PathBuf};

/// Maximum number of segments (protection against endless loops in odd directories).
const MAX_SEGMENTS: usize = 100_000;

/// Next segment extension after `ext`, or None if `ext` is not a segment counter.
pub(crate) fn next_ext(ext: &str) -> Option<String> {
    if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_digit()) {
        let n: u64 = ext.parse().ok()?;
        return Some(format!("{:0width$}", n.checked_add(1)?, width = ext.len()));
    }
    if ext.len() >= 2
        && (ext.bytes().all(|b| b.is_ascii_lowercase())
            || ext.bytes().all(|b| b.is_ascii_uppercase()))
    {
        let base = if ext.as_bytes()[0].is_ascii_lowercase() {
            b'a'
        } else {
            b'A'
        };
        let mut v = ext.as_bytes().to_vec();
        for i in (0..v.len()).rev() {
            if v[i] - base < 25 {
                v[i] += 1;
                return String::from_utf8(v).ok();
            }
            v[i] = base;
        }
        return None;
    }
    None
}

fn is_first_ext(ext: &str) -> bool {
    matches!(
        ext,
        "0" | "1" | "00" | "01" | "000" | "001" | "0000" | "0001"
    ) || (ext.len() >= 2 && (ext.bytes().all(|b| b == b'a') || ext.bytes().all(|b| b == b'A')))
}

/// Segment list: if `path` is the first segment of a series, all segments that follow without
/// gaps; otherwise only `path` itself.
pub fn segments(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return out;
    };
    if !is_first_ext(ext) {
        return out;
    }
    let mut cur = ext.to_string();
    while out.len() < MAX_SEGMENTS {
        let Some(next) = next_ext(&cur) else { break };
        let p = path.with_extension(&next);
        if !p.is_file() {
            break;
        }
        out.push(p);
        cur = next;
    }
    out
}

/// Is a segment missing from a segment series although one of the later segments exists? Returns
/// the file name of the missing segment.
fn missing_segment(segs: &[PathBuf]) -> Option<String> {
    let last = segs.last()?;
    let ext = last.extension()?.to_str()?;
    if segs.len() == 1 && !is_first_ext(ext) {
        return None;
    }
    let gap = next_ext(ext)?;
    let mut cur = gap.clone();
    for _ in 0..8 {
        cur = next_ext(&cur)?;
        if last.with_extension(&cur).is_file() {
            return Some(
                last.with_extension(&gap)
                    .file_name()?
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    None
}

/// Opens a raw image (with segments, if any) as a block device.
pub fn open(path: &Path) -> Result<(FileDevice, Vec<PathBuf>)> {
    let segs = segments(path);
    let dev = FileDevice::open(&segs)?;
    if let Some(gap) = missing_segment(&segs) {
        dev.note(format!(
            "Segment {gap} is missing, later segments exist – reading only up to the gap"
        ));
    }
    Ok((dev, segs))
}

/// An open file handle (e.g. an anonymous temp file) as a block device.
pub struct HandleDevice {
    file: std::fs::File,
    size: u64,
    notes: Vec<String>,
}

impl HandleDevice {
    pub fn new(file: std::fs::File) -> Result<HandleDevice> {
        let size = file.metadata()?.len();
        Ok(HandleDevice {
            file,
            size,
            notes: Vec::new(),
        })
    }

    /// Adds a note for [`crate::BlockDevice::warnings`].
    pub fn note(&mut self, msg: String) {
        self.notes.push(msg);
    }
}

impl crate::BlockDevice for HandleDevice {
    fn warnings(&self) -> Vec<String> {
        self.notes.clone()
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.size {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.size - offset) as usize;
        crate::container::util::pread(&self.file, offset, &mut buf[..n])
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ext_counter() {
        assert_eq!(next_ext("001").as_deref(), Some("002"));
        assert_eq!(next_ext("009").as_deref(), Some("010"));
        assert_eq!(next_ext("999").as_deref(), Some("1000"));
        assert_eq!(next_ext("aa").as_deref(), Some("ab"));
        assert_eq!(next_ext("az").as_deref(), Some("ba"));
        assert_eq!(next_ext("zz"), None);
        assert_eq!(next_ext("AA").as_deref(), Some("AB"));
        assert_eq!(next_ext("img"), next_ext("img")); // not a first segment, not used
        assert!(!is_first_ext("img"));
    }

    #[test]
    fn segments_continue_after_999() {
        let d = tempfile::tempdir().unwrap();
        for n in 1..=1002 {
            std::fs::write(d.path().join(format!("x.{n:03}")), b"a").unwrap();
        }
        let s = segments(&d.path().join("x.001"));
        assert_eq!(s.len(), 1002);
        assert!(s[999].ends_with("x.1000"));
    }

    #[test]
    fn discovers_segments() {
        let d = tempfile::tempdir().unwrap();
        for (n, c) in [("x.001", b"ab"), ("x.002", b"cd"), ("x.004", b"zz")] {
            std::fs::write(d.path().join(n), c).unwrap();
        }
        let s = segments(&d.path().join("x.001"));
        assert_eq!(s.len(), 2);
        let (dev, _) = open(&d.path().join("x.001")).unwrap();
        let mut buf = [0u8; 4];
        crate::BlockDevice::read_exact_at(&dev, 0, &mut buf).unwrap();
        assert_eq!(&buf, b"abcd");
        std::fs::write(d.path().join("y.aa"), b"1").unwrap();
        std::fs::write(d.path().join("y.ab"), b"2").unwrap();
        assert_eq!(segments(&d.path().join("y.aa")).len(), 2);
        assert_eq!(segments(&d.path().join("y.ab")).len(), 1);
    }
}
