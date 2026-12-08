//! Mapping files to packages and detecting the file type (for the run report, `list`, `inspect`).

use flown6_image::ImageSource;
use std::collections::HashMap;
use std::io::Read;

/// Package of a file based on typical device paths.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct PackageRef {
    pub platform: String,
    pub package: String,
}

/// Detects Android package directories and iOS containers. For iOS containers the
/// bundle ID is read from `.com.apple.mobile_container_manager.metadata.plist` (cached).
pub struct PackageResolver<'a> {
    image: &'a dyn ImageSource,
    ios_cache: HashMap<String, Option<String>>,
}

const ANDROID_MARKERS: &[&[&str]] = &[
    &["data", "data"],
    &["data", "user", "*"],
    &["data", "user_de", "*"],
    &["Android", "data"],
    &["Android", "obb"],
    &["Android", "media"],
];

const IOS_MARKERS: &[&[&str]] = &[
    &["Containers", "Data", "Application"],
    &["Containers", "Shared", "AppGroup"],
    &["Containers", "Data", "PluginKitPlugin"],
    &["Containers", "Bundle", "Application"],
];

impl<'a> PackageResolver<'a> {
    pub fn new(image: &'a dyn ImageSource) -> PackageResolver<'a> {
        PackageResolver {
            image,
            ios_cache: HashMap::new(),
        }
    }

    pub fn resolve(&mut self, path: &str) -> PackageRef {
        let segs: Vec<&str> = path.split('/').collect();
        for (i, _) in segs.iter().enumerate() {
            for m in IOS_MARKERS {
                if matches_at(&segs, i, m)
                    && let Some(container) = segs.get(i + m.len())
                {
                    let dir = segs[..=i + m.len()].join("/");
                    let pkg = self
                        .ios_bundle(&dir)
                        .unwrap_or_else(|| (*container).to_string());
                    return PackageRef {
                        platform: "ios".into(),
                        package: pkg,
                    };
                }
            }
            for m in ANDROID_MARKERS {
                if matches_at(&segs, i, m)
                    && let Some(pkg) = segs.get(i + m.len())
                    && pkg.contains('.')
                    && i + m.len() + 1 < segs.len()
                {
                    return PackageRef {
                        platform: "android".into(),
                        package: (*pkg).to_string(),
                    };
                }
            }
        }
        let platform = if segs
            .iter()
            .any(|s| *s == "private" || *s == "var" && segs.contains(&"mobile"))
        {
            "ios"
        } else if segs
            .first()
            .is_some_and(|s| *s == "system" || *s == "data" || *s == "vendor")
        {
            "android"
        } else {
            "unknown"
        };
        let group: Vec<&str> = segs
            .iter()
            .take(segs.len().saturating_sub(1))
            .take(3)
            .copied()
            .collect();
        PackageRef {
            platform: platform.into(),
            package: format!(
                "system:{}",
                if group.is_empty() {
                    "/".to_string()
                } else {
                    group.join("/")
                }
            ),
        }
    }

    fn ios_bundle(&mut self, container_dir: &str) -> Option<String> {
        if let Some(v) = self.ios_cache.get(container_dir) {
            return v.clone();
        }
        let p = format!("{container_dir}/.com.apple.mobile_container_manager.metadata.plist");
        let id = self.image.entry(&p).and_then(|_| {
            let r = self.image.open(&p).ok()?;
            let mut buf = Vec::new();
            r.take(16 << 20).read_to_end(&mut buf).ok()?;
            let v = crate::extract::plist::read_value(&buf).ok()?;
            v.as_dictionary()?
                .get("MCMMetadataIdentifier")?
                .as_string()
                .map(str::to_string)
        });
        self.ios_cache.insert(container_dir.to_string(), id.clone());
        id
    }
}

fn matches_at(segs: &[&str], i: usize, marker: &[&str]) -> bool {
    marker
        .iter()
        .enumerate()
        .all(|(k, m)| segs.get(i + k).is_some_and(|s| *m == "*" || s == m))
}

/// File type from magic bytes and name.
pub fn detect_type(path: &str, head: &[u8]) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    if head.starts_with(b"SQLite format 3\0") {
        return "sqlite";
    }
    if head.starts_with(b"bplist") {
        return "plist";
    }
    let trimmed: &[u8] = {
        let mut h = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
        while let Some((first, rest)) = h.split_first() {
            if first.is_ascii_whitespace() {
                h = rest;
            } else {
                break;
            }
        }
        h
    };
    if trimmed.starts_with(b"<?xml")
        || trimmed.starts_with(b"<plist")
        || trimmed.starts_with(b"<map")
        || trimmed.starts_with(b"<!DOCTYPE plist")
    {
        if head.windows(6).any(|w| w == b"<plist") || head.windows(12).any(|w| w == b"DOCTYPE plis")
        {
            return "plist";
        }
        return "xml";
    }
    if trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
        return "json";
    }
    if head.starts_with(b"ABX\0") {
        return "abx";
    }
    if crate::extract::segb::version_of(head).is_some() {
        return "segb";
    }
    if crate::extract::ese::is_ese(head) {
        return "ese";
    }
    if crate::evtx::is_evtx(head) {
        return "evtx";
    }
    if crate::registry::is_regf(head) {
        return "registry";
    }
    if crate::prefetch::is_prefetch(head) {
        return "prefetch";
    }
    if crate::lnk::is_lnk(head) {
        return "lnk";
    }
    if flown6_onenote::detect(head).is_some() {
        return "onenote";
    }
    if name == "CURRENT"
        || name.starts_with("MANIFEST-")
        || name.ends_with(".ldb")
        || (name.ends_with(".log") && head.len() >= 7 && head[6] <= 4 && head.contains(&0))
    {
        return "leveldb";
    }
    if name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal") {
        return "sqlite-sidecar";
    }
    if let Some(m) = flown6_case::thumb::sniff_mime(head) {
        return match m.split('/').next() {
            Some("image") => "image",
            Some("video") => "video",
            Some("audio") => "audio",
            _ => "binary",
        };
    }
    if head.is_empty() {
        return "empty";
    }
    if head
        .iter()
        .all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace() || *b >= 0x80)
    {
        return "text";
    }
    "binary"
}

/// Reads the first `n` bytes of a file in the image (error → empty).
pub fn head(image: &dyn ImageSource, path: &str, n: usize) -> Vec<u8> {
    let Ok(mut r) = image.open(path) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; n];
    let mut done = 0;
    while done < n {
        match r.read(&mut buf[done..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => done += k,
        }
    }
    buf.truncate(done);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        assert_eq!(detect_type("a.db", b"SQLite format 3\0xxxx"), "sqlite");
        assert_eq!(detect_type("x.plist", b"bplist00"), "plist");
        assert_eq!(detect_type("local/1000", b"SEGB\x01\0\0\0"), "segb");
        let mut v1 = [0u8; 64];
        v1[52..56].copy_from_slice(b"SEGB");
        assert_eq!(detect_type("local/1000", &v1), "segb");
        assert_eq!(detect_type("x.xml", b"<?xml version='1.0'?><map>"), "xml");
        assert_eq!(
            detect_type("x.plist", b"<?xml version=\"1.0\"?><!DOCTYPE plist"),
            "plist"
        );
        assert_eq!(detect_type("x.json", b"  {\"a\":1}"), "json");
        assert_eq!(detect_type("leveldb/000005.ldb", b"\x00\x01"), "leveldb");
        assert_eq!(detect_type("a.jpg", b"\xFF\xD8\xFF\xE0"), "image");
        assert_eq!(detect_type("a.txt", b"hello"), "text");
        assert_eq!(
            detect_type("a.db-wal", b"\x37\x7f\x06\x82"),
            "sqlite-sidecar"
        );
    }
}
