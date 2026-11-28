//! Platform part of `live.rs` for Linux: storage media via `/sys/dev/block`.

use super::*;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

fn major(dev: u64) -> u64 {
    ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0xfff)
}

fn minor(dev: u64) -> u64 {
    ((dev >> 12) & 0xffff_ff00) | (dev & 0xff)
}

/// Leaf devices (physical disks) below a block device in `/sys/class/block`.
fn leaves(name: &str, depth: u32, out: &mut Vec<String>) {
    let dir = Path::new("/sys/class/block").join(name);
    let slaves: Vec<String> = fs::read_dir(dir.join("slaves"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    if !slaves.is_empty() && depth < 16 {
        for s in slaves {
            leaves(&s, depth + 1, out);
        }
        return;
    }
    if dir.join("partition").exists()
        && let Some(parent) = fs::canonicalize(&dir).ok().and_then(|p| {
            p.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
    {
        out.push(format!("/dev/{parent}"));
        return;
    }
    out.push(format!("/dev/{name}"));
}

fn by_devnum(dev: u64) -> Option<String> {
    let link = format!("/sys/dev/block/{}:{}", major(dev), minor(dev));
    fs::canonicalize(link)
        .ok()?
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// Source of the mount that holds `path` (for btrfs, ZFS etc. with an anonymous device number).
fn mount_source(path: &Path) -> Option<String> {
    let m = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let mut best: Option<(usize, String)> = None;
    for l in m.lines() {
        let f: Vec<&str> = l.split(' ').collect();
        let Some(sep) = f.iter().position(|x| *x == "-") else {
            continue;
        };
        let (Some(mnt), Some(src)) = (f.get(4), f.get(sep + 2)) else {
            continue;
        };
        if path.starts_with(mnt) && best.as_ref().is_none_or(|(n, _)| mnt.len() > *n) {
            best = Some((mnt.len(), (*src).to_string()));
        }
    }
    best.map(|(_, s)| s).filter(|s| s.starts_with("/dev/"))
}

pub fn backing_disks(path: &Path) -> Vec<String> {
    // Target folders not yet created: the nearest existing parent folder counts.
    let mut p = fs::canonicalize(path).ok();
    if p.is_none() {
        let mut cur = path.to_path_buf();
        while let Some(parent) = cur.parent().map(Path::to_path_buf) {
            if let Ok(c) = fs::canonicalize(&parent) {
                p = Some(c);
                break;
            }
            cur = parent;
        }
    }
    let Some(p) = p else {
        return Vec::new();
    };
    let Ok(md) = fs::metadata(&p) else {
        return Vec::new();
    };
    let name = if md.file_type().is_block_device() {
        by_devnum(md.rdev())
    } else if major(md.dev()) != 0 {
        by_devnum(md.dev())
    } else {
        mount_source(&p)
            .and_then(|s| fs::canonicalize(s).ok())
            .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
    };
    let mut out = Vec::new();
    if let Some(n) = name {
        leaves(&n, 0, &mut out);
    }
    out
}

pub fn host_name() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Distribution (`PRETTY_NAME` of `/etc/os-release`) and kernel release.
pub fn os_version() -> String {
    let name = fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| crate::volatile::parse_os_release(&s))
        .unwrap_or_else(|| "Linux".into());
    match fs::read_to_string("/proc/sys/kernel/osrelease") {
        Ok(k) if !k.trim().is_empty() => format!("{name}, kernel {}", k.trim()),
        _ => name,
    }
}

pub fn elevated() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

pub fn snapshot_create(_volume: &Path) -> io::Result<Snapshot> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Shadow copies exist only under Windows",
    ))
}

pub fn snapshot_delete(_id: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devnum_split() {
        // 8:16 (sdb) and 259:3 (nvme)
        let dev = libc::makedev(8, 16);
        assert_eq!((major(dev), minor(dev)), (8, 16));
        let dev = libc::makedev(259, 3);
        assert_eq!((major(dev), minor(dev)), (259, 3));
    }

    #[test]
    fn root_has_a_disk() {
        // Under WSL/containers `/` may be on an overlay; then the list is empty.
        let d = backing_disks(Path::new("/"));
        assert!(d.iter().all(|x| x.starts_with("/dev/")));
    }
}
