//! OneNote sections as file containers (ADR 0092): files attached to pages and pictures stored
//! in a section (`.one`) appear as files under
//! `[onenote]/<path of the section>/<page number> <title>/<name>`, so hashes, thumbnails,
//! documents, wrong extensions and images within images work on them as on every other file.
//! Stored files no page references any more are under `…/unreferenced/`.
//!
//! The section is read through the outer image once while it is listed; afterwards only the
//! offset and length of each file are kept and reading one reads exactly that range.

use crate::{BlockDevice, Entry, ImageError, ImageSource, ReadSeek, Result, finalize_entries};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

/// Root for files from OneNote sections.
pub const ONENOTE_DIR: &str = "[onenote]";
/// Extensions of OneNote sections.
pub const ONENOTE_EXT: &[&str] = &["one"];
/// Larger sections are not listed (the whole file is read into memory once).
pub const MAX_SECTION: u64 = 1 << 30;

/// Path of an embedded file of a section.
pub fn onenote_path(container: &str, inner: &str) -> String {
    format!("{ONENOTE_DIR}/{container}/{inner}")
}

/// The embedded files of one section.
pub struct OneNoteSource {
    dev: Arc<dyn BlockDevice>,
    entries: Vec<Entry>,
    ranges: HashMap<String, (u64, u64)>,
    warnings: Vec<String>,
}

impl OneNoteSource {
    /// Lists the files of the section on `dev`. `None` if it is not a OneNote section.
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Option<OneNoteSource>> {
        let size = dev.size();
        let mut head = [0u8; 64];
        if size < 1024 || read_exact_at(dev.as_ref(), 0, &mut head).is_err() {
            return Ok(None);
        }
        match flown6_onenote::detect(&head) {
            Some((flown6_onenote::Kind::Section, false)) => {}
            _ => return Ok(None),
        }
        if size > MAX_SECTION {
            return Err(ImageError::corrupt(
                "onenote",
                format!("section larger than {MAX_SECTION} bytes, embedded files not listed"),
            ));
        }
        let mut data = vec![0u8; size as usize];
        read_exact_at(dev.as_ref(), 0, &mut data)?;
        let doc = flown6_onenote::parse(&data)
            .map_err(|e| ImageError::corrupt("onenote", e.to_string()))?;
        let mut entries = Vec::new();
        let mut ranges = HashMap::new();
        for (f, path) in doc.files.iter().zip(doc.file_paths()) {
            let (Some(path), Some(off), Some(len)) = (path, f.offset, f.size) else {
                continue;
            };
            let Some(path) = crate::normalize_path(&path) else {
                continue;
            };
            let page = f
                .page
                .and_then(|n| doc.pages.iter().find(|p| p.number == n));
            entries.push(Entry {
                path: path.clone(),
                size: len,
                // The page's last change: a file has no time of its own in a section.
                mtime: page.and_then(|p| p.modified),
                ctime: None,
                atime: None,
                btime: None,
                inode: None,
                deleted: None,
                attributes: None,
                stream: None,
                recorded_size: None,
                local_times: 0,
                millis: [0; 4],
                fn_times: None,
            });
            ranges.insert(path, (off, len));
        }
        let mut warnings = doc.warnings.clone();
        warnings.truncate(10);
        Ok(Some(OneNoteSource {
            dev,
            entries: finalize_entries(entries),
            ranges,
            warnings,
        }))
    }
}

fn read_exact_at(dev: &dyn BlockDevice, mut off: u64, buf: &mut [u8]) -> std::io::Result<()> {
    let mut n = 0;
    while n < buf.len() {
        match dev.read_at(off, &mut buf[n..])? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            k => {
                n += k;
                off += k as u64;
            }
        }
    }
    Ok(())
}

impl ImageSource for OneNoteSource {
    fn kind(&self) -> String {
        "onenote".to_string()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let &(off, len) = self
            .ranges
            .get(path)
            .ok_or_else(|| ImageError::NotFound(path.to_string()))?;
        let len = usize::try_from(len)
            .map_err(|_| ImageError::corrupt("onenote", format!("{path}: too large")))?;
        let mut data = vec![0u8; len];
        read_exact_at(self.dev.as_ref(), off, &mut data)?;
        Ok(Box::new(Cursor::new(data)))
    }

    fn image_hash(&self) -> Result<String> {
        let mut r = crate::block::BlockReader::new(self.dev.clone());
        Ok(crate::hash::hash_reader(&mut r)?.sha256)
    }
}
