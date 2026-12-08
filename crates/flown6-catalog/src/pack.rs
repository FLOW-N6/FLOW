//! Packed catalog (ADR 0093): the catalog as one file `catalog.zip` in place of the folder
//! `catalog/`. Nothing is unpacked to disk: the archive is read into memory once (per file state)
//! and every catalog file is served from there under the virtual path
//! `<archive>/<path in the catalog>`. [`read`] and [`read_to_string`] take such a path or a real
//! one, so the callers (description files, `.ksy`) need not know which kind of catalog they have.
//!
//! Only what a run needs is kept: `fixtures/`, `truth/` and `verification/` are skipped (their
//! long device paths are the reason a catalog is shipped packed; `validate` needs a folder).
//! Limits guard against a prepared archive: number of entries, size per file and in total.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// File name under which a packed catalog is looked for next to the program.
pub const PACK_NAME: &str = "catalog.zip";

const MAX_ENTRIES: usize = 100_000;
const MAX_FILE: u64 = 16 << 20;
const MAX_TOTAL: u64 = 256 << 20;
/// Parts of a catalog a run does not need; not read from the archive.
const SKIPPED: [&str; 3] = ["fixtures/", "truth/", "verification/"];

/// The files of a packed catalog, by their path in the catalog (`/` separated).
#[derive(Debug, Default)]
pub struct Pack {
    files: BTreeMap<String, Vec<u8>>,
}

impl Pack {
    pub fn get(&self, rel: &str) -> Option<&[u8]> {
        self.files.get(rel).map(Vec::as_slice)
    }

    /// Does the archive hold description files (`descriptions/…`)?
    pub fn has_descriptions(&self) -> bool {
        self.files
            .range("descriptions/".to_string()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with("descriptions/"))
    }

    /// Paths of all description files (`descriptions/**/*.yaml|yml`).
    pub fn description_files(&self) -> Vec<&str> {
        self.files
            .keys()
            .filter(|k| {
                k.starts_with("descriptions/") && (k.ends_with(".yaml") || k.ends_with(".yml"))
            })
            .map(String::as_str)
            .collect()
    }
}

/// Is `root` a packed catalog by its looks (a file named `*.zip`)? The content is checked on
/// [`open`].
pub fn is_pack(root: &Path) -> bool {
    root.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        && root.is_file()
}

/// Is `root` a catalog: a folder with `descriptions/` or a packed catalog with description files?
pub fn is_catalog(root: &Path) -> bool {
    if is_pack(root) {
        return open(root).is_ok_and(|p| p.has_descriptions());
    }
    root.join("descriptions").is_dir()
}

type Cached = (u64, Option<SystemTime>, Arc<Pack>);

fn cache() -> &'static Mutex<HashMap<PathBuf, Cached>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Cached>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The packed catalog at `path`, read once per state of the file (size and modification time).
pub fn open(path: &Path) -> io::Result<Arc<Pack>> {
    let md = std::fs::metadata(path)?;
    let state = (md.len(), md.modified().ok());
    {
        let c = cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((len, modified, pack)) = c.get(path)
            && (*len, *modified) == state
        {
            return Ok(pack.clone());
        }
    }
    let pack = Arc::new(read_pack(path)?);
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf(), (state.0, state.1, pack.clone()));
    Ok(pack)
}

fn invalid(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

fn read_pack(path: &Path) -> io::Result<Pack> {
    let file = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(io::BufReader::new(file))
        .map_err(|e| invalid(format!("not a readable ZIP ({e})")))?;
    if zip.len() > MAX_ENTRIES {
        return Err(invalid("too many entries for a catalog"));
    }
    let mut files = BTreeMap::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut e = zip
            .by_index(i)
            .map_err(|e| invalid(format!("entry {i} not readable ({e})")))?;
        if e.is_dir() {
            continue;
        }
        let Some(name) = e.name().ok().and_then(|n| clean_name(&n)) else {
            return Err(invalid("entry with a path outside the catalog"));
        };
        if skipped(&name) {
            continue;
        }
        let mut data = Vec::new();
        (&mut e).take(MAX_FILE + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_FILE {
            return Err(invalid(format!("{name}: too large for a catalog file")));
        }
        total += data.len() as u64;
        if total > MAX_TOTAL {
            return Err(invalid("catalog too large"));
        }
        files.insert(name, data);
    }
    Ok(Pack {
        files: strip_top_folder(files),
    })
}

/// `fixtures/…` and the like, at the top or below one top folder (`catalog/fixtures/…`).
fn skipped(name: &str) -> bool {
    let below = match name.split_once('/') {
        Some((top, rest)) if top != "descriptions" => rest,
        _ => "",
    };
    SKIPPED
        .iter()
        .any(|s| name.starts_with(s) || below.starts_with(s))
}

/// `/` separated, no empty, `.` or `..` parts, no root and no drive.
fn clean_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains(':') {
        return None;
    }
    let parts: Vec<&str> = name
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return None;
    }
    Some(parts.join("/"))
}

/// An archive made of the folder itself (`catalog/descriptions/…`) counts like one made of its
/// content: one common top folder is dropped if `descriptions/` is only found below it.
fn strip_top_folder(files: BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    if files.keys().any(|k| k.starts_with("descriptions/")) {
        return files;
    }
    let Some(top) = files
        .keys()
        .next()
        .and_then(|k| k.split_once('/'))
        .map(|(t, _)| format!("{t}/"))
    else {
        return files;
    };
    if !files.keys().all(|k| k.starts_with(&top))
        || !files
            .keys()
            .any(|k| k[top.len()..].starts_with("descriptions/"))
    {
        return files;
    }
    files
        .into_iter()
        .map(|(k, v)| (k[top.len()..].to_string(), v))
        .collect()
}

/// The packed catalog above `path` and the path inside it, if an ancestor is one.
fn locate(path: &Path) -> Option<(PathBuf, String)> {
    path.ancestors().skip(1).find(|a| is_pack(a)).and_then(|a| {
        let rel = path.strip_prefix(a).ok()?;
        let parts: Vec<_> = rel
            .components()
            .map(|c| match c {
                std::path::Component::Normal(p) => p.to_str(),
                _ => None,
            })
            .collect::<Option<_>>()?;
        Some((a.to_path_buf(), parts.join("/")))
    })
}

/// Reads a catalog file: a real file, or one inside a packed catalog
/// (`<catalog.zip>/<path in the catalog>`).
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(b) => Ok(b),
        Err(e) => match locate(path) {
            Some((pack, rel)) => open(&pack)?.get(&rel).map(<[u8]>::to_vec).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "not in the packed catalog")
            }),
            None => Err(e),
        },
    }
}

/// Is `path` a file: a real one, or one inside a packed catalog?
pub fn is_file(path: &Path) -> bool {
    path.is_file()
        || locate(path).is_some_and(|(pack, rel)| open(&pack).is_ok_and(|p| p.get(&rel).is_some()))
}

/// Like [`read`], as UTF-8 text.
pub fn read_to_string(path: &Path) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|_| invalid("not UTF-8"))
}

/// Size and modification time of the packed catalog, for change detection.
pub fn stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let md = std::fs::metadata(path).ok()?;
    Some((md.len(), md.modified().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(path: &Path, files: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).expect("create"));
        for (name, data) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .expect("entry");
            z.write_all(data).expect("write");
        }
        z.finish().expect("finish");
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("flown6-pack-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("mkdir");
        d
    }

    #[test]
    fn files_are_read_by_virtual_path_and_fixtures_skipped() {
        let d = temp("read");
        let p = d.join("catalog.zip");
        zip_of(
            &p,
            &[
                ("descriptions/windows/a/x.yaml", b"id: x"),
                ("formats/x.ksy", b"meta: {}"),
                ("fixtures/a/seed/file.bin", b"123"),
                ("truth/a/seed/truth.jsonl", b"{}"),
            ],
        );
        assert!(is_pack(&p) && is_catalog(&p));
        let pack = open(&p).expect("open");
        assert_eq!(pack.description_files(), ["descriptions/windows/a/x.yaml"]);
        assert!(pack.get("fixtures/a/seed/file.bin").is_none());
        assert!(pack.get("truth/a/seed/truth.jsonl").is_none());
        assert_eq!(
            read_to_string(&p.join("formats").join("x.ksy")).expect("ksy"),
            "meta: {}"
        );
        let missing = read(&p.join("formats").join("y.ksy")).expect_err("missing");
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn archive_of_the_folder_itself_and_changed_file() {
        let d = temp("top");
        let p = d.join("catalog.zip");
        zip_of(
            &p,
            &[
                ("catalog/descriptions/a.yaml", b"1"),
                ("catalog/formats/x.ksy", b"k"),
            ],
        );
        assert_eq!(
            open(&p).expect("open").get("descriptions/a.yaml"),
            Some(&b"1"[..])
        );
        // Another state of the file (size) is read again, not served from the cache.
        zip_of(
            &p,
            &[
                ("descriptions/a.yaml", b"22"),
                ("descriptions/b.yaml", b"3"),
            ],
        );
        let pack = open(&p).expect("open");
        assert_eq!(pack.get("descriptions/a.yaml"), Some(&b"22"[..]));
        assert_eq!(pack.description_files().len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The official catalog, packed, loads to the same descriptions and the same content hash
    /// (which covers the `.ksy` files) as the folder.
    #[test]
    fn packed_official_catalog_equals_the_folder() {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).expect("read_dir").flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
        let mut files = Vec::new();
        for part in ["descriptions", "formats", "schema"] {
            walk(&root.join(part), &mut files);
        }
        let d = temp("official");
        let p = d.join("catalog.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).expect("create"));
        for f in &files {
            let rel = f.strip_prefix(&root).expect("rel");
            let name = rel.to_string_lossy().replace('\\', "/");
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .expect("entry");
            z.write_all(&std::fs::read(f).expect("read"))
                .expect("write");
        }
        z.finish().expect("finish");
        let folder = crate::Catalog::load(&root).expect("folder");
        let packed = crate::Catalog::load(&p).expect("packed");
        let ids = |c: &crate::Catalog| -> Vec<(String, String)> {
            c.descriptions
                .iter()
                .map(|d| (d.desc.id.clone(), d.sha256.clone()))
                .collect()
        };
        assert!(!packed.descriptions.is_empty());
        assert_eq!(ids(&packed), ids(&folder));
        assert_eq!(packed.content_hash(), folder.content_hash());
        assert_eq!(
            packed.version(),
            format!("content:{}", folder.content_hash())
        );
        assert!(
            packed
                .descriptions
                .iter()
                .all(|d| d.root(&packed.root) == p)
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn paths_outside_and_non_catalogs_are_refused() {
        let d = temp("bad");
        let p = d.join("catalog.zip");
        zip_of(&p, &[("../evil.yaml", b"x")]);
        assert!(open(&p).is_err());
        let q = d.join("other.zip");
        zip_of(&q, &[("readme.txt", b"x")]);
        assert!(is_pack(&q) && !is_catalog(&q));
        let r = d.join("broken.zip");
        std::fs::write(&r, b"not a zip").expect("write");
        assert!(open(&r).is_err() && !is_catalog(&r));
        assert_eq!(clean_name("a\\b/./c"), Some("a/b/c".into()));
        assert_eq!(clean_name("C:/x"), None);
        assert_eq!(clean_name("/x"), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
