//! Software write block (ADR 0035), optional and off by default.
//!
//! Two parts:
//! - **During the acquisition** ([`protect`]): the disk of the source (for a partition the
//!   whole disk) is made read-only by the operating system – Linux `BLKROSET` on the disk
//!   and all partitions, Windows `IOCTL_DISK_SET_DISK_ATTRIBUTES` (read-only, not persistent).
//!   Afterwards it is checked whether the operating system reports the protection. At the end [`Guard::release`]
//!   restores the previous state.
//! - **For newly connected disks** ([`set_policy`]): Windows `StorageDevicePolicies\
//!   WriteProtect` (USB mass storage) and automount off; Linux a volatile
//!   udev rule under `/run/udev/rules.d` (USB and SD/MMC write-protected, not mounted
//!   automatically; disappears on reboot).
//!
//! Both need administrator or root privileges. A hardware write blocker remains the
//! recommended solution: the software protection only works if it is active before connecting or before the
//! first write access.

use crate::source::{Source, SourceInfo, is_other_medium};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What the software write block of an acquisition did (for the report).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WriteBlockInfo {
    /// Set (or was already write-protected).
    pub applied: bool,
    /// How: `BLKROSET`, `IOCTL_DISK_SET_DISK_ATTRIBUTES` or empty (not applicable).
    #[serde(default)]
    pub method: String,
    /// Protected devices (disks and partitions).
    #[serde(default)]
    pub devices: Vec<String>,
    /// The operating system reports the devices as write-protected afterwards.
    pub verified: bool,
    /// Was already write-protected before (e.g. hardware write blocker); is not reset.
    #[serde(default)]
    pub already_read_only: bool,
    /// Lifted again after the acquisition (`None`: not needed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<bool>,
    /// Was the protection for newly connected disks active?
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_new_devices: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl WriteBlockInfo {
    /// One line for log and text report.
    pub fn summary(&self) -> String {
        let mut s = if !self.applied {
            "not set".to_string()
        } else if self.already_read_only {
            format!("was already write-protected ({})", self.devices.join(", "))
        } else {
            format!(
                "active ({}; {}){}",
                self.method,
                self.devices.join(", "),
                if self.verified {
                    ""
                } else {
                    " – not confirmed by the operating system"
                }
            )
        };
        match self.restored {
            Some(true) => s.push_str(", lifted after the acquisition"),
            Some(false) => s.push_str(", lifting failed"),
            None => {}
        }
        for n in &self.notes {
            s.push_str("; ");
            s.push_str(n);
        }
        s
    }
}

/// State of the protection for newly connected disks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PolicyStatus {
    /// Implemented on this operating system.
    pub supported: bool,
    /// Protection for newly connected disks active.
    pub active: bool,
    /// Windows: automount of new volumes (`None`: unknown / not Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automount: Option<bool>,
    /// May this process change the protection (administrator/root)?
    pub can_change: bool,
    /// How the protection is implemented.
    #[serde(default)]
    pub method: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Holds the write block during an acquisition; [`Guard::release`] (or `Drop`) lifts it.
pub struct Guard {
    pub info: WriteBlockInfo,
    source: PathBuf,
    /// Devices this run has write-protected (lifted again at the end).
    undo: Vec<String>,
    released: bool,
}

/// Notes about lost protection are limited: a flapping USB connection would fill the report.
const MAX_LOST_NOTES: usize = 20;

/// Protects the devices again that no longer report write protection (`state`: `None` =
/// unknown) and records the gap; what cannot be confirmed counts as not verified.
fn protect_again(
    info: &mut WriteBlockInfo,
    undo: &mut Vec<String>,
    state: &dyn Fn(&str) -> Option<bool>,
    set: &dyn Fn(&str) -> io::Result<()>,
) {
    for dev in info.devices.clone() {
        if state(&dev) == Some(true) {
            continue;
        }
        let done = set(&dev).and_then(|()| match state(&dev) {
            Some(true) => Ok(()),
            _ => Err(io::Error::other("not confirmed by the operating system")),
        });
        let note = match done {
            Ok(()) => {
                if !undo.contains(&dev) {
                    undo.push(dev.clone());
                }
                format!(
                    "{dev} was no longer write-protected after it was reopened; protection set again at {} – not protected in between",
                    crate::util::iso(crate::util::now_secs())
                )
            }
            Err(e) => {
                info.verified = false;
                format!("{dev}: write protection not confirmed after it was reopened: {e}")
            }
        };
        if info.notes.len() < MAX_LOST_NOTES && !info.notes.contains(&note) {
            info.notes.push(note);
        }
    }
}

impl Guard {
    /// After the source was reopened: a disk that was reconnected is a new device for the
    /// operating system and has lost the protection.
    fn recheck(&mut self) {
        if !self.info.applied || self.released {
            return;
        }
        match platform::devices(&self.source) {
            Ok(now) => {
                if now != self.info.devices {
                    // The disk has a new name; the old one may belong to another disk by now.
                    self.undo.retain(|d| now.contains(d));
                    self.info.devices = now;
                }
            }
            Err(e) => {
                self.info.verified = false;
                let note = format!("write protection not checked after reopening the source: {e}");
                if !self.info.notes.contains(&note) {
                    self.info.notes.push(note);
                }
                return;
            }
        }
        protect_again(
            &mut self.info,
            &mut self.undo,
            &platform::state,
            &platform::set,
        );
    }

    /// The path of the source now leads to another disk: do not touch that one.
    fn disk_replaced(&mut self) {
        if self.info.applied && !self.released {
            self.undo.clear();
            self.info.verified = false;
            let note = "the source path leads to another disk now; the protection was not lifted";
            if !self.info.notes.iter().any(|n| n == note) {
                self.info.notes.push(note.into());
            }
        }
    }

    /// Checks at the end whether the protection lasted, lifts it and returns the report.
    pub(crate) fn finish(&mut self) -> WriteBlockInfo {
        if self.info.applied && !self.released && self.info.verified {
            for dev in &self.info.devices {
                if platform::state(dev) != Some(true) {
                    self.info.verified = false;
                    self.info.notes.push(format!(
                        "{dev}: write protection not confirmed at the end of the acquisition"
                    ));
                }
            }
        }
        self.release_inner();
        self.info.clone()
    }

    /// Restore the previous state; returns the report.
    pub fn release(mut self) -> WriteBlockInfo {
        self.release_inner();
        std::mem::take(&mut self.info)
    }

    fn release_inner(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if self.undo.is_empty() {
            return;
        }
        let mut ok = true;
        for u in self.undo.drain(..).rev() {
            if let Err(e) = platform::undo(&u) {
                ok = false;
                self.info.notes.push(format!("Lifting: {e}"));
            }
        }
        self.info.restored = Some(ok);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.release_inner();
    }
}

/// A source whose disk is write-protected: every reopening checks the protection.
pub(crate) struct GuardedSource {
    inner: Box<dyn Source>,
    guard: Arc<Mutex<Guard>>,
}

impl GuardedSource {
    pub(crate) fn new(inner: Box<dyn Source>, guard: Arc<Mutex<Guard>>) -> GuardedSource {
        GuardedSource { inner, guard }
    }
}

impl Source for GuardedSource {
    fn info(&self) -> &SourceInfo {
        self.inner.info()
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn reopen(&mut self) -> io::Result<()> {
        let r = self.inner.reopen();
        let mut g = self.guard.lock().unwrap_or_else(|p| p.into_inner());
        match &r {
            Ok(()) => g.recheck(),
            Err(e) if is_other_medium(e) => g.disk_replaced(),
            Err(_) => {}
        }
        r
    }
    fn set_direct(&mut self, direct: bool) {
        self.inner.set_direct(direct);
    }
    fn warnings(&self) -> Vec<String> {
        self.inner.warnings()
    }
    fn damaged_ranges(&self) -> Vec<crate::util::BadRange> {
        self.inner.damaged_ranges()
    }
}

/// Sets the software write block for the disk of `source`. A file or an
/// existing image is only read; there is nothing to set for it (no error). If the
/// protection fails for a disk, that is an error: the acquisition should then not start.
pub fn protect(source: &Path) -> io::Result<Guard> {
    let policy = policy_status();
    let mut g = Guard {
        info: WriteBlockInfo {
            policy_new_devices: policy.supported.then_some(policy.active),
            ..WriteBlockInfo::default()
        },
        source: source.to_path_buf(),
        undo: Vec::new(),
        released: false,
    };
    if !is_device(source) {
        g.info
            .notes
            .push("not applicable: source is a file or an image (only read)".into());
        return Ok(g);
    }
    platform::protect(source, &mut g.info, &mut g.undo)?;
    g.info.applied = true;
    Ok(g)
}

/// State of the protection for newly connected disks.
pub fn policy_status() -> PolicyStatus {
    platform::policy_status()
}

/// Turn the protection for newly connected disks on or off.
pub fn set_policy(on: bool) -> io::Result<PolicyStatus> {
    platform::set_policy(on)?;
    Ok(platform::policy_status())
}

/// Disk or partition (Linux: block device; Windows: `\\.\…`)?
fn is_device(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if std::fs::metadata(p).is_ok_and(|m| m.file_type().is_block_device()) {
            return true;
        }
    }
    crate::source::is_device_path(p)
}

#[cfg(any(target_os = "linux", windows))]
fn denied(what: &str, admin: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{what}: needs {admin} privileges"),
    )
}

// ------------------------------------------------------------------------------------------ Linux

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::fs::{self, File};
    use std::os::unix::io::AsRawFd;
    use std::path::PathBuf;

    /// `_IO(0x12, 93)` and `_IO(0x12, 94)`.
    const BLKROSET: libc::c_ulong = 0x125d;
    const BLKROGET: libc::c_ulong = 0x125e;
    const RULE: &str = "/run/udev/rules.d/00-flown6-writeblock.rules";

    fn get_ro(f: &File) -> io::Result<bool> {
        let mut v: libc::c_int = 0;
        // SAFETY: valid descriptor, pointer to an int.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), BLKROGET as _, &mut v) };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(v != 0)
    }

    fn set_ro(dev: &Path, ro: bool) -> io::Result<()> {
        let f = File::open(dev)?;
        let v: libc::c_int = ro.into();
        // SAFETY: valid descriptor, pointer to an int.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), BLKROSET as _, &v) };
        if r != 0 {
            let e = io::Error::last_os_error();
            return Err(
                if e.raw_os_error() == Some(libc::EACCES) || e.raw_os_error() == Some(libc::EPERM) {
                    denied(&format!("write-protect {}", dev.display()), "root")
                } else {
                    io::Error::new(e.kind(), format!("{}: {e}", dev.display()))
                },
            );
        }
        Ok(())
    }

    /// Whole disk (`sdb`) for a device name (`sdb` or `sdb1`).
    fn whole_disk(name: &str) -> String {
        let sys = Path::new("/sys/class/block").join(name);
        if sys.join("partition").is_file()
            && let Some(parent) = fs::canonicalize(&sys)
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        {
            return parent;
        }
        name.to_string()
    }

    fn partitions(disk: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(Path::new("/sys/class/block").join(disk))
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().join("partition").is_file())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Names in a folder of a block device (`slaves`: devices below it, `holders`: on it).
    fn linked(name: &str, dir: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(Path::new("/sys/class/block").join(name).join(dir))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// All block devices to protect for a source: the physical disks below it (LUKS, LVM and
    /// RAID volumes lie on them), their partitions and the volumes on them. Protecting only the
    /// mapped device would leave the disk itself writable.
    fn stack(source: &Path) -> io::Result<Vec<String>> {
        let real = fs::canonicalize(source)?;
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| io::Error::other("device name missing"))?;
        let mut names: Vec<String> = Vec::new();
        // Downwards to the physical disks.
        let mut todo = vec![name];
        while let Some(n) = todo.pop() {
            let disk = whole_disk(&n);
            if !names.contains(&disk) {
                todo.extend(linked(&disk, "slaves"));
                names.push(disk);
            }
        }
        // Upwards: partitions and the volumes on them.
        let mut i = 0;
        while i < names.len() {
            let mut up = partitions(&names[i]);
            up.extend(linked(&names[i], "holders"));
            for n in up {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            i += 1;
        }
        Ok(names)
    }

    pub fn devices(source: &Path) -> io::Result<Vec<String>> {
        Ok(stack(source)?.iter().map(|n| format!("/dev/{n}")).collect())
    }

    pub fn state(dev: &str) -> Option<bool> {
        File::open(dev).and_then(|f| get_ro(&f)).ok()
    }

    pub fn set(dev: &str) -> io::Result<()> {
        set_ro(Path::new(dev), true)
    }

    /// Is one of the devices mounted writable? (Returns the mount points.)
    fn mounted_rw(names: &[String]) -> Vec<String> {
        let Ok(m) = fs::read_to_string("/proc/self/mounts") else {
            return Vec::new();
        };
        m.lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let dev = it.next()?;
                let mp = it.next()?;
                let _fs = it.next()?;
                let opts = it.next()?;
                if !dev.starts_with("/dev/") {
                    return None;
                }
                // `/dev/mapper/…` is a link to `/dev/dm-N`.
                let real = fs::canonicalize(dev).unwrap_or_else(|_| PathBuf::from(dev));
                let name = real.file_name()?.to_string_lossy().into_owned();
                (names.contains(&name) && opts.split(',').any(|o| o == "rw"))
                    .then(|| mp.to_string())
            })
            .collect()
    }

    pub fn protect(
        source: &Path,
        info: &mut WriteBlockInfo,
        undo: &mut Vec<String>,
    ) -> io::Result<()> {
        let names = stack(source)?;
        let ours = |p: &str| names.iter().any(|n| p == format!("/dev/{n}"));
        let st = crate::source::list_storage();
        // A system on a RAID or an LVM volume across several disks is a group; its members are
        // the partitions or disks below it.
        if st.devices.iter().any(|d| d.system && ours(&d.info.path))
            || st
                .groups
                .iter()
                .any(|g| g.system && (ours(&g.info.path) || g.info.members.iter().any(|m| ours(m))))
        {
            return Err(io::Error::other(
                "the system disk cannot be write-protected",
            ));
        }
        let busy = mounted_rw(&names);
        if !busy.is_empty() {
            info.notes.push(format!(
                "mounted writable: {} – the file system may already have been changed",
                busy.join(", ")
            ));
        }
        info.method = "BLKROSET".into();
        let mut all_before = true;
        for n in &names {
            let dev = PathBuf::from(format!("/dev/{n}"));
            let before = File::open(&dev).and_then(|f| get_ro(&f))?;
            all_before &= before;
            info.devices.push(dev.display().to_string());
            if !before {
                if let Err(e) = set_ro(&dev, true) {
                    // Reset devices already set.
                    for u in undo.drain(..).rev() {
                        let _ = super::platform::undo(&u);
                    }
                    return Err(e);
                }
                undo.push(dev.display().to_string());
            }
        }
        info.already_read_only = all_before;
        info.verified = info.devices.iter().all(|d| state(d) == Some(true));
        if !info.verified {
            return Err(io::Error::other(
                "Write protection set, but not confirmed by the kernel",
            ));
        }
        Ok(())
    }

    pub fn undo(dev: &str) -> io::Result<()> {
        set_ro(Path::new(dev), false)
    }

    fn blockdev() -> Option<PathBuf> {
        [
            "/usr/sbin/blockdev",
            "/sbin/blockdev",
            "/usr/bin/blockdev",
            "/bin/blockdev",
        ]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
    }

    pub fn rule_text(blockdev: &Path) -> String {
        let b = blockdev.display();
        format!(
            "# FLOW software write block (ADR 0035): newly connected USB and SD/MMC disks\n\
             # write-protected and not mounted automatically. Volatile (/run), gone after reboot.\n\
             ACTION==\"add\", SUBSYSTEM==\"block\", ENV{{ID_BUS}}==\"usb\", RUN+=\"{b} --setro $devnode\", ENV{{UDISKS_IGNORE}}=\"1\", ENV{{UDISKS_AUTO}}=\"0\"\n\
             ACTION==\"add\", SUBSYSTEM==\"block\", KERNEL==\"mmcblk[0-9]*\", RUN+=\"{b} --setro $devnode\", ENV{{UDISKS_IGNORE}}=\"1\", ENV{{UDISKS_AUTO}}=\"0\"\n"
        )
    }

    /// Make udev re-read the rules. Runs as root: `udevadm` only via a fixed path,
    /// never via `PATH`.
    fn reload() {
        let udevadm = [
            "/usr/bin/udevadm",
            "/bin/udevadm",
            "/usr/sbin/udevadm",
            "/sbin/udevadm",
        ]
        .iter()
        .map(Path::new)
        .find(|p| p.is_file());
        if let Some(u) = udevadm {
            let _ = std::process::Command::new(u)
                .args(["control", "--reload"])
                .stdin(std::process::Stdio::null())
                .status();
        }
    }

    pub fn policy_status() -> PolicyStatus {
        let mut notes = Vec::new();
        if crate::is_wsl() {
            notes.push("WSL: newly connected Windows disks do not appear here; turn on the protection in FLOW under Windows".into());
        }
        PolicyStatus {
            supported: true,
            active: Path::new(RULE).is_file(),
            automount: None,
            // SAFETY: geteuid has no preconditions.
            can_change: unsafe { libc::geteuid() } == 0,
            method: format!("udev rule {RULE}"),
            notes,
        }
    }

    pub fn set_policy(on: bool) -> io::Result<()> {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            return Err(denied("Write protection for new disks", "root"));
        }
        if on {
            let b = blockdev().ok_or_else(|| io::Error::other("blockdev not found"))?;
            fs::create_dir_all("/run/udev/rules.d")?;
            fs::write(RULE, rule_text(&b))?;
        } else if Path::new(RULE).exists() {
            fs::remove_file(RULE)?;
        }
        reload();
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------- Windows

#[cfg(windows)]
mod platform {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DISK_ATTRIBUTE_READ_ONLY, GET_DISK_ATTRIBUTES, IOCTL_DISK_GET_DISK_ATTRIBUTES,
        IOCTL_DISK_IS_WRITABLE, IOCTL_DISK_SET_DISK_ATTRIBUTES, SET_DISK_ATTRIBUTES,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };

    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    /// `CTL_CODE('m', 15, METHOD_BUFFERED, FILE_ANY_ACCESS)` or `(…, 16, …, READ|WRITE)`.
    const IOCTL_MOUNTMGR_QUERY_AUTO_MOUNT: u32 = 0x006D_003C;
    const IOCTL_MOUNTMGR_SET_AUTO_MOUNT: u32 = 0x006D_C040;
    const POLICY_KEY: &str = r"SYSTEM\CurrentControlSet\Control\StorageDevicePolicies";
    const STATE_KEY: &str = r"SOFTWARE\FLOW\WriteBlock";
    /// No value present (for restoring).
    const ABSENT: u32 = u32::MAX;

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    fn ioctl(f: &File, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<u32> {
        let mut got = 0u32;
        // SAFETY: the handle lives across the call; buffer and lengths match.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle() as _,
                code,
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                input.len() as u32,
                if out.is_empty() {
                    std::ptr::null_mut()
                } else {
                    out.as_mut_ptr().cast()
                },
                out.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(got)
    }

    fn open_rw(path: &str) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    denied(&format!("write-protect {path}"), "administrator")
                } else {
                    io::Error::new(e.kind(), format!("{path}: {e}"))
                }
            })
    }

    fn as_bytes<T>(v: &T) -> &[u8] {
        // SAFETY: POD struct from windows-sys, fully initialized.
        unsafe {
            std::slice::from_raw_parts((v as *const T).cast::<u8>(), std::mem::size_of::<T>())
        }
    }

    /// Numbers of the disks `\\.\PhysicalDriveN` below a source (disk or drive `\\.\E:`;
    /// several for a spanned volume).
    fn disks_of(source: &Path) -> io::Result<Vec<u32>> {
        let s = source.to_string_lossy().to_string();
        let lower = s.to_ascii_lowercase();
        if let Some(i) = lower.find("physicaldrive") {
            let n: u32 = s[i + "physicaldrive".len()..]
                .parse()
                .map_err(|_| io::Error::other("disk number unreadable"))?;
            return Ok(vec![n]);
        }
        let f = File::open(&s)?;
        let mut out = vec![0u8; 4096];
        let got = ioctl(&f, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut out)?;
        // Number of extents, then 24 bytes each from offset 8 with the disk number first.
        let count = u32::from_le_bytes(out[0..4].try_into().unwrap_or_default()) as usize;
        let mut v: Vec<u32> = out[..got as usize]
            .get(8..)
            .unwrap_or_default()
            .as_chunks::<24>()
            .0
            .iter()
            .take(count)
            .map(|e| u32::from_le_bytes([e[0], e[1], e[2], e[3]]))
            .collect();
        v.sort_unstable();
        v.dedup();
        if v.is_empty() {
            return Err(io::Error::other("disk of the drive cannot be determined"));
        }
        Ok(v)
    }

    fn name(n: u32) -> String {
        format!(r"\\.\PhysicalDrive{n}")
    }

    pub fn devices(source: &Path) -> io::Result<Vec<String>> {
        Ok(disks_of(source)?.into_iter().map(name).collect())
    }

    pub fn state(dev: &str) -> Option<bool> {
        writable(dev).map(|w| !w)
    }

    pub fn set(dev: &str) -> io::Result<()> {
        set_read_only(dev, true)
    }

    /// The disk Windows runs on is never write-protected. If it is not known which one that is,
    /// disk 0 (the usual one) is refused.
    pub fn refuse_system(n: u32, devices: &[crate::source::Device]) -> io::Result<()> {
        if devices
            .iter()
            .any(|d| d.system && d.info.path.eq_ignore_ascii_case(&name(n)))
        {
            return Err(io::Error::other(
                "the system disk cannot be write-protected",
            ));
        }
        if n == 0 && !devices.iter().any(|d| d.system) {
            return Err(io::Error::other(
                "the system disk could not be determined; PhysicalDrive0 is therefore not write-protected",
            ));
        }
        Ok(())
    }

    fn get_attrs(f: &File) -> io::Result<u64> {
        let mut out = vec![0u8; std::mem::size_of::<GET_DISK_ATTRIBUTES>()];
        ioctl(f, IOCTL_DISK_GET_DISK_ATTRIBUTES, &[], &mut out)?;
        // SAFETY: the buffer has exactly the size of the struct.
        let a: GET_DISK_ATTRIBUTES = unsafe { std::ptr::read_unaligned(out.as_ptr().cast()) };
        Ok(a.Attributes)
    }

    fn set_read_only(disk: &str, ro: bool) -> io::Result<()> {
        let f = open_rw(disk)?;
        let a = SET_DISK_ATTRIBUTES {
            Version: std::mem::size_of::<SET_DISK_ATTRIBUTES>() as u32,
            Persist: false,
            Reserved1: [0; 3],
            Attributes: if ro { DISK_ATTRIBUTE_READ_ONLY } else { 0 },
            AttributesMask: DISK_ATTRIBUTE_READ_ONLY,
            Reserved2: [0; 4],
        };
        ioctl(&f, IOCTL_DISK_SET_DISK_ATTRIBUTES, as_bytes(&a), &mut [])
            .map_err(|e| io::Error::new(e.kind(), format!("{disk}: {e}")))?;
        Ok(())
    }

    /// `Some(true)`: writable; `Some(false)`: Windows reports write protection
    /// (`ERROR_WRITE_PROTECT`); `None`: unknown (disk not openable, other error). Only
    /// `Some(false)` counts as confirmed protection – an error must never pass as protected.
    fn writable(disk: &str) -> Option<bool> {
        const ERROR_WRITE_PROTECT: i32 = 19;
        let f = File::open(disk).ok()?;
        match ioctl(&f, IOCTL_DISK_IS_WRITABLE, &[], &mut []) {
            Ok(_) => Some(true),
            Err(e) if e.raw_os_error() == Some(ERROR_WRITE_PROTECT) => Some(false),
            Err(_) => None,
        }
    }

    pub fn protect(
        source: &Path,
        info: &mut WriteBlockInfo,
        undo: &mut Vec<String>,
    ) -> io::Result<()> {
        let disks = disks_of(source)?;
        let (devices, _) = crate::source::list_devices();
        for n in &disks {
            refuse_system(*n, &devices)?;
        }
        info.method = "IOCTL_DISK_SET_DISK_ATTRIBUTES (not persistent)".into();
        info.already_read_only = true;
        let r = disks.into_iter().map(name).try_for_each(|disk| {
            info.devices.push(disk.clone());
            let before = File::open(&disk)
                .and_then(|f| get_attrs(&f))
                .map(|a| a & DISK_ATTRIBUTE_READ_ONLY != 0)
                .unwrap_or(false);
            info.already_read_only &= before || writable(&disk) == Some(false);
            if !before {
                set_read_only(&disk, true)?;
                undo.push(disk.clone());
            }
            if writable(&disk) != Some(false) {
                return Err(io::Error::other(
                    "Write protection set, but not confirmed by Windows",
                ));
            }
            Ok(())
        });
        if r.is_err() {
            for d in undo.drain(..) {
                let _ = super::platform::undo(&d);
            }
            return r;
        }
        info.verified = true;
        Ok(())
    }

    pub fn undo(dev: &str) -> io::Result<()> {
        set_read_only(dev, false)
    }

    // --- Registry

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: valid, open key.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open_key(path: &str, access: u32) -> Option<Key> {
        let p = wide(path);
        let mut h: HKEY = std::ptr::null_mut();
        // SAFETY: NUL-terminated path, output pointer valid.
        let r = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, p.as_ptr(), 0, access, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    fn create_key(path: &str) -> io::Result<Key> {
        let p = wide(path);
        let mut h: HKEY = std::ptr::null_mut();
        // SAFETY: NUL-terminated path, output pointer valid.
        let r = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                p.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        };
        if r != ERROR_SUCCESS {
            return Err(if r == 5 {
                denied("Registry", "administrator")
            } else {
                io::Error::from_raw_os_error(r as i32)
            });
        }
        Ok(Key(h))
    }

    fn get_dword(k: &Key, name: &str) -> Option<u32> {
        let n = wide(name);
        let mut v = 0u32;
        let mut len = 4u32;
        let mut ty = 0u32;
        // SAFETY: buffer 4 bytes, length matches.
        let r = unsafe {
            RegQueryValueExW(
                k.0,
                n.as_ptr(),
                std::ptr::null(),
                &mut ty,
                (&mut v as *mut u32).cast(),
                &mut len,
            )
        };
        (r == ERROR_SUCCESS && ty == REG_DWORD).then_some(v)
    }

    fn set_dword(k: &Key, name: &str, v: u32) -> io::Result<()> {
        let n = wide(name);
        // SAFETY: 4-byte value.
        let r =
            unsafe { RegSetValueExW(k.0, n.as_ptr(), 0, REG_DWORD, (&v as *const u32).cast(), 4) };
        if r != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        Ok(())
    }

    fn delete_value(k: &Key, name: &str) {
        let n = wide(name);
        // SAFETY: NUL-terminated name.
        unsafe { RegDeleteValueW(k.0, n.as_ptr()) };
    }

    fn mount_manager() -> io::Result<File> {
        open_rw(r"\\.\MountPointManager")
    }

    fn automount() -> Option<bool> {
        let f = File::open(r"\\.\MountPointManager").ok()?;
        let mut out = [0u8; 4];
        ioctl(&f, IOCTL_MOUNTMGR_QUERY_AUTO_MOUNT, &[], &mut out).ok()?;
        Some(u32::from_le_bytes(out) == 1)
    }

    fn set_automount(on: bool) -> io::Result<()> {
        let f = mount_manager()?;
        ioctl(
            &f,
            IOCTL_MOUNTMGR_SET_AUTO_MOUNT,
            &u32::from(on).to_le_bytes(),
            &mut [],
        )?;
        Ok(())
    }

    pub fn policy_status() -> PolicyStatus {
        let active =
            open_key(POLICY_KEY, KEY_READ).and_then(|k| get_dword(&k, "WriteProtect")) == Some(1);
        PolicyStatus {
            supported: true,
            active,
            automount: automount(),
            can_change: open_key(r"SYSTEM\CurrentControlSet\Control", KEY_SET_VALUE).is_some(),
            method: r"HKLM\…\StorageDevicePolicies\WriteProtect + automount off".into(),
            notes: vec![
                "Applies to USB disks connected after turning it on; reconnect disks that are already connected.".into(),
            ],
        }
    }

    pub fn set_policy(on: bool) -> io::Result<()> {
        let policy = create_key(POLICY_KEY)?;
        let state = create_key(STATE_KEY)?;
        if on {
            // Remember the previous state only on the first turn-on.
            if get_dword(&state, "Active") != Some(1) {
                set_dword(
                    &state,
                    "PrevWriteProtect",
                    get_dword(&policy, "WriteProtect").unwrap_or(ABSENT),
                )?;
                set_dword(
                    &state,
                    "PrevAutoMount",
                    automount().map_or(ABSENT, u32::from),
                )?;
            }
            set_dword(&policy, "WriteProtect", 1)?;
            set_automount(false)?;
            set_dword(&state, "Active", 1)?;
        } else {
            match get_dword(&state, "PrevWriteProtect") {
                Some(ABSENT) | None => delete_value(&policy, "WriteProtect"),
                Some(v) => set_dword(&policy, "WriteProtect", v)?,
            }
            match get_dword(&state, "PrevAutoMount") {
                Some(0) => set_automount(false)?,
                _ => set_automount(true)?,
            }
            set_dword(&state, "Active", 0)?;
        }
        Ok(())
    }
}

// --------------------------------------------------------------------------------- other systems

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::*;

    pub fn protect(_: &Path, _: &mut WriteBlockInfo, _: &mut Vec<String>) -> io::Result<()> {
        Err(io::Error::other(
            "Software write block is not implemented on this operating system",
        ))
    }

    pub fn devices(_: &Path) -> io::Result<Vec<String>> {
        Ok(Vec::new())
    }

    pub fn state(_: &str) -> Option<bool> {
        None
    }

    pub fn set(_: &str) -> io::Result<()> {
        Err(io::Error::other(
            "Software write block is not implemented on this operating system",
        ))
    }

    pub fn undo(_: &str) -> io::Result<()> {
        Ok(())
    }

    pub fn policy_status() -> PolicyStatus {
        PolicyStatus::default()
    }

    pub fn set_policy(_: bool) -> io::Result<()> {
        Err(io::Error::other(
            "Software write block is not implemented on this operating system",
        ))
    }
}

#[cfg(test)]
mod recheck_tests {
    use super::*;
    use std::cell::RefCell;

    fn info() -> WriteBlockInfo {
        WriteBlockInfo {
            applied: true,
            verified: true,
            devices: vec!["d1".into(), "d2".into()],
            ..WriteBlockInfo::default()
        }
    }

    /// A reconnected disk is protected again and the gap is in the report.
    #[test]
    fn lost_protection_is_set_again_and_reported() {
        let protected = RefCell::new(vec!["d1".to_string()]);
        let state = |d: &str| Some(protected.borrow().iter().any(|p| p == d));
        let set = |d: &str| {
            protected.borrow_mut().push(d.into());
            Ok(())
        };
        let (mut i, mut undo) = (info(), Vec::new());
        protect_again(&mut i, &mut undo, &state, &set);
        assert!(i.verified);
        assert_eq!(undo, ["d2"]);
        assert_eq!(i.notes.len(), 1, "{:?}", i.notes);
        assert!(i.summary().contains("d2 was no longer write-protected"));
        // Still protected: nothing more to say.
        protect_again(&mut i, &mut undo, &state, &set);
        assert_eq!((i.notes.len(), undo.len()), (1, 1));
    }

    /// What the operating system does not confirm is not reported as protected.
    #[test]
    fn unconfirmed_protection_is_not_claimed() {
        for (state, set) in [
            (None, Ok(())),
            (Some(false), Ok(())),
            (Some(false), Err("denied")),
        ] {
            let (mut i, mut undo) = (info(), Vec::new());
            protect_again(&mut i, &mut undo, &|_| state, &|_| {
                set.map_err(io::Error::other)
            });
            assert!(!i.verified && undo.is_empty(), "{i:?}");
            assert!(i.summary().contains("not confirmed"), "{}", i.summary());
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_the_system_disk_is_refused() {
        let dev = |n: u32, system: bool| crate::source::Device {
            info: SourceInfo {
                path: format!(r"\\.\PhysicalDrive{n}"),
                ..SourceInfo::default()
            },
            partitions: Vec::new(),
            readable: true,
            note: None,
            system,
        };
        let known = [dev(0, false), dev(1, true)];
        assert!(platform::refuse_system(0, &known).is_ok());
        assert!(platform::refuse_system(1, &known).is_err());
        let unknown = [dev(0, false), dev(1, false)];
        assert!(platform::refuse_system(0, &unknown).is_err());
        assert!(platform::refuse_system(1, &unknown).is_ok());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn rule_uses_blockdev_and_disables_automount() {
        let r = platform::rule_text(Path::new("/usr/sbin/blockdev"));
        assert!(r.contains("RUN+=\"/usr/sbin/blockdev --setro $devnode\""));
        assert!(r.contains("ENV{ID_BUS}==\"usb\""));
        assert!(r.contains("UDISKS_AUTO}=\"0\""));
        assert!(!r.contains("{{"));
    }

    #[test]
    fn file_source_is_not_applicable() {
        let d = tempfile::tempdir().expect("tmp");
        let f = d.path().join("x.bin");
        std::fs::write(&f, [0u8; 512]).expect("write");
        let g = protect(&f).expect("protect");
        assert!(!g.info.applied);
        let info = g.release();
        assert_eq!(info.restored, None);
        assert!(info.summary().starts_with("not set"));
    }

    #[test]
    fn summary_mentions_restore() {
        let i = WriteBlockInfo {
            applied: true,
            method: "BLKROSET".into(),
            devices: vec!["/dev/sdb".into(), "/dev/sdb1".into()],
            verified: true,
            restored: Some(true),
            ..Default::default()
        };
        assert_eq!(
            i.summary(),
            "active (BLKROSET; /dev/sdb, /dev/sdb1), lifted after the acquisition"
        );
    }
}
