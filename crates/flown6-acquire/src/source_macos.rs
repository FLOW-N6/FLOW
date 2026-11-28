//! Device list and device data on macOS (ADR 0061). Included in `source.rs` as `platform`.
//! The device list comes from `diskutil` (see `crate::diskutil`), size and
//! sector size of an opened device from the IOCTLs of `<sys/disk.h>`.

use super::*;
use crate::diskutil;
use std::collections::HashMap;

/// `_IOR('d', 24, uint32_t)`
const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
/// `_IOR('d', 25, uint64_t)`
const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;
/// `_IOR('d', 77, uint32_t)`
const DKIOCGETPHYSICALBLOCKSIZE: libc::c_ulong = 0x4004_644d;

fn ioctl_u32(fd: libc::c_int, req: libc::c_ulong) -> Option<u32> {
    let mut v: u32 = 0;
    // SAFETY: `fd` is an open descriptor, the request writes exactly one uint32_t.
    let r = unsafe { libc::ioctl(fd, req, &mut v as *mut u32) };
    (r == 0).then_some(v)
}

fn ioctl_u64(fd: libc::c_int, req: libc::c_ulong) -> Option<u64> {
    let mut v: u64 = 0;
    // SAFETY: `fd` is an open descriptor, the request writes exactly one uint64_t.
    let r = unsafe { libc::ioctl(fd, req, &mut v as *mut u64) };
    (r == 0).then_some(v)
}

pub fn probe_device(path: &Path, file: &File) -> io::Result<SourceInfo> {
    use std::io::{Seek, SeekFrom};
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::io::AsRawFd;
    let ft = file.metadata()?.file_type();
    if !(ft.is_block_device() || ft.is_char_device()) {
        let mut f = file.try_clone()?;
        let size = f.seek(SeekFrom::End(0))?;
        return Ok(SourceInfo {
            kind: "file".into(),
            size,
            sector_size: 512,
            ..SourceInfo::default()
        });
    }
    let fd = file.as_raw_fd();
    let block = ioctl_u32(fd, DKIOCGETBLOCKSIZE).ok_or_else(io::Error::last_os_error)?;
    let count = ioctl_u64(fd, DKIOCGETBLOCKCOUNT).ok_or_else(io::Error::last_os_error)?;
    let mut info = SourceInfo {
        kind: "disk".into(),
        size: count.saturating_mul(u64::from(block)),
        sector_size: block.max(1),
        physical_sector_size: ioctl_u32(fd, DKIOCGETPHYSICALBLOCKSIZE).filter(|b| *b > 0),
        ..SourceInfo::default()
    };
    // Model, bus etc. from `diskutil info` (without reading the disk).
    let s = path.to_string_lossy();
    if let Some(id) = diskutil::disk_id(&s)
        && let Some(d) = diskutil::info(&id)
    {
        let (size, sector) = (info.size, info.sector_size);
        diskutil::apply_info(&mut info, &d);
        info.size = size;
        info.sector_size = sector;
        if d.get("WholeDisk").and_then(plist::Value::as_boolean) == Some(false) {
            // APFS volumes (`disk3s1`) carry the file system themselves, partitions not always.
            let apfs_volume = d
                .get("FilesystemType")
                .and_then(plist::Value::as_string)
                .is_some_and(|t| t.eq_ignore_ascii_case("apfs"));
            info.kind = if apfs_volume {
                "volume".into()
            } else {
                "partition".into()
            };
        } else if !diskutil::physical_stores(&d).is_empty() {
            info.kind = "volume".into();
        }
    }
    Ok(info)
}

fn readable(path: &str) -> (bool, Option<String>) {
    match File::open(path) {
        Ok(_) => (true, None),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            (false, Some(diskutil::NOTE_ROOT.to_string()))
        }
        Err(e) => (false, Some(e.to_string())),
    }
}

pub fn list_storage() -> Storage {
    let Some(list) = diskutil::run(&["list", "-plist"]) else {
        return Storage {
            hints: vec![
                "`diskutil list` failed – device list not available, enter the device path directly.".into(),
            ],
            ..Storage::default()
        };
    };
    let mut infos: HashMap<String, plist::Value> = HashMap::new();
    for id in diskutil::info_ids(&list) {
        if let Some(v) = diskutil::run(&["info", "-plist", &id]) {
            infos.insert(id, v);
        }
    }
    // AppleRAID sets and CoreStorage volumes (ADR 0061): resolve members.
    let raid = diskutil::run(&["appleRAID", "list", "-plist"]);
    let mut virtuals = diskutil::raid_sets(raid.as_ref(), &infos);
    if let Some(cs) = diskutil::run(&["cs", "list", "-plist"]) {
        let mut cs_infos: HashMap<String, plist::Value> = HashMap::new();
        for u in diskutil::cs_uuids(&cs) {
            if let Some(v) = diskutil::run(&["cs", "info", "-plist", &u]) {
                cs_infos.insert(u, v);
            }
        }
        virtuals.extend(diskutil::cs_volumes(&cs, &cs_infos, &infos));
    }
    diskutil::build_storage_with(&list, &infos, &virtuals, &readable)
}
