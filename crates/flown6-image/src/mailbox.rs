//! Mail stores and messages as file containers (ADR 0085): the attachments of a PST, OST or
//! MSG appear as files under `[mail]/<path of the container file>/<folder>/<message>/<name>`,
//! so that hashes, thumbnails, documents, wrong extensions and images within images work on
//! them as on every other file. An embedded message is a directory (`… /forwarded.msg/`) with
//! its own attachments.
//!
//! The container is read through the outer image (no copy on disk). Listing walks the store
//! once; reading an attachment opens the store again and fetches it by message and attachment
//! node (PST) or storage path (MSG). The last attachment read is kept, because a run opens
//! the same file several times in a row (signature, hash, thumbnail).

use crate::block::BlockReader;
use crate::{BlockDevice, Entry, ImageError, ImageSource, ReadSeek, Result, finalize_entries};
use flown6_mail::{Format, Locator, mapi};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Root for files from mail containers.
pub const MAIL_DIR: &str = "[mail]";
/// Error text of [`MailboxSource::open_with`] after a cancellation.
pub const CANCELLED: &str = "Cancelled";

/// Extensions of mail containers.
pub const MAIL_EXT: &[&str] = &["pst", "ost", "msg"];

/// Path of an attachment from a mail container.
pub fn mail_path(container: &str, inner: &str) -> String {
    format!("{MAIL_DIR}/{container}/{inner}")
}

/// Bytes shared between the cache and a reader.
struct Shared(Arc<Vec<u8>>);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// The attachments of one PST/OST/MSG.
pub struct MailboxSource {
    dev: Arc<dyn BlockDevice>,
    format: Format,
    entries: Vec<Entry>,
    locators: HashMap<String, Locator>,
    warnings: Vec<String>,
    last: Mutex<Option<(String, Arc<Vec<u8>>)>>,
}

impl MailboxSource {
    /// Lists the attachments of the container on `dev`. `None` if it is not a mail container.
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Option<MailboxSource>> {
        MailboxSource::open_with(dev, None, &mut |_| {})
    }

    /// Like [`MailboxSource::open`]. Walking a large store takes a while (seconds per GB):
    /// `on_items` receives the number of items read so far, about once a second; once `cancel`
    /// is set the walk stops and the result is an error ([`CANCELLED`]).
    pub fn open_with(
        dev: Arc<dyn BlockDevice>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        on_items: &mut dyn FnMut(u64),
    ) -> Result<Option<MailboxSource>> {
        let mut r = BlockReader::new(dev.clone());
        let Some(format) = flown6_mail::detect(&mut r) else {
            return Ok(None);
        };
        let mut entries = Vec::new();
        let mut locators = HashMap::new();
        let mut items = 0u64;
        let mut stopped = false;
        let mut last = std::time::Instant::now();
        let summary = flown6_mail::walk(Box::new(r), format, &mut |item| {
            items += 1;
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                stopped = true;
                return false;
            }
            if last.elapsed() >= std::time::Duration::from_secs(1) {
                last = std::time::Instant::now();
                on_items(items);
            }
            for a in &item.attachments {
                let (Some(size), Some(loc)) = (a.size, a.locator.clone()) else {
                    continue;
                };
                let Some(path) = crate::normalize_path(&a.path) else {
                    continue;
                };
                entries.push(Entry {
                    path: path.clone(),
                    size,
                    mtime: a.props.unix_time(mapi::LAST_MODIFICATION_TIME),
                    ctime: None,
                    atime: None,
                    btime: a.props.unix_time(mapi::CREATION_TIME),
                    // A number, as file systems give one: PST message node and attachment
                    // node (unique in the store), MSG the running number of the attachment.
                    inode: Some(match &loc {
                        Locator::Pst {
                            message,
                            attachment,
                        } => ((u64::from(*message) << 32) | u64::from(*attachment)).to_string(),
                        Locator::Msg { .. } => (entries.len() + 1).to_string(),
                    }),
                    deleted: None,
                    attributes: None,
                    stream: None,
                    recorded_size: None,
                    local_times: 0,
                    millis: [0; 4],
                    fn_times: None,
                });
                locators.insert(path, loc);
            }
            true
        })
        .map_err(|e| ImageError::corrupt(kind_name(format), e.to_string()))?;
        if stopped {
            return Err(ImageError::Io(std::io::Error::other(CANCELLED)));
        }
        let mut warnings = Vec::new();
        if summary.error_count > 0 {
            warnings.push(format!(
                "{} item(s) not readable{}",
                summary.error_count,
                summary
                    .errors
                    .first()
                    .map(|e| format!(", e.g. {e}"))
                    .unwrap_or_default()
            ));
        }
        if summary.partial_count > 0 {
            warnings.push(format!(
                "{} item(s) only partly readable (attachments, recipients or properties missing){}",
                summary.partial_count,
                summary
                    .partial
                    .first()
                    .map(|e| format!(", e.g. {e}"))
                    .unwrap_or_default()
            ));
        }
        Ok(Some(MailboxSource {
            dev,
            format,
            entries: finalize_entries(entries),
            locators,
            warnings,
            last: Mutex::new(None),
        }))
    }
}

fn kind_name(f: Format) -> &'static str {
    match f {
        Format::Pst => "pst",
        Format::Msg => "msg",
    }
}

impl ImageSource for MailboxSource {
    fn kind(&self) -> String {
        kind_name(self.format).to_string()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        if let Ok(last) = self.last.lock()
            && let Some((p, data)) = last.as_ref()
            && p == path
        {
            return Ok(Box::new(Cursor::new(Shared(data.clone()))));
        }
        let loc = self
            .locators
            .get(path)
            .ok_or_else(|| ImageError::NotFound(path.to_string()))?;
        let data = flown6_mail::attachment_data(Box::new(BlockReader::new(self.dev.clone())), loc)
            .map_err(|e| ImageError::corrupt(kind_name(self.format), format!("{path}: {e}")))?;
        let data = Arc::new(data);
        if let Ok(mut last) = self.last.lock() {
            *last = Some((path.to_string(), data.clone()));
        }
        Ok(Box::new(Cursor::new(Shared(data))))
    }

    fn image_hash(&self) -> Result<String> {
        let mut r = BlockReader::new(self.dev.clone());
        Ok(crate::hash::hash_reader(&mut r)?.sha256)
    }
}

/// A single file given as the source (a `.pst`, `.ost` or `.msg` on its own, or a OneNote
/// `.one`/`.onetoc2`): one entry, the file name. The container in it is opened like any file in
/// an image.
pub struct SingleFileSource {
    path: PathBuf,
    kind: &'static str,
    entries: Vec<Entry>,
}

impl SingleFileSource {
    pub fn open(path: &Path, kind: &'static str) -> Result<SingleFileSource> {
        let meta = std::fs::metadata(path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("source.{kind}"));
        // The mail container layer goes by extension; a renamed store (`export.bin`, `.ost`
        // given as `.pst` is fine) gets the extension of its content appended.
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        let name = if ext
            .as_deref()
            .is_some_and(|e| MAIL_EXT.contains(&e) || e == kind)
        {
            name
        } else {
            format!("{name}.{kind}")
        };
        let secs = |t: std::io::Result<std::time::SystemTime>| {
            t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
        };
        Ok(SingleFileSource {
            path: path.to_path_buf(),
            kind,
            entries: vec![Entry {
                path: crate::normalize_path(&name).unwrap_or_else(|| format!("source.{kind}")),
                size: meta.len(),
                mtime: secs(meta.modified()),
                ctime: None,
                atime: secs(meta.accessed()),
                btime: secs(meta.created()),
                inode: None,
                deleted: None,
                attributes: None,
                stream: None,
                recorded_size: None,
                local_times: 0,
                millis: [0; 4],
                fn_times: None,
            }],
        })
    }
}

impl ImageSource for SingleFileSource {
    fn kind(&self) -> String {
        self.kind.to_string()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        if self.entries.first().is_some_and(|e| e.path == path) {
            Ok(Box::new(std::fs::File::open(&self.path)?))
        } else {
            Err(ImageError::NotFound(path.to_string()))
        }
    }

    fn image_hash(&self) -> Result<String> {
        crate::container::util::hash_files(std::slice::from_ref(&self.path))
    }

    fn host_path(&self, path: &str) -> Option<PathBuf> {
        self.entries
            .first()
            .is_some_and(|e| e.path == path)
            .then(|| self.path.clone())
    }
}
