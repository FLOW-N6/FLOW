//! Detection of the operating systems in an image (for `flowN6 detect` and the start page) and
//! search for key files (Android keystore, iOS keychain) lying next to the image.
//!
//! Detection only looks at paths of typical system files; at most `build.prop`,
//! `SystemVersion.plist` and `os-release` are read for the version. An image can
//! contain several systems (dual boot, an FFS in a desktop image); per platform there is
//! one entry with all roots (partitions or folders) in which it was found.

use crate::layout::head;
use flown6_image::ImageSource;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A detected operating system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectedSystem {
    /// Platform as in the catalog: `android`, `ios`, `macos`, `windows`, `linux`.
    pub platform: String,
    /// Name with version as far as readable, e.g. `Android 14 (Google Pixel 7)`, `iOS 17.4`.
    pub name: Option<String>,
    /// Folders in the image under which the system lies (`""` = root), at most [`MAX_ROOTS`].
    pub roots: Vec<String>,
    /// Some of the paths at which it was detected.
    pub evidence: Vec<String>,
}

const MAX_ROOTS: usize = 8;
const MAX_EVIDENCE: usize = 4;

/// Marker: path segments (`*` = any segment, `<pkg>` = package name with a dot under which
/// something else lies), anywhere in the path. The root is the part before it. `ci`: case-insensitive
/// (NTFS, FAT).
struct Marker {
    platform: &'static str,
    segs: &'static [&'static str],
    ci: bool,
}

const fn m(platform: &'static str, segs: &'static [&'static str]) -> Marker {
    Marker {
        platform,
        segs,
        ci: false,
    }
}

const fn ci(platform: &'static str, segs: &'static [&'static str]) -> Marker {
    Marker {
        platform,
        segs,
        ci: true,
    }
}

/// `SystemVersion.plist` exists on iOS and macOS; `ProductName` decides the platform.
const SYSTEM_VERSION: &[&str] = &["System", "Library", "CoreServices", "SystemVersion.plist"];
const APPLE: &str = "apple";
const PKG: &str = "<pkg>";

const MARKERS: &[Marker] = &[
    m("android", &["system", "build.prop"]),
    m("android", &["system", "packages.xml"]),
    m("android", &["data", "system", "packages.xml"]),
    m("android", &["misc", "keystore", "user_0"]),
    m("android", &["data", "data", PKG]),
    m("android", &["data", "user", "*", PKG]),
    m(APPLE, SYSTEM_VERSION),
    m("ios", &["private", "var", "mobile", "Library"]),
    m("ios", &["mobile", "Containers", "Data", "Application"]),
    m("ios", &["mobile", "Library", "SMS", "sms.db"]),
    m("ios", &["private", "var", "Keychains"]),
    // iOS sysdiagnose archive (logs, copies of PowerLog and settings; no file system).
    m("ios", &["logs", "MobileActivation"]),
    m("ios", &["logs", "MobileLockdown"]),
    m(
        "macos",
        &["System", "Library", "CoreServices", "Finder.app"],
    ),
    m("macos", &["Users", "*", "Library", "Preferences"]),
    ci("windows", &["Windows", "System32", "config", "SOFTWARE"]),
    ci("windows", &["Windows", "System32", "ntoskrnl.exe"]),
    ci("windows", &["Users", "*", "NTUSER.DAT"]),
    m("linux", &["etc", "os-release"]),
    m("linux", &["usr", "lib", "os-release"]),
    m("linux", &["etc", "debian_version"]),
    m("linux", &["etc", "redhat-release"]),
    // ChromeOS (ADR 0058): user profile in the (decrypted) stateful volume or the
    // chronos directory with `Local State`.
    m("chromeos", &["mount", "user", "Preferences"]),
    m("chromeos", &["chronos", "Local State"]),
];

fn seg_eq(a: &str, b: &str, ci: bool) -> bool {
    match b {
        "*" => true,
        PKG => a.contains('.') && !a.starts_with('.'),
        _ if ci => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}

/// Position of the first hit of `marker` in `segs`.
fn find(segs: &[&str], marker: &Marker) -> Option<usize> {
    let n = marker.segs.len();
    (0..=segs.len().saturating_sub(n)).find(|&i| {
        segs.len() >= i + n
            && (marker.segs.last() != Some(&PKG) || segs.len() > i + n)
            && marker
                .segs
                .iter()
                .zip(&segs[i..i + n])
                .all(|(b, a)| seg_eq(a, b, marker.ci))
    })
}

#[derive(Default)]
struct Found {
    roots: Vec<String>,
    evidence: Vec<String>,
    /// Paths from which the version can be read.
    version_files: Vec<String>,
}

impl Found {
    fn add(&mut self, root: String, path: &str) {
        if !self.roots.contains(&root) {
            self.roots.push(root);
        }
        if self.evidence.len() < MAX_EVIDENCE && !self.evidence.iter().any(|e| e == path) {
            self.evidence.push(path.to_string());
        }
    }
}

/// Detects the operating systems in an image. Order of the results: Android, iOS, macOS,
/// Windows, Linux.
pub fn detect_systems(image: &dyn ImageSource) -> Vec<DetectedSystem> {
    let mut found: BTreeMap<&'static str, Found> = BTreeMap::new();
    // Backups are unambiguous without system files.
    match image.kind().as_str() {
        "itunes-backup" => found
            .entry("ios")
            .or_default()
            .add(String::new(), "Manifest.db"),
        "adb-backup" => found
            .entry("android")
            .or_default()
            .add(String::new(), "backup.ab"),
        _ => {}
    }
    // Deleted files (ADR 0026) do not indicate a running system.
    for e in image.entries().iter().filter(|e| e.deleted.is_none()) {
        let segs: Vec<&str> = e.path.split('/').collect();
        for marker in MARKERS {
            let Some(i) = find(&segs, marker) else {
                continue;
            };
            let root = segs[..i].join("/");
            let platform = if marker.platform == APPLE {
                match apple_platform(image, &e.path) {
                    Some(p) => p,
                    None => continue,
                }
            } else {
                marker.platform
            };
            let f = found.entry(platform).or_default();
            f.add(root, &e.path);
            let last = segs.last().copied().unwrap_or_default();
            if matches!(last, "build.prop" | "SystemVersion.plist" | "os-release")
                && !f.version_files.contains(&e.path)
            {
                f.version_files.push(e.path.clone());
            }
        }
        // iTunes/Finder backup inside an archive or folder (the image kind is then `zip`,
        // `directory` …): `Manifest.db`/`Manifest.plist` next to `Info.plist` and `Status.plist`.
        // An encrypted backup has no readable system files, so without this the platform
        // fell back to the first one in the catalog (Android collections on an iPhone backup).
        let last = segs.last().copied().unwrap_or_default();
        if matches!(last, "Manifest.db" | "Manifest.plist") {
            let dir = segs[..segs.len() - 1].join("/");
            let sibling = |name: &str| {
                let p = if dir.is_empty() {
                    name.to_string()
                } else {
                    format!("{dir}/{name}")
                };
                image.entry(&p).is_some()
            };
            if sibling("Info.plist") && sibling("Status.plist") {
                found.entry("ios").or_default().add(dir, &e.path);
            }
        }
    }
    let order = ["android", "ios", "macos", "windows", "chromeos", "linux"];
    order
        .iter()
        .filter_map(|p| found.remove(p).map(|f| (*p, f)))
        .map(|(platform, f)| DetectedSystem {
            platform: platform.to_string(),
            name: version_name(image, platform, &f.version_files),
            roots: prune_roots(f.roots),
            evidence: f.evidence,
        })
        .collect()
}

/// Keep only the topmost roots (`data` is dropped if `""` is already included).
fn prune_roots(mut roots: Vec<String>) -> Vec<String> {
    roots.sort_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
    let mut out: Vec<String> = Vec::new();
    for r in roots {
        let covered = out
            .iter()
            .any(|o| o.is_empty() || r == *o || r.starts_with(&format!("{o}/")));
        if !covered {
            out.push(r);
        }
    }
    out.truncate(MAX_ROOTS);
    out
}

/// Platforms whose file system descriptions apply when [`detect_systems`] finds nothing:
/// a data volume without an operating system (USB stick, data partition, challenge image). Derived
/// from the file systems at the end of the format chain of `ImageSource::kind` (`e01+gpt+ntfs,fat32`).
/// NTFS, FAT and exFAT → `windows`; HFS, HFS+, APFS → `macos`; the other Unix file systems →
/// `linux`. A lone PST/OST/MSG (`pst`, `msg`) → `windows`. Empty if the chain names no known
/// file system (directory, archive).
pub fn fallback_platforms(kind: &str) -> Vec<&'static str> {
    // A lone Outlook store or message (ADR 0085) comes from Windows; without this its
    // attachment files would be listed under the first platform of the catalog.
    if matches!(kind, "pst" | "msg") {
        return vec!["windows"];
    }
    let mut out: Vec<&'static str> = Vec::new();
    let Some((_, last)) = kind.rsplit_once('+') else {
        return out;
    };
    for fs in last.split(',') {
        let p = match fs {
            "ntfs" | "exfat" | "fat12" | "fat16" | "fat32" | "refs" => "windows",
            "apfs" | "hfs" | "hfsplus" | "hfsx" => "macos",
            "ext2" | "ext3" | "ext4" | "xfs" | "btrfs" | "f2fs" | "erofs" | "squashfs" | "jfs"
            | "reiserfs" | "ufs1" | "ufs2" | "yaffs2" => "linux",
            _ => continue,
        };
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn read_small(image: &dyn ImageSource, path: &str) -> Vec<u8> {
    head(image, path, 256 << 10)
}

fn system_version(image: &dyn ImageSource, path: &str) -> Option<(String, String)> {
    let v = plist::Value::from_reader(std::io::Cursor::new(read_small(image, path))).ok()?;
    let d = v.as_dictionary()?;
    let name = d.get("ProductName")?.as_string()?.to_string();
    let version = d
        .get("ProductVersion")
        .and_then(plist::Value::as_string)
        .unwrap_or_default()
        .to_string();
    Some((name, version))
}

fn apple_platform(image: &dyn ImageSource, path: &str) -> Option<&'static str> {
    let (name, _) = system_version(image, path)?;
    let n = name.to_ascii_lowercase();
    if n.contains("iphone") || n.contains("ipad") || n == "ios" {
        Some("ios")
    } else if n.contains("mac") {
        Some("macos")
    } else {
        None
    }
}

fn props(text: &str) -> BTreeMap<&str, &str> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim().trim_matches('"')))
        .collect()
}

fn version_name(image: &dyn ImageSource, platform: &str, files: &[String]) -> Option<String> {
    files.iter().find_map(|p| match platform {
        "android" if p.ends_with("build.prop") => {
            let text = String::from_utf8_lossy(&read_small(image, p)).into_owned();
            let kv = props(&text);
            let release = kv.get("ro.build.version.release")?;
            let model = [
                kv.get("ro.product.manufacturer")
                    .or(kv.get("ro.product.system.manufacturer")),
                kv.get("ro.product.model")
                    .or(kv.get("ro.product.system.model")),
            ]
            .into_iter()
            .flatten()
            .copied()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            Some(if model.is_empty() {
                format!("Android {release}")
            } else {
                format!("Android {release} ({model})")
            })
        }
        "ios" | "macos" if p.ends_with("SystemVersion.plist") => {
            let (name, version) = system_version(image, p)?;
            let name = if name == "iPhone OS" {
                "iOS".into()
            } else {
                name
            };
            Some(format!("{name} {version}").trim().to_string())
        }
        "linux" if p.ends_with("os-release") => {
            let text = String::from_utf8_lossy(&read_small(image, p)).into_owned();
            let kv = props(&text);
            kv.get("PRETTY_NAME")
                .or(kv.get("NAME"))
                .map(|s| s.to_string())
        }
        _ => None,
    })
}

// ------------------------------------------------------------------ Key files

/// Kind of key file belonging to an extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyKind {
    /// Android keystore (for the FFS, e.g. from a full file system extraction).
    Keystore,
    /// iOS keychain (e.g. `keychain.plist` next to an FFS).
    Keychain,
}

impl KeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyKind::Keystore => "keystore",
            KeyKind::Keychain => "keychain",
        }
    }

    /// The platform the key file belongs to.
    pub fn platform(self) -> &'static str {
        match self {
            KeyKind::Keystore => "android",
            KeyKind::Keychain => "ios",
        }
    }

    pub fn for_platform(platform: &str) -> Option<KeyKind> {
        match platform {
            "android" => Some(KeyKind::Keystore),
            "ios" => Some(KeyKind::Keychain),
            _ => None,
        }
    }
}

/// A key file next to the image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyFileCandidate {
    pub kind: KeyKind,
    pub path: PathBuf,
    pub size: u64,
}

/// Look at at most this many entries in the image's folder.
const MAX_SIBLINGS: usize = 5_000;

/// Searches the image's folder (for an image folder: the folder above it) for files with
/// `keystore` or `keychain` in the name. Files whose name starts with the image's name
/// come first; then alphabetically.
pub fn key_file_candidates(image: &Path) -> Vec<KeyFileCandidate> {
    let Some(dir) = image.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Vec::new();
    };
    let stem = image
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .map(|n| n.split('.').next().unwrap_or_default().to_string())
        .unwrap_or_default();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(bool, String, KeyFileCandidate)> = Vec::new();
    for e in rd.filter_map(Result::ok).take(MAX_SIBLINGS) {
        let path = e.path();
        if path == image {
            continue;
        }
        let Ok(md) = std::fs::metadata(&path) else {
            continue;
        };
        if !md.is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_lowercase();
        let kind = if name.contains("keystore") {
            KeyKind::Keystore
        } else if name.contains("keychain") {
            KeyKind::Keychain
        } else {
            continue;
        };
        let same_stem = !stem.is_empty() && name.starts_with(&stem);
        out.push((
            !same_stem,
            name,
            KeyFileCandidate {
                kind,
                path,
                size: md.len(),
            },
        ));
    }
    out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    out.into_iter().map(|(_, _, c)| c).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use flown6_image::directory::DirectorySource;

    fn write(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    }

    fn plist(name: &str, version: &str) -> Vec<u8> {
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>ProductName</key><string>{name}</string><key>ProductVersion</key><string>{version}</string></dict></plist>"
        )
        .into_bytes()
    }

    #[test]
    fn android_ffs() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "system/build.prop",
            b"ro.build.version.release=14\nro.product.manufacturer=Google\nro.product.model=Pixel 7\n",
        );
        write(d.path(), "data/system/packages.xml", b"<packages/>");
        write(d.path(), "data/data/com.example/databases/a.db", b"x");
        let src = DirectorySource::open(d.path()).unwrap();
        let s = detect_systems(&src);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].platform, "android");
        assert_eq!(s[0].name.as_deref(), Some("Android 14 (Google Pixel 7)"));
        assert_eq!(s[0].roots, vec![String::new()]);
    }

    #[test]
    fn ios_and_windows_in_one_image() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "p1/System/Library/CoreServices/SystemVersion.plist",
            &plist("iPhone OS", "17.4"),
        );
        write(d.path(), "p2/mobile/Library/SMS/sms.db", b"x");
        write(d.path(), "p3/windows/system32/config/SOFTWARE", b"regf");
        let src = DirectorySource::open(d.path()).unwrap();
        let s = detect_systems(&src);
        let ids: Vec<&str> = s.iter().map(|x| x.platform.as_str()).collect();
        assert_eq!(ids, ["ios", "windows"]);
        assert_eq!(s[0].name.as_deref(), Some("iOS 17.4"));
        assert_eq!(s[0].roots, ["p1", "p2"]);
        assert_eq!(s[1].roots, ["p3"]);
    }

    #[test]
    fn macos_and_linux() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "mac/System/Library/CoreServices/SystemVersion.plist",
            &plist("macOS", "14.5"),
        );
        write(
            d.path(),
            "lin/etc/os-release",
            b"NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 22.04.4 LTS\"\n",
        );
        let src = DirectorySource::open(d.path()).unwrap();
        let s = detect_systems(&src);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name.as_deref(), Some("macOS 14.5"));
        assert_eq!(s[1].name.as_deref(), Some("Ubuntu 22.04.4 LTS"));
    }

    #[test]
    fn itunes_backup_layout_in_a_folder_is_ios() {
        let d = tempfile::tempdir().unwrap();
        for f in [
            "Info.plist",
            "Status.plist",
            "Manifest.plist",
            "Manifest.db",
        ] {
            write(d.path(), &format!("c623/{f}"), b"x");
        }
        write(d.path(), "c623/00/00aa", b"x");
        // A lone Manifest.plist (no backup siblings) is no evidence.
        write(d.path(), "other/Manifest.plist", b"x");
        let src = DirectorySource::open(d.path()).unwrap();
        let s = detect_systems(&src);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].platform, "ios");
        assert_eq!(s[0].roots, vec!["c623".to_string()]);
    }

    #[test]
    fn android_data_only() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "dump/data/data/com.example.chat/databases/chat.db",
            b"x",
        );
        write(d.path(), "misc/data/data/readme.txt", b"x");
        let src = DirectorySource::open(d.path()).unwrap();
        let s = detect_systems(&src);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].platform, "android");
        assert_eq!(s[0].roots, ["dump"]);
        assert_eq!(s[0].name, None);
    }

    #[test]
    fn nothing() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "notes/readme.txt", b"hi");
        let src = DirectorySource::open(d.path()).unwrap();
        assert!(detect_systems(&src).is_empty());
    }

    #[test]
    fn fallback_from_filesystems() {
        assert_eq!(fallback_platforms("e01+ntfs"), ["windows"]);
        assert_eq!(fallback_platforms("raw+mbr+fat32,exfat"), ["windows"]);
        assert_eq!(fallback_platforms("raw+gpt+apfs,ext4"), ["macos", "linux"]);
        assert!(fallback_platforms("directory").is_empty());
        assert_eq!(fallback_platforms("pst"), ["windows"]);
        assert_eq!(fallback_platforms("msg"), ["windows"]);
        assert!(fallback_platforms("raw+carved").is_empty());
    }

    #[test]
    fn key_files_next_to_image() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "Pixel7_FFS.zip", b"PK");
        write(d.path(), "other_keystore.json", b"{}");
        write(d.path(), "Pixel7_FFS_keystore.json", b"{}");
        write(d.path(), "iphone_keychain.plist", b"x");
        write(d.path(), "notes.txt", b"x");
        let c = key_file_candidates(&d.path().join("Pixel7_FFS.zip"));
        let names: Vec<String> = c
            .iter()
            .map(|k| k.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "Pixel7_FFS_keystore.json",
                "iphone_keychain.plist",
                "other_keystore.json"
            ]
        );
        assert_eq!(c[0].kind, KeyKind::Keystore);
        assert_eq!(c[1].kind, KeyKind::Keychain);
    }
}
