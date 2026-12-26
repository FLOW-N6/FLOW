//! Live system (ADR 0061): on which physical disks a path is located (the target must not
//! be on the source), information about the running system for the report, shadow copies (Windows).

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Physical disks (`/dev/sda`, `\\.\PhysicalDrive0`, `/dev/disk0`) on which `path`
/// is located. `path` is a device (disk, partition, volume, compound volume) or a file
/// or folder in a mounted file system (then the volume holding it counts).
/// Empty if it cannot be determined.
pub fn backing_disks(path: &Path) -> Vec<String> {
    let mut v = platform::backing_disks(path);
    v.sort();
    v.dedup();
    v
}

/// Error text if the target (folder) is on a disk of the source.
pub fn target_on_source(target_dir: &Path, source: &Path) -> Option<String> {
    let t = backing_disks(target_dir);
    let s = backing_disks(source);
    let common: Vec<&String> = t.iter().filter(|d| s.contains(d)).collect();
    if common.is_empty() {
        return None;
    }
    Some(format!(
        "The target {} is on the same disk as the source ({}). Writing an image to the acquired disk changes it and can overwrite acquired data – please choose a target on a different disk.",
        target_dir.display(),
        common
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Mount points of the device `source` and of the volumes on it (from the device list), also of
/// volumes across several disks that `source` is part of. `None` if the device is not in the
/// list: then it is not known whether it is mounted.
pub fn mounts_of(source: &Path) -> Option<Vec<String>> {
    let mut st = crate::list_storage();
    // `/dev/disk/by-id/…` and `/dev/mapper/…` are links to the device.
    #[cfg(unix)]
    {
        fn resolve(i: &mut crate::SourceInfo) {
            if let Ok(p) = std::fs::canonicalize(&i.path) {
                i.path = p.display().to_string();
            }
            for m in &mut i.members {
                if let Ok(p) = std::fs::canonicalize(&*m) {
                    *m = p.display().to_string();
                }
            }
            i.children.iter_mut().for_each(resolve);
        }
        for d in st.devices.iter_mut().chain(&mut st.groups) {
            resolve(&mut d.info);
            d.partitions.iter_mut().for_each(resolve);
        }
        let real = std::fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
        mounts_in(&st, &real.display().to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = &mut st;
        mounts_in(&st, source.display().to_string().trim_end_matches('\\'))
    }
}

fn mounts_in(st: &crate::Storage, want: &str) -> Option<Vec<String>> {
    /// `names`: the devices of the source, for the groups they belong to.
    fn walk(
        i: &crate::SourceInfo,
        inside: bool,
        want: &str,
        names: &mut Vec<String>,
        out: &mut Vec<String>,
    ) {
        let hit = inside
            || i.path.eq_ignore_ascii_case(want)
            || i.members
                .iter()
                .any(|m| names.iter().any(|n| n.eq_ignore_ascii_case(m)));
        if hit {
            names.push(i.path.clone());
            out.extend(i.mounts.iter().cloned());
        }
        for c in &i.children {
            walk(c, hit, want, names, out);
        }
    }
    let (mut names, mut out) = (Vec::new(), Vec::new());
    for d in &st.devices {
        let disk_hit = d.info.path.eq_ignore_ascii_case(want);
        walk(&d.info, false, want, &mut names, &mut out);
        for p in &d.partitions {
            walk(p, disk_hit, want, &mut names, &mut out);
        }
    }
    // A group can itself be part of a group (LVM on several RAIDs): until nothing is added.
    loop {
        let before = names.len();
        for d in &st.groups {
            if !names.contains(&d.info.path) {
                walk(&d.info, false, want, &mut names, &mut out);
            }
        }
        if names.len() == before {
            break;
        }
    }
    if names.is_empty() {
        return None;
    }
    out.sort();
    out.dedup();
    Some(out)
}

/// Information about the running system when it acquires itself (report, ADR 0061).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LiveInfo {
    pub host: String,
    pub user: String,
    /// With administrator or root privileges.
    pub elevated: bool,
    pub os: String,
    /// The source is (part of) the disk the system runs on.
    pub system: bool,
    /// Mounted volumes of the source during the acquisition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounted: Vec<String>,
    /// It could not be determined whether the source was mounted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mounted_unknown: bool,
    /// Read from a shadow copy (Windows VSS): its device path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// Program path (traces of the acquisition on the system).
    pub program: String,
}

impl LiveInfo {
    /// For a device as source: is it the system disk, where is it mounted?
    pub fn of_source(source: &Path, snapshot: Option<String>) -> LiveInfo {
        let mounted = mounts_of(source);
        let unknown = mounted.is_none();
        LiveInfo {
            mounted_unknown: unknown,
            ..LiveInfo::collect(
                crate::logical::on_system_disk(source),
                mounted.unwrap_or_default(),
                snapshot,
            )
        }
    }

    pub fn collect(system: bool, mounted: Vec<String>, snapshot: Option<String>) -> LiveInfo {
        LiveInfo {
            host: platform::host_name(),
            user: std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_default(),
            elevated: platform::elevated(),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            system,
            mounted,
            mounted_unknown: false,
            snapshot,
            program: std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        }
    }
}

impl crate::report::HostInfo {
    /// The computer the acquisition runs on: host name, operating system with version,
    /// architecture and tool version. Always recorded in the report, for every kind of source.
    pub fn collect() -> crate::report::HostInfo {
        crate::report::HostInfo {
            name: platform::host_name(),
            os: std::env::consts::OS.into(),
            os_version: platform::os_version(),
            arch: std::env::consts::ARCH.into(),
            tool: crate::TOOL.into(),
        }
    }
}

/// A shadow copy of a volume (Windows VSS). Deleted again on drop.
pub struct Snapshot {
    /// Device path for reading, `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`.
    pub device: PathBuf,
    /// Identifier of the shadow copy (for deleting).
    pub id: String,
}

impl Snapshot {
    /// Creates a shadow copy of the volume (`\\.\C:`, `C:`, `C:\`). Only under Windows,
    /// needs administrator privileges.
    pub fn create(volume: &Path) -> io::Result<Snapshot> {
        platform::snapshot_create(volume)
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        platform::snapshot_delete(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, SourceInfo, Storage};

    fn dev(path: &str, members: &[&str], mounts: &[&str], parts: Vec<SourceInfo>) -> Device {
        Device {
            info: SourceInfo {
                path: path.into(),
                members: members.iter().map(|s| s.to_string()).collect(),
                mounts: mounts.iter().map(|s| s.to_string()).collect(),
                ..SourceInfo::default()
            },
            partitions: parts,
            readable: true,
            note: None,
            system: false,
        }
    }

    /// Mounted also through a RAID the disk belongs to; a device not in the list is unknown,
    /// not "not mounted".
    #[test]
    fn mounts_through_groups_and_unknown() {
        let part = |p: &str| dev(p, &[], &[], Vec::new()).info;
        let st = Storage {
            devices: vec![
                dev("/dev/sda", &[], &[], vec![part("/dev/sda1")]),
                dev("/dev/sdb", &[], &[], vec![part("/dev/sdb1")]),
                dev("/dev/sdc", &[], &[], Vec::new()),
            ],
            groups: vec![
                dev(
                    "/dev/dm-0",
                    &["/dev/md0", "/dev/md1"],
                    &["/data"],
                    Vec::new(),
                ),
                dev("/dev/md0", &["/dev/sda1", "/dev/sdb1"], &[], Vec::new()),
            ],
            hints: Vec::new(),
        };
        assert_eq!(mounts_in(&st, "/dev/sda"), Some(vec!["/data".to_string()]));
        assert_eq!(mounts_in(&st, "/dev/sdb1"), Some(vec!["/data".to_string()]));
        assert_eq!(mounts_in(&st, "/dev/sdc"), Some(Vec::new()));
        assert_eq!(mounts_in(&st, "/dev/sdx"), None);
        let mut r = crate::Report {
            live: Some(LiveInfo {
                mounted_unknown: true,
                ..LiveInfo::default()
            }),
            ..crate::Report::default()
        };
        assert!(!r.text().contains("was not mounted"));
        assert!(r.text().contains("Unknown whether"));
        r.live = Some(LiveInfo::default());
        assert!(r.text().contains("was not mounted"));
    }
}

#[cfg(target_os = "linux")]
#[path = "live_linux.rs"]
mod platform;

#[cfg(windows)]
#[path = "live_windows.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "live_macos.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;
    pub fn backing_disks(_path: &Path) -> Vec<String> {
        Vec::new()
    }
    pub fn host_name() -> String {
        String::new()
    }
    pub fn os_version() -> String {
        std::env::consts::OS.into()
    }
    pub fn elevated() -> bool {
        false
    }
    pub fn snapshot_create(_volume: &Path) -> io::Result<Snapshot> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Shadow copies exist only under Windows",
        ))
    }
    pub fn snapshot_delete(_id: &str) {}
}
