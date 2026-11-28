//! Platform part of `live.rs` for macOS: storage media via `statfs` and `diskutil info`.

use super::*;
use crate::diskutil;
use std::ffi::{CStr, CString};
use std::fs;
use std::os::unix::ffi::OsStrExt;

/// Device (`/dev/diskXsY`) that holds the file system containing `path`.
fn mount_source(path: &Path) -> Option<String> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statfs only writes into the passed, fully initialized struct.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is NUL-terminated, `st` valid.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // SAFETY: `f_mntfromname` is NUL-terminated by the kernel (MNAMELEN).
    let from = unsafe { CStr::from_ptr(st.f_mntfromname.as_ptr()) };
    Some(from.to_string_lossy().into_owned())
}

/// Whole physical disks below an identifier: APFS containers (synthesized disks)
/// are resolved via their physical stores, also across several (Fusion).
fn resolve(id: &str, depth: u32, out: &mut Vec<String>) {
    let whole = diskutil::whole_disk_of(id).or_else(|| {
        diskutil::info(id)?
            .get("ParentWholeDisk")?
            .as_string()
            .map(str::to_string)
    });
    let Some(whole) = whole else {
        return;
    };
    let stores = diskutil::info(&whole)
        .map(|d| diskutil::physical_stores(&d))
        .unwrap_or_default();
    if stores.is_empty() || depth >= 8 {
        out.push(diskutil::raw_path(&whole));
        return;
    }
    for s in stores {
        resolve(&s, depth + 1, out);
    }
}

pub fn backing_disks(path: &Path) -> Vec<String> {
    let s = path.to_string_lossy();
    let id = if s.starts_with("/dev/") {
        diskutil::disk_id(&s)
    } else {
        // Target folders not yet created: the nearest existing parent folder counts.
        let mut p = fs::canonicalize(path).ok();
        let mut cur = path.to_path_buf();
        while p.is_none() {
            let Some(parent) = cur.parent().map(Path::to_path_buf) else {
                break;
            };
            p = fs::canonicalize(&parent).ok();
            cur = parent;
        }
        p.and_then(|p| mount_source(&p))
            .and_then(|m| diskutil::disk_id(&m))
    };
    let mut out = Vec::new();
    if let Some(id) = id {
        resolve(&id, 0, &mut out);
    }
    out
}

pub fn host_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `buf.len()` bytes.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return String::new();
    }
    let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// Product version and build (`kern.osproductversion`, `kern.osversion`).
pub fn os_version() -> String {
    fn sysctl(name: &str) -> Option<String> {
        let name = std::ffi::CString::new(name).ok()?;
        let mut buf = [0u8; 128];
        let mut len = buf.len();
        // SAFETY: `name` is NUL-terminated, `buf`/`len` describe a writable buffer; no new value.
        let r = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return None;
        }
        let n = buf[..len.min(buf.len())]
            .iter()
            .position(|b| *b == 0)
            .unwrap_or(len.min(buf.len()));
        let v = String::from_utf8_lossy(&buf[..n]).trim().to_string();
        (!v.is_empty()).then_some(v)
    }
    match (sysctl("kern.osproductversion"), sysctl("kern.osversion")) {
        (Some(v), Some(b)) => format!("macOS {v} (Build {b})"),
        (Some(v), None) => format!("macOS {v}"),
        _ => "macOS".into(),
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
