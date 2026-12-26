//! iTunes/Finder backup (iOS) as an [`ImageSource`].
//!
//! Detection: directory with `Manifest.db` (iOS ≥ 10, SQLite table `Files`),
//! `Manifest.mbdb` (iOS 5–9, binary format) or `Manifest.plist`. If `IsEncrypted` is set in
//! `Manifest.plist`, the backup is rejected as [`ImageError::Encrypted`].
//! Files are stored as `<xx>/<fileID>` (iOS ≥ 10) or `<fileID>` (older); `fileID` is
//! SHA-1 of `<domain>-<relativePath>`.
//!
//! Mapping domain → device path:
//!
//! | Domain | Device path |
//! | --- | --- |
//! | `HomeDomain` | `private/var/mobile` |
//! | `CameraRollDomain`, `MediaDomain` | `private/var/mobile` |
//! | `AppDomain-<bundle>` | `private/var/mobile/Containers/Data/Application/<bundle>` |
//! | `AppDomainGroup-<group>` | `private/var/mobile/Containers/Shared/AppGroup/<group>` |
//! | `AppDomainPlugin-<plugin>` | `private/var/mobile/Containers/Data/PluginKitPlugin/<plugin>` |
//! | `SysContainerDomain-<x>` | `private/var/containers/Data/System/<x>` |
//! | `SysSharedContainerDomain-<x>` | `private/var/containers/Shared/SystemGroup/<x>` |
//! | `WirelessDomain` | `private/var/wireless` |
//! | `SystemPreferencesDomain` | `private/var/preferences` |
//! | `RootDomain` | `private/var/root` |
//! | `KeychainDomain` | `private/var/Keychains` |
//! | `ManagedPreferencesDomain` | `private/var/Managed Preferences` |
//! | `DatabaseDomain` | `private/var/db` |
//! | `HealthDomain` | `private/var/mobile/Library` |
//! | others | `unmapped-domains/<domain>` |
//!
//! For AppDomain paths the device has a UUID instead of the bundle ID; the backup only knows
//! the bundle ID. `image_hash` is the same as for a directory (sorted list
//! `path sha256` over all files of the backup folder).

use crate::directory::DirectorySource;
use crate::{Entry, ImageError, ImageSource, ReadSeek, Result, normalize_path};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const FMT: &str = "itunes-backup";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

/// Is `dir` an iTunes/Finder backup?
pub fn is_backup_dir(dir: &Path) -> bool {
    ["Manifest.db", "Manifest.mbdb", "Manifest.plist"]
        .iter()
        .any(|n| dir.join(n).is_file())
}

/// Device path for domain and relative path; None if the path would leave the image.
pub fn map_domain(domain: &str, rel: &str) -> Option<String> {
    const FIXED: &[(&str, &str)] = &[
        ("HomeDomain", "private/var/mobile"),
        ("CameraRollDomain", "private/var/mobile"),
        ("MediaDomain", "private/var/mobile"),
        ("WirelessDomain", "private/var/wireless"),
        ("SystemPreferencesDomain", "private/var/preferences"),
        ("RootDomain", "private/var/root"),
        ("KeychainDomain", "private/var/Keychains"),
        (
            "ManagedPreferencesDomain",
            "private/var/Managed Preferences",
        ),
        ("DatabaseDomain", "private/var/db"),
        ("HealthDomain", "private/var/mobile/Library"),
    ];
    const PREFIXED: &[(&str, &str)] = &[
        (
            "AppDomainGroup-",
            "private/var/mobile/Containers/Shared/AppGroup",
        ),
        (
            "AppDomainPlugin-",
            "private/var/mobile/Containers/Data/PluginKitPlugin",
        ),
        (
            "AppDomain-",
            "private/var/mobile/Containers/Data/Application",
        ),
        ("SysContainerDomain-", "private/var/containers/Data/System"),
        (
            "SysSharedContainerDomain-",
            "private/var/containers/Shared/SystemGroup",
        ),
    ];
    // The relative path must not leave the target.
    let rel = normalize_path(rel)?;
    let base = if let Some((_, b)) = FIXED.iter().find(|(d, _)| *d == domain) {
        b.to_string()
    } else if let Some((p, b)) = PREFIXED.iter().find(|(p, _)| domain.starts_with(p)) {
        let name = normalize_path(&domain[p.len()..]).filter(|n| !n.contains('/'))?;
        format!("{b}/{name}")
    } else {
        let d = normalize_path(domain).filter(|n| !n.contains('/'))?;
        format!("unmapped-domains/{d}")
    };
    let path = format!("{base}/{rel}");
    Some(crate::versions::real_path(&path, None).unwrap_or(path))
}

fn valid_file_id(id: &str) -> bool {
    (2..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub struct ItunesSource {
    root: PathBuf,
    entries: Vec<Entry>,
    /// Parallel to `entries`: file in the backup folder.
    files: Vec<PathBuf>,
    /// Backup from an archive: unpacked folder (lives as long as the source) and the archive
    /// whose hash counts as the image hash.
    unpacked: Option<(tempfile::TempDir, PathBuf)>,
    /// Notes (e.g. damaged `Manifest.plist`), ADR 0065.
    warnings: Vec<String>,
}

/// Folder of an iTunes backup in an archive (zip/tar): `Manifest.plist` next to `Manifest.db`
/// or `Manifest.mbdb`, and at least half of the entries are below it. `entries` must be sorted
/// by path (as [`ImageSource::entries`] returns them).
pub fn backup_prefix(entries: &[Entry]) -> Option<String> {
    entries.iter().find_map(|e| {
        let pre = e.path.strip_suffix("Manifest.plist")?;
        if !(pre.is_empty() || pre.ends_with('/')) {
            return None;
        }
        // `entries` is sorted by path: binary searches instead of a scan (with two string
        // allocations per entry) for every `Manifest.plist` in a full file system.
        let has = |p: String| entries.binary_search_by(|x| x.path.cmp(&p)).is_ok();
        if !(has(format!("{pre}Manifest.db")) || has(format!("{pre}Manifest.mbdb"))) {
            return None;
        }
        let lo = entries.partition_point(|x| x.path.as_str() < pre);
        let under = entries[lo..]
            .iter()
            .take_while(|x| x.path.starts_with(pre))
            .count();
        (under * 2 >= entries.len()).then(|| pre.to_string())
    })
}

/// iTunes backup from an archive: first check `Manifest.plist` (encrypted → error, without
/// unpacking), then unpack the backup folder into a temp directory and read it like a folder.
pub fn open_in_archive(
    src: &dyn ImageSource,
    prefix: &str,
    archive: &Path,
) -> Result<ItunesSource> {
    let mut plist = Vec::new();
    src.open(&format!("{prefix}Manifest.plist"))?
        .read_to_end(&mut plist)?;
    // Damaged Manifest.plist (ADR 0065): only a note; whether the backup is encrypted
    // is then shown by Manifest.db.
    let v = plist::Value::from_reader(std::io::Cursor::new(&plist))
        .unwrap_or(plist::Value::Boolean(false));
    if v.as_dictionary()
        .and_then(|d| d.get("IsEncrypted"))
        .and_then(|b| b.as_boolean())
        == Some(true)
    {
        return Err(ImageError::Encrypted(
            "encrypted iTunes/Finder backup in the archive (IsEncrypted) – password required"
                .into(),
        ));
    }
    let tmp = tempfile::tempdir()?;
    // The backup is the exhibit itself: its size does not count against the run's temp budget,
    // but unpacking stops at the free-space reserve of the temp folder (an archive whose entries
    // state huge sizes must not fill the disk), [`flown6_guard::temp`].
    let lease = flown6_guard::temp::container_lease();
    // Damaged entries (CRC error, truncated archive) are left out and reported, the rest
    // of the backup stays readable.
    let mut bad: Vec<String> = Vec::new();
    for e in src.entries() {
        let Some(rel) = e.path.strip_prefix(prefix) else {
            continue;
        };
        // `:` (drive prefix `C:…`; on Windows it replaces the temp directory when joining paths)
        // does not occur in a backup folder: never unpack outside of it.
        if rel.is_empty() || rel.contains(':') || rel.split('/').any(|c| c == ".." || c.is_empty())
        {
            continue;
        }
        let dst = tmp.path().join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let copied = src.open(&e.path).and_then(|mut r| {
            let w = std::fs::File::create(&dst)?;
            lease.copy(&mut r, w)?;
            Ok(())
        });
        if let Err(err) = copied {
            // Never keep a partial copy: it would be read as the complete file.
            let _ = std::fs::remove_file(&dst);
            if let ImageError::Io(io) = &err
                && flown6_guard::temp::is_temp_error(io)
            {
                return Err(err);
            }
            if bad.len() < 20 {
                bad.push(format!("{rel}: {err}"));
            } else if bad.len() == 20 {
                bad.push("…".into());
            }
        }
    }
    let mut s = ItunesSource::open(tmp.path())?;
    if !bad.is_empty() {
        s.warnings.push(format!(
            "damaged entries of the backup left out: {}",
            bad.join("; ")
        ));
    }
    s.unpacked = Some((tmp, archive.to_path_buf()));
    Ok(s)
}

/// Timestamps from the NSKeyedArchiver `MBFile` blob.
fn blob_times(blob: &[u8], e: &mut Entry) {
    let Ok(v) = plist::Value::from_reader(std::io::Cursor::new(blob)) else {
        return;
    };
    let Some(objs) = v
        .as_dictionary()
        .and_then(|d| d.get("$objects"))
        .and_then(|o| o.as_array())
    else {
        return;
    };
    let Some(d) = objs
        .iter()
        .filter_map(|o| o.as_dictionary())
        .find(|d| d.contains_key("LastModified"))
    else {
        return;
    };
    let int = |k: &str| {
        d.get(k).and_then(|v| {
            v.as_signed_integer()
                .or_else(|| v.as_unsigned_integer().and_then(|u| i64::try_from(u).ok()))
        })
    };
    e.mtime = int("LastModified");
    e.btime = int("Birth");
    e.ctime = int("LastStatusChange");
}

fn read_manifest_plist(root: &Path) -> Result<Option<String>> {
    let p = root.join("Manifest.plist");
    if !p.is_file() {
        return Ok(None);
    }
    let v = match plist::Value::from_file(&p) {
        Ok(v) => v,
        Err(e) => {
            return Ok(Some(format!(
                "Manifest.plist damaged ({e}); continuing with Manifest.db"
            )));
        }
    };
    if v.as_dictionary()
        .and_then(|d| d.get("IsEncrypted"))
        .and_then(|b| b.as_boolean())
        == Some(true)
    {
        return Err(ImageError::Encrypted(
            "encrypted iTunes/Finder backup (IsEncrypted)".into(),
        ));
    }
    Ok(None)
}

impl ItunesSource {
    pub fn open(root: &Path) -> Result<ItunesSource> {
        let mut warnings: Vec<String> = read_manifest_plist(root)?.into_iter().collect();
        // (device path, entry without path, file)
        let mut items: Vec<(Entry, PathBuf)> = Vec::new();
        let mut missing = Missing::default();
        if root.join("Manifest.db").is_file() {
            read_manifest_db(root, &mut items, &mut missing, &mut warnings)?;
        } else if root.join("Manifest.mbdb").is_file() {
            read_mbdb(root, &mut items, &mut missing, &mut warnings)?;
        } else {
            return Err(corrupt("neither Manifest.db nor Manifest.mbdb present"));
        }
        if missing.count > 0 {
            warnings.push(format!(
                "iTunes backup: {} file(s) listed in the manifest are missing in the backup folder (e.g. {})",
                missing.count,
                missing.examples.join("; ")
            ));
        }
        if let Some(w) =
            crate::container::archive::keep_duplicates(&mut items, "iTunes backup", false)
        {
            warnings.push(w);
        }
        let (entries, files) = items.into_iter().unzip();
        Ok(ItunesSource {
            root: root.to_path_buf(),
            entries,
            files,
            unpacked: None,
            warnings,
        })
    }
}

/// Files that the manifest lists but whose content is not in the backup folder.
#[derive(Default)]
struct Missing {
    count: usize,
    /// The first ones as `domain/path`.
    examples: Vec<String>,
}

impl Missing {
    fn add(&mut self, domain: &str, rel: &str) {
        self.count += 1;
        if self.examples.len() < 3 {
            self.examples.push(format!("{domain}/{rel}"));
        }
    }
}

fn push_item(
    root: &Path,
    items: &mut Vec<(Entry, PathBuf)>,
    missing: &mut Missing,
    file_id: &str,
    domain: &str,
    rel: &str,
    mut e: Entry,
) {
    if !valid_file_id(file_id) {
        missing.add(domain, rel);
        return;
    }
    let Some(path) = map_domain(domain, rel) else {
        return;
    };
    let candidates = [root.join(&file_id[..2]).join(file_id), root.join(file_id)];
    // One `lstat` per candidate (symlinks are not followed); its size is the file size.
    let Some((disk, size)) = candidates.into_iter().find_map(|p| {
        let m = p.symlink_metadata().ok().filter(|m| m.is_file())?;
        Some((p, m.len()))
    }) else {
        missing.add(domain, rel);
        return;
    };
    e.size = size;
    e.path = path;
    e.inode = Some(file_id.to_string());
    items.push((e, disk));
}

/// Reads `Manifest.db`. Damage in the middle of the database (ADR 0065) only costs the rows
/// behind it.
fn read_manifest_db(
    root: &Path,
    items: &mut Vec<(Entry, PathBuf)>,
    missing: &mut Missing,
    warnings: &mut Vec<String>,
) -> Result<()> {
    // Open a copy: SQLite never touches the original. A write-ahead log next to it
    // (`Manifest.db-wal`, e.g. a backup copied while the backup service still ran) holds
    // committed rows not yet in the main file: copy it (and `-shm`; SQLite rebuilds a stale
    // one) along, so the copy reads the same state the device's SQLite would. The copy is opened
    // read-write so that SQLite may recover the log into it; the original stays untouched.
    // The copies count against the temp-space budget.
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("Manifest.db");
    let lease = flown6_guard::temp::container_lease();
    lease.copy(
        &mut File::open(root.join("Manifest.db"))?,
        &File::create(&db)?,
    )?;
    for side in ["-wal", "-shm"] {
        let from = root.join(format!("Manifest.db{side}"));
        if from.symlink_metadata().is_ok_and(|m| m.is_file()) {
            lease.copy(
                &mut File::open(&from)?,
                &File::create(tmp.path().join(format!("Manifest.db{side}")))?,
            )?;
        }
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| corrupt(format!("Manifest.db: {e}")))?;
    // `Files` comes from the evidence and may be a view: functions in the schema only if
    // harmless, and nothing writes (as for every database from an image).
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")
        .map_err(|e| corrupt(format!("Manifest.db: {e}")))?;
    let mut stmt = conn
        .prepare("SELECT fileID, domain, relativePath, flags, file FROM Files")
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::NotADatabase => {
                ImageError::Encrypted(
                    "Manifest.db is not a readable SQLite database (encrypted backup?)".into(),
                )
            }
            e => corrupt(format!("Manifest.db: {e}")),
        })?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<Vec<u8>>>(4)?,
            ))
        })
        .map_err(|e| corrupt(format!("Manifest.db: {e}")))?;
    let mut bad: Option<(usize, String)> = None;
    for row in rows {
        // After an error of the database itself there are no further rows.
        let row = match row {
            Ok(r) => r,
            Err(e) => {
                bad.get_or_insert_with(|| (0, e.to_string())).0 += 1;
                continue;
            }
        };
        let (Some(id), Some(domain), Some(rel), flags, blob) = row else {
            continue;
        };
        if flags.unwrap_or(1) != 1 {
            continue; // 2 = directory, 4 = symlink
        }
        let mut e = Entry::new(String::new(), 0);
        if let Some(b) = blob {
            blob_times(&b, &mut e);
        }
        push_item(root, items, missing, &id, &domain, &rel, e);
    }
    if let Some((n, why)) = bad {
        if items.is_empty() {
            return Err(corrupt(format!("Manifest.db: {why}")));
        }
        warnings.push(format!(
            "Manifest.db damaged ({n} read error(s), first: {why}) – further files of the backup may be missing"
        ));
    }
    Ok(())
}

/// Reads `Manifest.mbdb` (iOS 5–9); if it is truncated, the records up to there.
fn read_mbdb(
    root: &Path,
    items: &mut Vec<(Entry, PathBuf)>,
    missing: &mut Missing,
    warnings: &mut Vec<String>,
) -> Result<()> {
    use sha1::{Digest, Sha1};
    let data = std::fs::read(root.join("Manifest.mbdb"))?;
    if !data.starts_with(b"mbdb\x05\x00") {
        return Err(corrupt("Manifest.mbdb without signature"));
    }
    let mut p = 6usize;
    fn string(d: &[u8], p: &mut usize) -> Option<Option<Vec<u8>>> {
        let n = u16::from_be_bytes(d.get(*p..*p + 2)?.try_into().ok()?);
        *p += 2;
        if n == 0xFFFF {
            return Some(None);
        }
        let s = d.get(*p..*p + n as usize)?.to_vec();
        *p += n as usize;
        Some(Some(s))
    }
    fn num<const N: usize>(d: &[u8], p: &mut usize) -> Option<[u8; N]> {
        let v: [u8; N] = d.get(*p..*p + N)?.try_into().ok()?;
        *p += N;
        Some(v)
    }
    while p < data.len() {
        let rec = (|| {
            let domain = string(&data, &mut p)?.unwrap_or_default();
            let path = string(&data, &mut p)?.unwrap_or_default();
            for _ in 0..3 {
                string(&data, &mut p)?; // link target, data hash, key
            }
            let mode = u16::from_be_bytes(num::<2>(&data, &mut p)?);
            num::<8>(&data, &mut p)?; // inode (the file ID is used instead)
            num::<8>(&data, &mut p)?; // uid, gid
            let mtime = u32::from_be_bytes(num::<4>(&data, &mut p)?);
            let atime = u32::from_be_bytes(num::<4>(&data, &mut p)?);
            let ctime = u32::from_be_bytes(num::<4>(&data, &mut p)?);
            let size = u64::from_be_bytes(num::<8>(&data, &mut p)?);
            num::<1>(&data, &mut p)?; // protection class
            let props = num::<1>(&data, &mut p)?[0];
            for _ in 0..props {
                string(&data, &mut p)?;
                string(&data, &mut p)?;
            }
            Some((domain, path, mode, mtime, atime, ctime, size))
        })();
        let Some((domain, path, mode, mtime, atime, ctime, size)) = rec else {
            let why = format!("Manifest.mbdb truncated at byte {p}");
            if items.is_empty() {
                return Err(corrupt(why));
            }
            warnings.push(format!("{why} – further files of the backup are missing"));
            break;
        };
        if mode & 0xF000 != 0x8000 {
            continue;
        }
        let domain = String::from_utf8_lossy(&domain).into_owned();
        let path = String::from_utf8_lossy(&path).into_owned();
        let id = crate::hash::hex(&Sha1::digest(format!("{domain}-{path}").as_bytes()));
        let mut e = Entry::new(String::new(), size);
        e.mtime = Some(mtime as i64);
        e.atime = Some(atime as i64);
        e.ctime = Some(ctime as i64);
        push_item(root, items, missing, &id, &domain, &path, e);
    }
    Ok(())
}

impl ImageSource for ItunesSource {
    fn kind(&self) -> String {
        "itunes-backup".into()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let i = self
            .entries
            .binary_search_by(|x| x.path.as_str().cmp(path))
            .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
        Ok(Box::new(File::open(&self.files[i])?))
    }

    fn image_hash(&self) -> Result<String> {
        if let Some((_, archive)) = &self.unpacked {
            return crate::container::util::hash_files(std::slice::from_ref(archive));
        }
        DirectorySource::open(&self.root)?.image_hash()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_in_archive_prefix() {
        let mk = |p: &str| Entry {
            path: p.into(),
            ..Entry::default()
        };
        // Sorted by path, as `entries()` returns them.
        let e = [
            mk("abc/00/00aa"),
            mk("abc/Manifest.db"),
            mk("abc/Manifest.plist"),
            mk("other.txt"),
        ];
        assert_eq!(backup_prefix(&e).as_deref(), Some("abc/"));
        let e = [mk("00/00aa"), mk("Manifest.db"), mk("Manifest.plist")];
        assert_eq!(backup_prefix(&e).as_deref(), Some(""));
        // Only a small part of the archive: not a backup archive.
        let mut e = vec![mk("x/Manifest.db"), mk("x/Manifest.plist")];
        e.extend((0..10).map(|i| mk(&format!("y/{i}"))));
        assert_eq!(backup_prefix(&e), None);
        assert_eq!(backup_prefix(&[mk("x/Manifest.plist")]), None);
    }

    /// Rows committed only to `Manifest.db-wal` (not yet checkpointed) are listed too.
    #[test]
    fn manifest_wal_is_read() {
        let src = tempfile::tempdir().expect("tmp");
        let root = tempfile::tempdir().expect("tmp");
        let conn = rusqlite::Connection::open(src.path().join("Manifest.db")).expect("db");
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE Files (fileID TEXT, domain TEXT, relativePath TEXT, flags INTEGER,
                                 file BLOB);
             INSERT INTO Files VALUES ('aa11', 'HomeDomain', 'Library/a.db', 1, NULL);",
        )
        .expect("sql");
        // Copy while the connection is open: the row is only in the -wal.
        for f in ["Manifest.db", "Manifest.db-wal", "Manifest.db-shm"] {
            let from = src.path().join(f);
            if from.exists() {
                std::fs::copy(&from, root.path().join(f)).expect("copy");
            }
        }
        assert!(root.path().join("Manifest.db-wal").exists());
        drop(conn);
        std::fs::create_dir(root.path().join("aa")).expect("dir");
        std::fs::write(root.path().join("aa").join("aa11"), b"x").expect("file");
        let mut items = Vec::new();
        let (mut missing, mut warnings) = (Missing::default(), Vec::new());
        read_manifest_db(root.path(), &mut items, &mut missing, &mut warnings).expect("read");
        assert!(missing.count == 0 && warnings.is_empty());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0.path, "private/var/mobile/Library/a.db");
        // The original folder is unchanged (no new files, WAL still there).
        assert!(root.path().join("Manifest.db-wal").exists());
    }

    /// A truncated `Manifest.mbdb` and missing content files only cost the files concerned.
    #[test]
    fn truncated_mbdb_keeps_the_rest() {
        use sha1::{Digest, Sha1};
        let root = tempfile::tempdir().expect("tmp");
        let mut db = b"mbdb\x05\x00".to_vec();
        for name in ["a.txt", "b.txt", "c.txt"] {
            for s in ["HomeDomain", name] {
                db.extend((s.len() as u16).to_be_bytes());
                db.extend(s.as_bytes());
            }
            db.extend([0xFF; 6]);
            db.extend(0x8180u16.to_be_bytes());
            db.extend([0; 16 + 12 + 8 + 2]);
            if name != "b.txt" {
                let id = crate::hash::hex(&Sha1::digest(format!("HomeDomain-{name}")));
                std::fs::write(root.path().join(id), name).expect("file");
            }
        }
        std::fs::write(root.path().join("Manifest.mbdb"), &db[..db.len() - 5]).expect("db");
        let s = ItunesSource::open(root.path()).expect("open");
        let got: Vec<&str> = s.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(got, ["private/var/mobile/a.txt"]);
        let w = s.warnings();
        assert!(w.iter().any(|w| w.contains("truncated at byte")), "{w:?}");
        assert!(
            w.iter()
                .any(|w| w.contains("1 file(s) listed") && w.contains("HomeDomain/b.txt")),
            "{w:?}"
        );
    }

    #[test]
    fn domains() {
        assert_eq!(
            map_domain("HomeDomain", "Library/SMS/sms.db").as_deref(),
            Some("private/var/mobile/Library/SMS/sms.db")
        );
        assert_eq!(
            map_domain("AppDomain-net.whatsapp.WhatsApp", "Documents/x").as_deref(),
            Some(
                "private/var/mobile/Containers/Data/Application/net.whatsapp.WhatsApp/Documents/x"
            )
        );
        assert_eq!(map_domain("AppDomain-../x", "a"), None);
        assert_eq!(map_domain("HomeDomain", "../etc/passwd"), None);
        assert_eq!(
            map_domain("Foo", "a").as_deref(),
            Some("unmapped-domains/Foo/a")
        );
    }
}
