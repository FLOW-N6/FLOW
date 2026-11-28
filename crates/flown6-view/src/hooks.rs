//! Bindings to the image: raw data of the source row (engine) and media fallback.
//!
//! Both functions are the **only** places where the viewer touches the image.

use flown6_catalog::Description;
use flown6_image::ImageSource;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Raw data of the source row for the source panel (for SQLite the original row via `source_ref`,
/// for plist/json the subtree, for file a hex window at the file start) – via the engine.
/// `description` comes with its SHA-256: kept answers in `cache` are reused only for the same
/// description content.
pub fn raw_source(
    image: Option<&dyn ImageSource>,
    catalog_root: Option<&Path>,
    description: Option<(&Description, &str)>,
    source_file_path: &str,
    source_ref: &str,
    cache: &flown6_engine::raw::RawCache,
) -> Value {
    match (image, description) {
        (None, _) => {
            json!({ "available": false, "reason": "No image specified (flowN6 view … --image <path>)." })
        }
        (Some(_), None) => {
            json!({ "available": false, "reason": "The description file in the case file is not readable." })
        }
        (Some(img), Some((d, sha))) => {
            let root = catalog_root.unwrap_or_else(|| Path::new("."));
            flown6_engine::raw::raw_source_cached(
                img,
                root,
                d,
                sha,
                source_file_path,
                source_ref,
                cache,
            )
        }
    }
}

/// Location of a media item in the image: path of the source file and (for carved media)
/// `offset`/`length`.
#[derive(Debug, Clone)]
pub struct MediaLocation {
    pub path: String,
    pub offset: Option<i64>,
    pub length: Option<i64>,
    /// Size of the media item as the case recorded it (`media.size`). An item without a carved
    /// region whose source file has a different size is embedded in that file (a blob in a
    /// database row): reading the whole file can never match its hash.
    pub size: Option<i64>,
}

impl MediaLocation {
    /// The item is not the whole source file although no carved region is recorded: the image
    /// states a file size other than the recorded item size. Such an item is embedded in the file
    /// (a blob in a row, an attachment); it has to be re-read from the row, not from the file.
    pub fn embedded_in_file(&self, image: &dyn ImageSource) -> bool {
        if matches!((self.offset, self.length), (Some(o), Some(l)) if o >= 0 && l >= 0) {
            return false;
        }
        let Some(size) = self.size.and_then(|n| u64::try_from(n).ok()) else {
            return false;
        };
        image.entry(&self.path).is_some_and(|e| e.size != size)
    }
}

/// Look up the location from `media.source_file_id` (briefly, under the case DB lock).
pub fn media_location(conn: &Connection, sha256: &str) -> Option<MediaLocation> {
    conn.query_row(
        "SELECT s.path, m.offset, m.length, m.size FROM media m JOIN source_files s ON s.id = m.source_file_id WHERE m.sha256 = ?1",
        [sha256],
        |r| {
            Ok(MediaLocation {
                path: r.get(0)?,
                offset: r.get(1)?,
                length: r.get(2)?,
                size: r.get(3)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// Read a media item from the image (second source after the media store). Reads the source file
/// of the location (for carved media only `offset`/`length`) and checks the SHA-256; if it does
/// not match, nothing is delivered. Needs no case DB lock.
pub fn media_from_image(
    image: Option<&dyn ImageSource>,
    loc: &MediaLocation,
    sha256: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let image = image?;
    if loc.embedded_in_file(image) {
        return None;
    }
    let mut f = image.open(&loc.path).ok()?;
    let mut data = vec![];
    match (loc.offset, loc.length) {
        (Some(o), Some(l)) if o >= 0 && l >= 0 => {
            if l as u64 > max_bytes {
                return None;
            }
            f.seek(SeekFrom::Start(o as u64)).ok()?;
            f.take(l as u64).read_to_end(&mut data).ok()?;
        }
        _ => {
            f.take(max_bytes.saturating_add(1))
                .read_to_end(&mut data)
                .ok()?;
            if data.len() as u64 > max_bytes {
                return None;
            }
        }
    }
    let got = flown6_catalog::hex(&Sha256::digest(&data));
    (got == sha256).then_some(data)
}
