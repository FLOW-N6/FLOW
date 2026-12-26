//! Android adb backup (`.ab`) as an [`ImageSource`].
//!
//! Layout: header `ANDROID BACKUP\n<version>\n<compressed 0|1>\n<encryption>\n`, followed by
//! a tar (a zlib stream when `1`). Encryption ≠ `none` → [`ImageError::Encrypted`].
//! The tar is unpacked once into an anonymous temp file and indexed.
//!
//! Path mapping (`<pkg>` = package name):
//!
//! | in the backup | device path |
//! | --- | --- |
//! | `apps/<pkg>/db/…` | `data/data/<pkg>/databases/…` |
//! | `apps/<pkg>/sp/…` | `data/data/<pkg>/shared_prefs/…` |
//! | `apps/<pkg>/f/…` | `data/data/<pkg>/files/…` |
//! | `apps/<pkg>/r/…` | `data/data/<pkg>/…` |
//! | `apps/<pkg>/c/…` | `data/data/<pkg>/cache/…` |
//! | `apps/<pkg>/nb/…` | `data/data/<pkg>/no_backup/…` |
//! | `apps/<pkg>/ef/…` | `storage/emulated/0/Android/data/<pkg>/files/…` |
//! | `apps/<pkg>/obb/…` | `storage/emulated/0/Android/obb/<pkg>/…` |
//! | `shared/<n>/…` | `storage/emulated/<n>/…` |
//! | otherwise (`_manifest`, `a/`, `k/`, …) | `adb-backup/<path in the backup>` |

use crate::container::archive::{Backing, TarIndex, decompress_to_temp, index_tar, open_tar_entry};
use crate::container::util::hash_files;
use crate::{Entry, ImageError, ImageSource, ReadSeek, Result};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const FMT: &str = "adb-backup";
pub const MAGIC: &[u8] = b"ANDROID BACKUP\n";

pub fn is_adb(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

/// Device path for a normalized path in the backup tar.
pub fn map_path(p: &str) -> Option<String> {
    let parts: Vec<&str> = p.split('/').collect();
    if parts.len() >= 3 && parts[0] == "shared" {
        return Some(format!(
            "storage/emulated/{}/{}",
            parts[1],
            parts[2..].join("/")
        ));
    }
    if parts.len() >= 4 && parts[0] == "apps" {
        let pkg = parts[1];
        let rest = parts[3..].join("/");
        let mapped = match parts[2] {
            "db" => Some(format!("data/data/{pkg}/databases/{rest}")),
            "sp" => Some(format!("data/data/{pkg}/shared_prefs/{rest}")),
            "f" => Some(format!("data/data/{pkg}/files/{rest}")),
            "r" => Some(format!("data/data/{pkg}/{rest}")),
            "c" => Some(format!("data/data/{pkg}/cache/{rest}")),
            "nb" => Some(format!("data/data/{pkg}/no_backup/{rest}")),
            "ef" => Some(format!(
                "storage/emulated/0/Android/data/{pkg}/files/{rest}"
            )),
            "obb" => Some(format!("storage/emulated/0/Android/obb/{pkg}/{rest}")),
            _ => None,
        };
        if mapped.is_some() {
            return mapped;
        }
    }
    Some(format!("adb-backup/{p}"))
}

pub struct AdbSource {
    backing: Backing,
    index: TarIndex,
    path: PathBuf,
}

impl AdbSource {
    pub fn open(path: &Path) -> Result<AdbSource> {
        let mut f = File::open(path)?;
        let mut head = vec![0u8; 4096];
        let n = f.read(&mut head)?;
        head.truncate(n);
        if !is_adb(&head) {
            return Err(ImageError::corrupt(FMT, "no ANDROID BACKUP header"));
        }
        let mut lines = Vec::new();
        let mut pos = 0usize;
        while lines.len() < 4 {
            let Some(nl) = head[pos..].iter().position(|b| *b == b'\n') else {
                return Err(ImageError::corrupt(FMT, "header truncated"));
            };
            lines.push(String::from_utf8_lossy(&head[pos..pos + nl]).into_owned());
            pos += nl + 1;
        }
        let (version, compressed, enc) = (&lines[1], &lines[2], &lines[3]);
        if enc != "none" {
            return Err(ImageError::Encrypted(format!(
                "adb backup with encryption {enc}"
            )));
        }
        if version.parse::<u32>().is_err() {
            return Err(ImageError::corrupt(
                FMT,
                format!("invalid version {version:?}"),
            ));
        }
        f.seek(SeekFrom::Start(pos as u64))?;
        let (tmp, note) = match compressed.as_str() {
            "1" => decompress_to_temp(flate2::read::ZlibDecoder::new(BufReader::new(f)))?,
            "0" => decompress_to_temp(f)?,
            c => {
                return Err(ImageError::corrupt(
                    FMT,
                    format!("invalid compression flag {c:?}"),
                ));
            }
        };
        let mut index = index_tar(tmp.try_clone()?, FMT, &map_path)?;
        index.notes.extend(note);
        Ok(AdbSource {
            backing: Backing::Temp(tmp),
            index,
            path: path.to_path_buf(),
        })
    }
}

impl ImageSource for AdbSource {
    fn kind(&self) -> String {
        FMT.into()
    }
    fn warnings(&self) -> Vec<String> {
        self.index.warnings()
    }
    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }
    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        open_tar_entry(&self.backing, &self.index, path)
    }
    fn image_hash(&self) -> Result<String> {
        hash_files(std::slice::from_ref(&self.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            map_path("apps/a.b/db/x.db").as_deref(),
            Some("data/data/a.b/databases/x.db")
        );
        assert_eq!(
            map_path("apps/a.b/r/app_webview/x").as_deref(),
            Some("data/data/a.b/app_webview/x")
        );
        assert_eq!(
            map_path("apps/a.b/ef/e").as_deref(),
            Some("storage/emulated/0/Android/data/a.b/files/e")
        );
        assert_eq!(
            map_path("apps/a.b/_manifest").as_deref(),
            Some("adb-backup/apps/a.b/_manifest")
        );
        assert_eq!(
            map_path("shared/0/DCIM/x").as_deref(),
            Some("storage/emulated/0/DCIM/x")
        );
    }
}
