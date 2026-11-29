//! Machine resources and the limits of a run derived from them.
//!
//! Goal: a run uses about 90 % of the machine but stays usable on weak machines.
//! - Threads: 90 % of the cores (rounded down, at least 1). Up to 9 cores this leaves one core free.
//! - Memory: prepared, not yet written results may fill the available memory only so far that
//!   about 10 % of physical memory stays free. The limit is adjusted during the run
//!   ([`MemoryGauge`]).
//! - Storage: on a hard disk (rotational) at most two workers read at the same time, because
//!   many parallel readers are slower there than one due to head movement. On network drives at
//!   most eight.

use std::path::Path;

/// Share of the machine a run may use.
const SHARE_PERCENT: u64 = 90;
/// Lower and upper limit for the buffer of prepared results.
const PENDING_MIN: u64 = 32 << 20;
const PENDING_MAX: u64 = 16 << 30;

/// Kind of storage the image lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// SSD, NVMe, RAM disk.
    Solid,
    /// Hard disk with head movement.
    Rotational,
    /// SMB, NFS and other network file systems.
    Network,
    Unknown,
}

impl Storage {
    pub fn as_str(self) -> &'static str {
        match self {
            Storage::Solid => "SSD",
            Storage::Rotational => "hard disk",
            Storage::Network => "network drive",
            Storage::Unknown => "unknown storage",
        }
    }

    /// Readers that prefetch a large file in parallel (when hashing). A single reader is limited
    /// by latency and decompression on container images; on hard disks parallel readers only
    /// cost head movement.
    pub fn prefetch_readers(self) -> usize {
        match self {
            Storage::Rotational => 1,
            Storage::Network => 8,
            // Measured (E01 via WSL, pagefile.sys): 1 reader 111 MB/s, 8 → 408, 16 → 628 MB/s.
            Storage::Solid | Storage::Unknown => 16,
        }
    }

    /// Maximum number of concurrent workers for this storage.
    pub fn max_workers(self) -> Option<usize> {
        match self {
            Storage::Rotational => Some(2),
            Storage::Network => Some(8),
            Storage::Solid | Storage::Unknown => None,
        }
    }
}

/// Logical cores of the machine.
pub fn cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// Default number of workers: 90 % of the cores, at least 1.
pub fn default_threads() -> usize {
    ((cores() as u64 * SHARE_PERCENT / 100) as usize).max(1)
}

/// Workers for a run: `requested` > 0 applies unchanged; otherwise [`default_threads`], limited
/// by the image's storage. Also returns the detected storage.
pub fn workers_for(requested: usize, image: Option<&Path>) -> (usize, Storage) {
    let storage = image.map_or(Storage::Unknown, storage_of);
    if requested > 0 {
        return (requested, storage);
    }
    let n = default_threads();
    (storage.max_workers().map_or(n, |m| n.min(m)), storage)
}

/// Physical memory: (total, available) in bytes, as far as the system reveals it.
pub fn memory() -> Option<(u64, u64)> {
    sys::memory()
}

/// Storage that `path` lives on.
pub fn storage_of(path: &Path) -> Storage {
    sys::storage_of(path)
}

/// Does `path` certainly lie on a disk of this machine, where file locks and shared memory
/// behave as SQLite's write-ahead log needs them? Network drives, drives passed through from
/// another system (WSL's `/mnt/c`, FUSE) and everything unknown answer `false`. Unlike
/// [`storage_of`] this also recognises the virtual disk of a virtual machine.
pub fn on_local_disk(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(path) = path.canonicalize() else {
            return false;
        };
        sys::fs_type(&path).is_some_and(|fs| {
            matches!(
                fs.as_str(),
                "ext2" | "ext3" | "ext4" | "xfs" | "btrfs" | "zfs" | "f2fs" | "tmpfs"
            )
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        matches!(storage_of(path), Storage::Solid | Storage::Rotational)
    }
}

/// SQLite page cache for the case file in KiB: one eighth of the usable memory, 16 MiB to
/// 1 GiB.
pub fn sqlite_cache_kib() -> u64 {
    let usable = memory().map_or(2 << 30, |(_, avail)| avail * SHARE_PERCENT / 100);
    (usable / 8).clamp(16 << 20, 1 << 30) / 1024
}

/// Memory the viewer or server may give to its caches, for all open cases together (bytes):
/// half of the physical memory, or about a third when the same program also processes cases
/// (FLOW: processing runs in child processes that size their buffers by what is still available,
/// [`pending_limit`]). The caches only fill with use, and they shrink while the machine is short
/// of memory; the share is the ceiling, not an allocation. Without a reading of the memory 4 GiB
/// are assumed.
pub fn viewer_memory_budget(processing_alongside: bool) -> u64 {
    let total = memory().map_or(4 << 30, |(total, _)| total);
    let share = if processing_alongside { 35 } else { 50 };
    (total / 100 * share).max(512 << 20)
}

/// Limit for prepared, not yet written results. Re-determined regularly: grows while more than
/// 10 % of memory is free, and shrinks when memory gets tight.
pub struct MemoryGauge {
    last: std::time::Instant,
}

impl MemoryGauge {
    pub fn new() -> MemoryGauge {
        MemoryGauge {
            last: std::time::Instant::now(),
        }
    }

    /// New limit, if at least 250 ms have passed since the last measurement.
    /// `pending` is what is currently buffered.
    pub fn poll(&mut self, pending: u64) -> Option<u64> {
        if self.last.elapsed() < std::time::Duration::from_millis(250) {
            return None;
        }
        self.last = std::time::Instant::now();
        Some(pending_limit(pending))
    }
}

impl Default for MemoryGauge {
    fn default() -> Self {
        MemoryGauge::new()
    }
}

/// Limit for the result buffer: what is already buffered, plus half of what is still free above
/// the 10 % reserve (the other half stays for extractors, SQLite and thumbnails).
pub fn pending_limit(pending: u64) -> u64 {
    match memory() {
        Some((total, avail)) => {
            let reserve = total * (100 - SHARE_PERCENT) / 100;
            (pending + avail.saturating_sub(reserve) / 2).clamp(PENDING_MIN, PENDING_MAX)
        }
        // Memory unknown (macOS): a fixed reserve, but never below what is already pending –
        // like the branch above.
        None => pending.max(512 << 20).clamp(PENDING_MIN, PENDING_MAX),
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use super::Storage;
    use std::path::Path;

    pub fn memory() -> Option<(u64, u64)> {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let field = |name: &str| {
            info.lines()
                .find_map(|l| l.strip_prefix(name))
                .and_then(|r| r.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map(|kib| kib * 1024)
        };
        Some((field("MemTotal:")?, field("MemAvailable:")?))
    }

    pub fn storage_of(path: &Path) -> Storage {
        let Ok(path) = path.canonicalize() else {
            return Storage::Unknown;
        };
        if let Some(fs) = fs_type(&path)
            && (matches!(
                fs.as_str(),
                "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "ncpfs" | "afs" | "ceph" | "glusterfs"
            ) || fs.starts_with("fuse.sshfs"))
        {
            return Storage::Network;
        }
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(&path) else {
            return Storage::Unknown;
        };
        let dev = meta.dev();
        let (major, minor) = (
            ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0xfff),
            ((dev >> 12) & 0xffff_ff00) | (dev & 0xff),
        );
        // /sys/dev/block/M:m points to the partition; `queue/` is at the device above it.
        let Ok(sys) = std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")) else {
            return Storage::Unknown;
        };
        for dir in [Some(sys.as_path()), sys.parent()].into_iter().flatten() {
            if let Ok(v) = std::fs::read_to_string(dir.join("queue/rotational")) {
                // Virtual drives (Hyper-V/WSL, many hypervisors) report themselves as rotational,
                // whatever lies beneath: in a VM the flag is worthless.
                return match (v.trim() == "1", in_vm()) {
                    (true, true) => Storage::Unknown,
                    (true, false) => Storage::Rotational,
                    (false, _) => Storage::Solid,
                };
            }
        }
        Storage::Unknown
    }

    /// Is the system running in a virtual machine (CPU flag `hypervisor`)?
    fn in_vm() -> bool {
        std::fs::read_to_string("/proc/cpuinfo").is_ok_and(|c| {
            c.lines()
                .any(|l| l.starts_with("flags") && l.split_whitespace().any(|f| f == "hypervisor"))
        })
    }

    /// File system type of the mount containing `path` (longest matching mount point).
    pub fn fs_type(path: &Path) -> Option<String> {
        let info = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
        info.lines()
            .filter_map(|l| {
                let (left, right) = l.split_once(" - ")?;
                let mount = unescape(left.split(' ').nth(4)?);
                let fs = right.split(' ').next()?.to_string();
                path.starts_with(&mount).then_some((mount.len(), fs))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, fs)| fs)
    }

    fn unescape(s: &str) -> String {
        // mountinfo encodes spaces etc. as octal (\040); everything else is the bytes of the
        // path (UTF-8), which are converted back to text as a whole.
        let mut out = Vec::with_capacity(s.len());
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\'
                && let Some(oct) = b.get(i + 1..i + 4)
                && oct.iter().all(|c| (b'0'..=b'7').contains(c))
                && let Ok(c) = u8::from_str_radix(&String::from_utf8_lossy(oct), 8)
            {
                out.push(c);
                i += 4;
                continue;
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn mount_points_keep_non_ascii_names() {
            // Previously each byte became a character on its own: `/mnt/fälle` matched no path.
            assert_eq!(super::unescape("/mnt/f\u{e4}lle"), "/mnt/f\u{e4}lle");
            assert_eq!(super::unescape("/mnt/a\\040b"), "/mnt/a b");
            assert_eq!(super::unescape("/mnt/f\\303\\244lle"), "/mnt/f\u{e4}lle");
            // No octal code: stays as is, without failing at a character boundary.
            assert_eq!(super::unescape("a\\\u{e4}\u{e4}"), "a\\\u{e4}\u{e4}");
            assert_eq!(super::unescape("a\\04"), "a\\04");
        }
    }
}

#[cfg(windows)]
mod sys {
    use super::Storage;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetVolumePathNameW,
        OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    /// `GetDriveTypeW` for network drives (WindowsProgramming, without its own feature).
    const DRIVE_REMOTE: u32 = 4;

    pub fn memory() -> Option<(u64, u64)> {
        // SAFETY: MEMORYSTATUSEX is a plain data struct; dwLength must be set.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut m) != 0).then_some((m.ullTotalPhys, m.ullAvailPhys))
        }
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn storage_of(path: &Path) -> Storage {
        let Ok(path) = path.canonicalize() else {
            return Storage::Unknown;
        };
        let p = wide(path.as_os_str());
        let mut vol = [0u16; 512];
        // SAFETY: buffer and length match; p is null-terminated.
        if unsafe { GetVolumePathNameW(p.as_ptr(), vol.as_mut_ptr(), vol.len() as u32) } == 0 {
            return Storage::Unknown;
        }
        let len = vol.iter().position(|&c| c == 0).unwrap_or(vol.len());
        let root = String::from_utf16_lossy(&vol[..len]);
        let root_w: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: null-terminated path.
        if unsafe { GetDriveTypeW(root_w.as_ptr()) } == DRIVE_REMOTE || root.starts_with(r"\\?\UNC")
        {
            return Storage::Network;
        }
        // Open the volume device `\\.\C:` (no access rights needed for the query).
        let letter = root
            .trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_string();
        if letter.len() != 2 || !letter.ends_with(':') {
            return Storage::Unknown;
        }
        let dev: Vec<u16> = format!(r"\\.\{letter}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: the handle is closed below; all pointers point to live buffers.
        unsafe {
            let h = CreateFileW(
                dev.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return Storage::Unknown;
            }
            let mut q: STORAGE_PROPERTY_QUERY = std::mem::zeroed();
            q.PropertyId = StorageDeviceSeekPenaltyProperty;
            q.QueryType = PropertyStandardQuery;
            let mut out: DEVICE_SEEK_PENALTY_DESCRIPTOR = std::mem::zeroed();
            let mut got = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&q as *const STORAGE_PROPERTY_QUERY).cast(),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                (&mut out as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast(),
                std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                &mut got,
                std::ptr::null_mut(),
            );
            CloseHandle(h);
            if ok == 0 {
                Storage::Unknown
            } else if out.IncursSeekPenalty {
                Storage::Rotational
            } else {
                Storage::Solid
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod sys {
    use super::Storage;
    use std::path::Path;

    pub fn memory() -> Option<(u64, u64)> {
        None
    }

    pub fn storage_of(_: &Path) -> Storage {
        Storage::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_sane() {
        assert!(default_threads() >= 1);
        assert!(default_threads() <= cores());
        let l = pending_limit(0);
        assert!((PENDING_MIN..=PENDING_MAX).contains(&l));
        assert!(pending_limit(1 << 30) >= (1 << 30).min(PENDING_MAX));
        assert!(sqlite_cache_kib() >= 16 * 1024);
        assert!(viewer_memory_budget(true) <= viewer_memory_budget(false));
        assert!(viewer_memory_budget(true) >= 512 << 20);
        let (n, _) = workers_for(3, None);
        assert_eq!(n, 3);
        assert_eq!(Storage::Rotational.max_workers(), Some(2));
        // Must never panic, even for nonsensical paths.
        let _ = storage_of(Path::new("/does/not/exist"));
        let _ = storage_of(Path::new("."));
    }
}
