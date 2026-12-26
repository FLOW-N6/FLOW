//! Sources of an acquisition: disks (`/dev/sdX`, `\\.\PhysicalDriveN`), partitions, single
//! files and existing images (E01, AFF4, VMDK, … via `flown6-image`, for conversions).
//!
//! Sources are opened read-only. Reads are always aligned to sectors.
//! For rescuing damaged disks a source can read without the page cache (Linux:
//! `O_DIRECT`), so that the kernel does not hide or multiply read errors through read-ahead.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What is known about a source (for report, E01 header and AFF4 metadata).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    /// Path as given (`/dev/sdb`, `\\.\PhysicalDrive1`, file).
    pub path: String,
    /// `disk`, `partition`, `file` or `image` (existing image, e.g. `e01`).
    pub kind: String,
    /// For `image`: container format (`e01`, `aff4`, `vmdk`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub size: u64,
    pub sector_size: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical_sector_size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    #[serde(default)]
    pub removable: bool,
    /// Reported as write-protected by the operating system (hardware write blocker or `blockdev --setro`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Already unlocked encrypted volume that delivers plaintext (Windows drive with
    /// BitLocker, Linux dm-crypt), e.g. `BitLocker` or `dm-crypt LUKS2` (ADR 0023).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlocked: Option<String>,
    /// File system according to the operating system (`ntfs`, `ext4`, `apfs`, …), if known (ADR 0061).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
    /// Volume label according to the operating system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Where the volume is mounted on this computer (`/`, `C:\`, `/Volumes/USB`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
    /// Volumes lying exactly on this device (LUKS, LVM on a partition, APFS container
    /// on a physical store, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<SourceInfo>,
    /// For compound volumes (RAID, LVM across several disks, spanned Windows volumes,
    /// APFS Fusion): the devices it consists of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
}

/// Note in the report of a physical disk: FLOW takes the size from the operating system and does
/// not look for areas the disk hides from it (ATA Host Protected Area, Device Configuration
/// Overlay).
pub const HIDDEN_AREAS_NOTE: &str = "The size of the disk is the one the operating system reports. Hidden areas of the disk (HPA, DCO) were not checked; if there are any, they are not in the image.";

impl SourceInfo {
    /// A whole physical disk – not a partition, volume, file or image, and not a device the
    /// system only assembles (Linux loop, device mapper, MD-RAID, RAM and network block devices).
    pub fn is_physical_disk(&self) -> bool {
        const VIRTUAL: [&str; 6] = ["loop", "dm-", "md", "ram", "zram", "nbd"];
        self.kind == "disk"
            && !self.path.strip_prefix("/dev/").is_some_and(|n| {
                n.starts_with("mapper/") || VIRTUAL.iter().any(|v| n.starts_with(v))
            })
    }
}

/// A readable source. `read_at` returns exactly `buf.len()` bytes or an error.
pub trait Source: Send {
    fn info(&self) -> &SourceInfo;
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Reopen after an error (device hangs, USB reconnected).
    fn reopen(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// From now on read without page cache and read-ahead (rescue); a no-op without support.
    fn set_direct(&mut self, _direct: bool) {}

    fn size(&self) -> u64 {
        self.info().size
    }
    /// Sector size; unknown (0) counts as 512, implausibly large values are capped at 64 KiB
    /// (buffers and retries depend on it).
    fn sector_size(&self) -> u32 {
        match self.info().sector_size {
            0 => 512,
            s => s.min(MAX_SECTOR),
        }
    }
    /// Notes from the source itself (e.g. damage of an existing image: missing segments,
    /// destroyed tables), for report and error log.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
    /// Ranges the source itself could only deliver as zeros (damaged or missing
    /// chunks of an existing image), as (offset, length), ascending; for map and report.
    fn damaged_ranges(&self) -> Vec<crate::util::BadRange> {
        Vec::new()
    }
}

/// The path now leads to another medium than the one opened at the start.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct OtherMedium(String);

/// Error of [`Source::reopen`] when the path now leads to another medium: reading on would mix
/// two disks in one image, so waiting or retrying is no use. Kind `NotConnected`, like a disk
/// that is gone for good.
pub(crate) fn other_medium(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, OtherMedium(msg))
}

pub(crate) fn is_other_medium(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<OtherMedium>())
}

/// Largest assumed sector size.
pub const MAX_SECTOR: u32 = 64 << 10;

// ------------------------------------------------------------------ Disks and files

/// Disk, partition or file.
pub struct FileSource {
    info: SourceInfo,
    path: PathBuf,
    file: File,
    #[cfg(target_os = "linux")]
    direct: Option<DirectReader>,
}

impl FileSource {
    pub fn open(path: &Path) -> io::Result<FileSource> {
        let file = open_read(path)?;
        let mut info = probe(path, &file)?;
        if info.size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is empty or its size is unknown", path.display()),
            ));
        }
        info.path = path.display().to_string();
        Ok(FileSource {
            info,
            path: path.to_path_buf(),
            file,
            #[cfg(target_os = "linux")]
            direct: None,
        })
    }
}

fn open_read(path: &Path) -> io::Result<File> {
    // A FIFO or socket as source: opening would hang until someone writes into it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if let Ok(md) = std::fs::metadata(path) {
            let t = md.file_type();
            if t.is_fifo() || t.is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "{} is a special file (FIFO/socket), neither a disk nor a file",
                        path.display()
                    ),
                ));
            }
        }
    }
    let file = open_file(path)?;
    #[cfg(windows)]
    if is_device_path(path) {
        allow_extended_dasd_io(&file);
    }
    Ok(file)
}

/// Windows: otherwise a volume (`\\.\C:`) only delivers the sectors the file system reports as its
/// size – with NTFS the last sector of the partition (the copy of the boot sector) would be missing
/// and appear as unreadable in the image. No effect on disks; an error is irrelevant.
#[cfg(windows)]
fn allow_extended_dasd_io(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_ALLOW_EXTENDED_DASD_IO;
    let mut got = 0u32;
    // SAFETY: the handle belongs to `file` and lives across the call; no buffers.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_ALLOW_EXTENDED_DASD_IO,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut got,
            std::ptr::null_mut(),
        );
    }
}

fn open_file(path: &Path) -> io::Result<File> {
    File::open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied {
            io::Error::new(
                e.kind(),
                if cfg!(windows) {
                    format!(
                        "No access to {} – devices can only be read as administrator",
                        path.display()
                    )
                } else {
                    format!(
                        "No access to {} – devices can only be read as root or as a member of the group `disk`",
                        path.display()
                    )
                },
            )
        } else {
            e
        }
    })
}

impl Source for FileSource {
    fn info(&self) -> &SourceInfo {
        &self.info
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(d) = self.direct.as_mut() {
            return d.read_at(offset, buf);
        }
        read_exact_at(&self.file, offset, buf)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let file = open_read(&self.path)?;
        // After a reconnect the same path can lead to another disk (`/dev/sdb`,
        // `\\.\PhysicalDrive1` are given out anew).
        same_medium(&self.info, &probe(&self.path, &file)?)?;
        self.file = file;
        #[cfg(target_os = "linux")]
        if self.direct.is_some() {
            self.direct = DirectReader::open(&self.path, self.info.sector_size).ok();
        }
        Ok(())
    }

    fn set_direct(&mut self, direct: bool) {
        #[cfg(target_os = "linux")]
        {
            self.direct = if direct {
                DirectReader::open(&self.path, self.info.sector_size).ok()
            } else {
                None
            };
        }
        #[cfg(not(target_os = "linux"))]
        let _ = direct;
    }
}

/// Is `now` (after reopening) the medium opened at the start? Compared by size and, where both
/// are known, serial number and model.
fn same_medium(was: &SourceInfo, now: &SourceInfo) -> io::Result<()> {
    if now.size == 0 {
        // Card reader without card, disk still starting: not there (yet).
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{}: no medium", was.path),
        ));
    }
    let mut diff = Vec::new();
    if was.size != now.size {
        diff.push(format!("size {} instead of {} bytes", now.size, was.size));
    }
    let other = |a: &Option<String>, b: &Option<String>| -> Option<(String, String)> {
        let (a, b) = (a.as_deref()?.trim(), b.as_deref()?.trim());
        (a != b).then(|| (b.to_string(), a.to_string()))
    };
    if let Some((now, was)) = other(&was.serial, &now.serial) {
        diff.push(format!("serial number {now} instead of {was}"));
    }
    if let Some((now, was)) = other(&was.model, &now.model) {
        diff.push(format!("model {now} instead of {was}"));
    }
    if diff.is_empty() {
        return Ok(());
    }
    Err(other_medium(format!(
        "{} now leads to another medium ({}); reading stopped",
        was.path,
        diff.join(", ")
    )))
}

#[cfg(unix)]
fn read_exact_at(f: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, offset)
}

#[cfg(windows)]
fn read_exact_at(f: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("Read past the end at {offset}"),
            ));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// Reading with `O_DIRECT` into an aligned buffer (Linux).
#[cfg(target_os = "linux")]
struct DirectReader {
    file: File,
    /// Alignment of the buffer in memory.
    align: usize,
    /// Grid for offset and length. The sector size, so that a read only touches the requested
    /// sectors: extended to a coarser grid, an unreadable sector would drag its
    /// readable neighbours along (up to seven with 512-byte sectors).
    gran: usize,
    buf: Vec<u8>,
}

/// Range aligned to `gran` that contains `[offset, offset + len)`: (start, length).
#[cfg(target_os = "linux")]
fn direct_span(offset: u64, len: usize, gran: usize) -> (u64, usize) {
    let a = gran.max(1) as u64;
    let start = offset / a * a;
    let end = (offset + len as u64).div_ceil(a) * a;
    (start, (end - start) as usize)
}

#[cfg(target_os = "linux")]
impl DirectReader {
    fn open(path: &Path, sector: u32) -> io::Result<DirectReader> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECT)
            .open(path)?;
        // Page size as alignment suffices for every sector size up to 4 KiB.
        let align = (sector as usize).max(4096);
        let gran = if sector >= 512 && sector.is_power_of_two() {
            sector as usize
        } else {
            align
        };
        Ok(DirectReader {
            file,
            align,
            gran,
            buf: Vec::new(),
        })
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        match self.read_span(offset, out, self.gran) {
            // The sector grid is not enough everywhere (file on a file system with larger
            // blocks): then read permanently in the grid of the memory alignment.
            Err(e) if self.gran < self.align && e.raw_os_error() == Some(libc::EINVAL) => {
                self.gran = self.align;
                self.read_span(offset, out, self.gran)
            }
            r => r,
        }
    }

    fn read_span(&mut self, offset: u64, out: &mut [u8], gran: usize) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let (start, len) = direct_span(offset, out.len(), gran);
        if self.buf.len() < len + self.align {
            self.buf = vec![0u8; len + self.align];
        }
        let base = self.buf.as_ptr() as usize;
        let skip = (self.align - base % self.align) % self.align;
        let aligned = &mut self.buf[skip..skip + len];
        let mut done = 0usize;
        while done < len {
            let n = self
                .file
                .read_at(&mut aligned[done..], start + done as u64)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        let from = (offset - start) as usize;
        if done < from + out.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("Read past the end at {offset}"),
            ));
        }
        out.copy_from_slice(&aligned[from..from + out.len()]);
        Ok(())
    }
}

// ------------------------------------------------------------------ existing images

/// An existing image as source (conversion, e.g. E01 → AFF4, or from a raw intermediate image).
pub struct ImageFileSource {
    info: SourceInfo,
    dev: Arc<dyn flown6_image::BlockDevice>,
}

impl ImageFileSource {
    pub fn open(path: &Path) -> io::Result<ImageFileSource> {
        let c = flown6_image::open_container(path).map_err(|e| io::Error::other(e.to_string()))?;
        let flown6_image::Container::Block { device, kind, .. } = c else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is not a disk image (folder, archive or backup) – only block images can be converted",
                    path.display()
                ),
            ));
        };
        Ok(ImageFileSource {
            info: SourceInfo {
                path: path.display().to_string(),
                kind: "image".into(),
                container: Some(kind),
                size: device.size(),
                // As recorded in the image (E01 of a disk with 4096-byte sectors).
                sector_size: device
                    .sector_size()
                    .filter(|s| (512..=MAX_SECTOR).contains(s) && s.is_power_of_two())
                    .unwrap_or(512),
                ..SourceInfo::default()
            },
            dev: device,
        })
    }
}

impl Source for ImageFileSource {
    fn info(&self) -> &SourceInfo {
        &self.info
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.dev.read_exact_at(offset, buf)
    }

    fn warnings(&self) -> Vec<String> {
        let mut w = self.dev.warnings();
        let rec = self.dev.recorded_errors();
        if !rec.is_empty() {
            w.push(format!(
                "{} range(s) ({} bytes) were already recorded as unreadable when this image was made (error2)",
                rec.len(),
                rec.iter().map(|r| r.1).fold(0, u64::saturating_add)
            ));
        }
        w
    }

    fn damaged_ranges(&self) -> Vec<crate::util::BadRange> {
        let mut v = self.dev.damaged_ranges();
        v.extend(self.dev.recorded_errors());
        v
    }
}

/// Opens a source: container images (E01, AFF4, VMDK, …) via `flown6-image`, otherwise disk,
/// partition or file unchanged.
pub fn open_source(path: &Path) -> io::Result<Box<dyn Source>> {
    // The error names the source: "No such file or directory" alone does not say which path.
    let named = |e: io::Error| {
        let shown = path.display().to_string();
        if e.to_string().contains(&shown) {
            e
        } else {
            io::Error::new(e.kind(), format!("{shown}: {e}"))
        }
    };
    if !is_device_path(path) && path.is_file() && is_container(path).map_err(named)? {
        return Ok(Box::new(ImageFileSource::open(path).map_err(named)?));
    }
    Ok(Box::new(FileSource::open(path).map_err(named)?))
}

/// Detect the container format (everything except raw); raw files are read 1:1. A raw image in
/// segments (`.001`, `.002`, …) counts as a container: otherwise only the first segment would be read.
/// A file that is a disk image by signature or extension but cannot be opened is an error: read
/// 1:1, the container file itself would be acquired in place of the disk in it.
fn is_container(path: &Path) -> io::Result<bool> {
    match flown6_image::open_container(path) {
        Ok(flown6_image::Container::Block { kind, files, .. }) => {
            Ok(kind != "raw" || files.len() > 1)
        }
        Err(e) if is_disk_image(path) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is a disk image that cannot be opened: {e}",
                path.display()
            ),
        )),
        _ => Ok(false),
    }
}

/// Disk image formats by signature or, with a destroyed header, by extension.
fn is_disk_image(path: &Path) -> bool {
    use std::io::Read;
    const EXTS: &[&str] = &[
        "e01", "ex01", "s01", "aff4", "aff", "vmdk", "vhd", "vhdx", "qcow2", "vdi",
    ];
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)))
    {
        return true;
    }
    let mut head = Vec::new();
    let read = File::open(path).and_then(|f| f.take(8).read_to_end(&mut head));
    read.is_ok()
        && (flown6_image::container::ewf::is_ewf(&head)
            || head.starts_with(b"KDMV")
            || head.starts_with(b"vhdxfile")
            || head.starts_with(b"QFI\xfb"))
}

/// `\\.\PhysicalDrive1`, `\\.\D:`, `\\?\GLOBALROOT\…`, `\\?\Volume{…}` (Windows device names).
pub fn is_device_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with(r"\\.\")
        || s.starts_with(r"\\?\GLOBALROOT")
        || s.starts_with(r"\\?\Volume{")
        || s.starts_with("//./")
}

// ------------------------------------------------------------------ Size and device data

fn probe(path: &Path, file: &File) -> io::Result<SourceInfo> {
    // Windows: devices (`\\.\PhysicalDriveN`, `\\.\D:`) do not support GetFileInformationByHandle
    // (`metadata()` fails with "Incorrect function"); they are only queried via IOCTLs.
    if cfg!(windows) && is_device_path(path) {
        return platform::probe_device(path, file);
    }
    let md = file.metadata()?;
    if md.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is a folder – acquire it logically with `--select` (AFF4-L or ZIP)",
                path.display()
            ),
        ));
    }
    if md.is_file() {
        return Ok(SourceInfo {
            kind: "file".into(),
            size: md.len(),
            sector_size: 512,
            ..SourceInfo::default()
        });
    }
    platform::probe_device(path, file)
}

/// A disk in the device list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    #[serde(flatten)]
    pub info: SourceInfo,
    /// Partitions (Linux) or drives with letters (Windows).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partitions: Vec<SourceInfo>,
    /// May this program read the device? Otherwise `note` says what is missing.
    pub readable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Contains the system FLOW runs on (root or system partition).
    #[serde(default)]
    pub system: bool,
}

/// Disks of this computer. `hints` explains why a list may be empty or incomplete
/// (e.g. WSL without access to the Windows disks).
pub fn list_devices() -> (Vec<Device>, Vec<String>) {
    let s = list_storage();
    (s.devices, s.hints)
}

/// All storage devices of this computer as a tree (ADR 0061).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Storage {
    /// Physical disks with their partitions or volumes and the volumes on them
    /// (`SourceInfo::children`).
    pub devices: Vec<Device>,
    /// Volumes across several devices (RAID, LVM, spanned volumes, APFS Fusion): one level
    /// above the disks, `info.members` names the devices involved.
    pub groups: Vec<Device>,
    pub hints: Vec<String>,
}

/// Disks, volumes and compound volumes of this computer.
pub fn list_storage() -> Storage {
    platform::list_storage()
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::collections::HashMap;
    use std::fs;

    fn sys(dev: &Path, rel: &str) -> Option<String> {
        fs::read_to_string(dev.join(rel))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn sys_num(dev: &Path, rel: &str) -> Option<u64> {
        sys(dev, rel)?.parse().ok()
    }

    /// Serial number from `device/serial` (NVMe, MMC) or VPD page 0x80 (SCSI/SATA/USB).
    fn serial(sysdir: &Path) -> Option<String> {
        if let Some(s) = sys(sysdir, "device/serial") {
            return Some(s);
        }
        let v = fs::read(sysdir.join("device/vpd_pg80")).ok()?;
        let s = String::from_utf8_lossy(v.get(4..)?).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn info_for(sysdir: &Path, name: &str, partition: bool) -> SourceInfo {
        let logical = sys_num(sysdir, "queue/logical_block_size")
            .or_else(|| {
                sysdir
                    .parent()
                    .and_then(|p| sys_num(p, "queue/logical_block_size"))
            })
            .unwrap_or(512) as u32;
        let physical = sys_num(sysdir, "queue/physical_block_size")
            .or_else(|| {
                sysdir
                    .parent()
                    .and_then(|p| sys_num(p, "queue/physical_block_size"))
            })
            .map(|v| v as u32);
        let base = if partition {
            sysdir.parent().map(Path::to_path_buf).unwrap_or_default()
        } else {
            sysdir.to_path_buf()
        };
        let bus = if name.starts_with("nvme") {
            Some("NVMe".to_string())
        } else if name.starts_with("mmcblk") {
            Some("SD/MMC".to_string())
        } else if fs::canonicalize(base.join("device"))
            .ok()
            .is_some_and(|p| p.to_string_lossy().contains("/usb"))
        {
            Some("USB".to_string())
        } else if name.starts_with("loop") {
            Some("Loop".to_string())
        } else {
            None
        };
        SourceInfo {
            path: format!("/dev/{name}"),
            kind: if partition { "partition" } else { "disk" }.into(),
            container: None,
            size: sys_num(sysdir, "size").unwrap_or(0) * 512,
            sector_size: logical,
            physical_sector_size: physical,
            vendor: sys(&base, "device/vendor"),
            model: sys(&base, "device/model"),
            serial: serial(&base),
            bus,
            removable: sys_num(&base, "removable") == Some(1),
            read_only: sys_num(sysdir, "ro").map(|v| v == 1),
            unlocked: None,
            ..SourceInfo::default()
        }
    }

    pub fn probe_device(path: &Path, file: &File) -> io::Result<SourceInfo> {
        use std::io::{Seek, SeekFrom};
        let mut f = file.try_clone()?;
        let size = f.seek(SeekFrom::End(0))?;
        f.seek(SeekFrom::Start(0))?;
        // Associated /sys/class/block/<name> via the name after /dev (symlinks resolved).
        let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sysdir = fs::canonicalize(Path::new("/sys/class/block").join(&name)).ok();
        let mut info = match &sysdir {
            Some(d) => info_for(d, &name, d.join("partition").exists()),
            None => SourceInfo {
                kind: "disk".into(),
                sector_size: 512,
                ..SourceInfo::default()
            },
        };
        info.size = size;
        Ok(info)
    }

    /// `maj:min` → (mount points, file system) from `/proc/self/mountinfo`.
    fn mountinfo() -> HashMap<String, (Vec<String>, Option<String>)> {
        let mut out: HashMap<String, (Vec<String>, Option<String>)> = HashMap::new();
        let Ok(m) = fs::read_to_string("/proc/self/mountinfo") else {
            return out;
        };
        for l in m.lines() {
            let f: Vec<&str> = l.split(' ').collect();
            let Some(sep) = f.iter().position(|x| *x == "-") else {
                continue;
            };
            let (Some(dev), Some(mnt), Some(fstype)) = (f.get(2), f.get(4), f.get(sep + 1)) else {
                continue;
            };
            let e = out.entry((*dev).to_string()).or_default();
            let mnt = unescape_mount(mnt);
            if !e.0.contains(&mnt) {
                e.0.push(mnt);
            }
            e.1.get_or_insert_with(|| (*fstype).to_string());
        }
        out
    }

    /// `\040` (space) etc. in paths from `mountinfo`.
    fn unescape_mount(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\'
                && i + 3 < b.len()
                && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
            {
                out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
                i += 4;
                continue;
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// File system and label from the udev database (without reading the disk).
    fn udev(dev: &str) -> (Option<String>, Option<String>) {
        let Ok(d) = fs::read_to_string(format!("/run/udev/data/b{dev}")) else {
            return (None, None);
        };
        let get = |k: &str| {
            d.lines()
                .find_map(|l| l.strip_prefix(&format!("E:{k}=")))
                .map(str::to_string)
                .filter(|v| !v.is_empty())
        };
        (
            get("ID_FS_TYPE"),
            get("ID_FS_LABEL").or_else(|| get("ID_PART_ENTRY_NAME")),
        )
    }

    struct Ctx {
        mounts: HashMap<String, (Vec<String>, Option<String>)>,
        system_mounts: Vec<&'static str>,
    }

    impl Ctx {
        /// Does this device hold the running system?
        fn is_system(&self, info: &SourceInfo) -> bool {
            info.mounts
                .iter()
                .any(|m| self.system_mounts.contains(&m.as_str()))
                || info.children.iter().any(|c| self.is_system(c))
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Adds file system, label, mount points and the volumes on it.
    fn decorate(ctx: &Ctx, sysdir: &Path, info: &mut SourceInfo, depth: u32) {
        if let Some(dev) = sys(sysdir, "dev") {
            let (fstype, label) = udev(&dev);
            if let Some((mnts, mfs)) = ctx.mounts.get(&dev) {
                info.mounts = mnts.clone();
                info.filesystem = mfs.clone();
            }
            if fstype.is_some() {
                info.filesystem = fstype;
            }
            info.label = label;
        }
        if depth > 8 {
            return;
        }
        // Holders with exactly this one underlying device hang below it; those across several devices
        // are compound volumes (one level higher, see `list_storage`).
        for h in entries(&sysdir.join("holders")) {
            let hdir = Path::new("/sys/block").join(&h);
            if entries(&hdir.join("slaves")).len() != 1 {
                continue;
            }
            info.children.push(holder(ctx, &hdir, &h, depth + 1));
        }
    }

    /// A device mapper device or an MD RAID.
    fn holder(ctx: &Ctx, dir: &Path, name: &str, depth: u32) -> SourceInfo {
        let mut info = info_for(dir, name, false);
        info.kind = "volume".into();
        info.bus = None;
        let slaves = entries(&dir.join("slaves"));
        let under: Vec<String> = slaves.iter().map(|s| format!("/dev/{s}")).collect();
        if name.starts_with("dm-") {
            let uuid = sys(dir, "dm/uuid").unwrap_or_default();
            let dm_name = sys(dir, "dm/name").unwrap_or_else(|| name.to_string());
            info.path = format!("/dev/mapper/{dm_name}");
            if let Some(rest) = uuid.strip_prefix("CRYPT-") {
                let kind = rest.split('-').next().unwrap_or("").to_ascii_uppercase();
                info.unlocked = Some(if kind.is_empty() || kind == "PLAIN" {
                    "dm-crypt".to_string()
                } else {
                    format!("dm-crypt {kind}")
                });
                info.model = Some(format!("{dm_name} (unlocked)"));
            } else if uuid.starts_with("LVM-") {
                info.model = Some(format!("LVM {dm_name}"));
            } else {
                info.model = Some(dm_name);
            }
        } else if name.starts_with("md") {
            info.kind = "raid".into();
            let level = sys(dir, "md/level").unwrap_or_default();
            info.model = Some(if level.is_empty() {
                format!("MD-RAID {name}")
            } else {
                format!("MD-RAID {name} ({level})")
            });
        }
        if under.len() > 1 {
            info.members = under;
        }
        decorate(ctx, dir, &mut info, depth);
        info
    }

    fn readable(path: &str) -> (bool, Option<String>) {
        match File::open(path) {
            Ok(_) => (true, None),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => (
                false,
                Some("Readable only as root or as a member of the group `disk`.".to_string()),
            ),
            Err(e) => (false, Some(e.to_string())),
        }
    }

    pub fn list_storage() -> Storage {
        let mut st = Storage::default();
        let ctx = Ctx {
            mounts: mountinfo(),
            system_mounts: vec!["/", "/boot", "/boot/efi", "/usr", "/var", "/home"],
        };
        let Ok(rd) = fs::read_dir("/sys/block") else {
            st.hints
                .push("/sys/block is not readable – device list not available.".into());
            return st;
        };
        let mut names: Vec<String> = rd
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with("ram") && !n.starts_with("zram") && !n.starts_with("sr"))
            .collect();
        names.sort();
        for name in names {
            let dir = Path::new("/sys/block").join(&name);
            let slaves = entries(&dir.join("slaves"));
            // Holders over exactly one device appear below it (see `decorate`).
            if slaves.len() == 1 {
                continue;
            }
            if slaves.len() > 1 {
                let info = holder(&ctx, &dir, &name, 0);
                if info.size == 0 {
                    continue;
                }
                let (readable, note) = readable(&info.path);
                st.groups.push(Device {
                    system: ctx.is_system(&info),
                    info,
                    partitions: Vec::new(),
                    readable,
                    note,
                });
                continue;
            }
            let mut info = info_for(&dir, &name, false);
            if info.size == 0 {
                continue;
            }
            // Loop devices only with a file behind them.
            if name.starts_with("loop") && sys(&dir, "loop/backing_file").is_none() {
                continue;
            }
            // dm/md devices without an underlying device (e.g. dm-zero) are treated like disks.
            if name.starts_with("dm-") || name.starts_with("md") {
                info = holder(&ctx, &dir, &name, 0);
            } else {
                decorate(&ctx, &dir, &mut info, 0);
            }
            let mut parts: Vec<SourceInfo> = entries(&dir)
                .into_iter()
                .filter(|e| dir.join(e).join("partition").exists())
                .map(|e| {
                    let pdir = dir.join(&e);
                    let mut p = info_for(&pdir, &e, true);
                    decorate(&ctx, &pdir, &mut p, 0);
                    p
                })
                .collect();
            parts.sort_by_key(|p| natural(&p.path));
            let system = ctx.is_system(&info) || parts.iter().any(|p| ctx.is_system(p));
            let (readable, note) = readable(&info.path);
            st.devices.push(Device {
                info,
                partitions: parts,
                readable,
                note,
                system,
            });
        }
        let any_unlocked = |d: &Device| {
            fn walk(i: &SourceInfo) -> bool {
                i.unlocked.is_some() || i.children.iter().any(walk)
            }
            walk(&d.info) || d.partitions.iter().any(walk)
        };
        if st.devices.iter().chain(&st.groups).any(any_unlocked) {
            st.hints.push(
                "Unlocked volumes (/dev/mapper/…) deliver plaintext: an image of them is the decrypted file system, not the disk."
                    .into(),
            );
        }
        if crate::is_wsl() {
            st.hints.push(
                "Under WSL the Windows disks are not visible. For internal disks and USB disks use the Windows version (as administrator) or pass the disk through with `usbipd attach --wsl`."
                    .into(),
            );
        }
        st
    }

    /// `sda10` after `sda9`: compare digit sequences numerically.
    fn natural(s: &str) -> (String, u64) {
        let digits: String = s.chars().rev().take_while(char::is_ascii_digit).collect();
        let n: String = digits.chars().rev().collect();
        (s[..s.len() - n.len()].to_string(), n.parse().unwrap_or(0))
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DISK_GEOMETRY_EX, GET_LENGTH_INFORMATION, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
        IOCTL_DISK_GET_LENGTH_INFO, IOCTL_DISK_IS_WRITABLE, IOCTL_STORAGE_QUERY_PROPERTY,
        PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
        StorageDeviceProperty,
    };

    fn ioctl<T: Copy>(file: &File, code: u32, input: &[u8]) -> Option<(T, Vec<u8>)> {
        let mut out = vec![0u8; 4096.max(std::mem::size_of::<T>())];
        let mut got = 0u32;
        // SAFETY: the handle belongs to `file` and lives across the call; buffers and lengths match.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as _,
                code,
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                input.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || (got as usize) < std::mem::size_of::<T>() {
            return None;
        }
        out.truncate(got as usize);
        // SAFETY: at least size_of::<T>() bytes read; T is a POD struct from windows-sys.
        let v = unsafe { std::ptr::read_unaligned(out.as_ptr().cast::<T>()) };
        Some((v, out))
    }

    /// Does Windows report write protection? `None` if the query fails for another reason (e.g.
    /// missing rights): then nothing is known, and the report must not say "write-protected".
    fn write_protected(file: &File) -> Option<bool> {
        const ERROR_WRITE_PROTECT: i32 = 19;
        let mut got = 0u32;
        // SAFETY: the handle belongs to `file`; no buffers.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as _,
                IOCTL_DISK_IS_WRITABLE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            return Some(false);
        }
        (io::Error::last_os_error().raw_os_error() == Some(ERROR_WRITE_PROTECT)).then_some(true)
    }

    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    const ERROR_MORE_DATA: i32 = 234;

    /// NUL-terminated UTF-16 string.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// UTF-16 buffer up to the first NUL.
    fn from_wide(b: &[u16]) -> String {
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        String::from_utf16_lossy(&b[..end])
    }

    /// Open for querying only (access 0): size, model and extents can be retrieved this way even without
    /// administrator privileges.
    fn open_query(path: &str) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
    }

    /// Extents of a volume (`\\?\Volume{…}` without trailing backslash, `\\.\C:`):
    /// (disk number, start, length).
    fn extents(volume: &str) -> Option<Vec<(u32, u64, u64)>> {
        let f = open_query(volume).ok()?;
        let mut size = 4096usize;
        for _ in 0..4 {
            let mut out = vec![0u8; size];
            let mut got = 0u32;
            // SAFETY: the handle belongs to `f` and lives across the call; the output buffer has `out.len()`
            // bytes, no input.
            let ok = unsafe {
                DeviceIoControl(
                    f.as_raw_handle() as _,
                    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                    std::ptr::null(),
                    0,
                    out.as_mut_ptr().cast(),
                    out.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            let count = u32::from_le_bytes(out.get(0..4)?.try_into().ok()?) as usize;
            if ok == 0 {
                // On ERROR_MORE_DATA the number of extents is already in the buffer.
                let need = 8 + 24 * count;
                if io::Error::last_os_error().raw_os_error() == Some(ERROR_MORE_DATA) && need > size
                {
                    size = need;
                    continue;
                }
                return None;
            }
            let raw = out.get(..got as usize)?;
            let mut v = Vec::with_capacity(count);
            for i in 0..count {
                // DISK_EXTENT: DiskNumber u32, 4 bytes padding, StartingOffset i64, ExtentLength i64.
                let e = raw.get(8 + 24 * i..8 + 24 * (i + 1))?;
                let disk = u32::from_le_bytes(e[0..4].try_into().ok()?);
                let start = i64::from_le_bytes(e[8..16].try_into().ok()?).max(0) as u64;
                let len = i64::from_le_bytes(e[16..24].try_into().ok()?).max(0) as u64;
                v.push((disk, start, len));
            }
            return Some(v);
        }
        None
    }

    /// All volumes (`\\?\Volume{…}\`, with trailing backslash).
    fn volume_names() -> Vec<String> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FindFirstVolumeW, FindNextVolumeW, FindVolumeClose,
        };
        let mut buf = vec![0u16; 1024];
        // State one character less: the buffer stays safely NUL-terminated.
        let cap = (buf.len() - 1) as u32;
        // SAFETY: `buf` has room for more than `cap` UTF-16 characters.
        let h = unsafe { FindFirstVolumeW(buf.as_mut_ptr(), cap) };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Vec::new();
        }
        let mut out = vec![from_wide(&buf)];
        loop {
            buf.fill(0);
            // SAFETY: `h` comes from FindFirstVolumeW and is still open; buffer as above.
            if unsafe { FindNextVolumeW(h, buf.as_mut_ptr(), cap) } == 0 {
                break; // ERROR_NO_MORE_FILES (or error): end of the list
            }
            out.push(from_wide(&buf));
        }
        // SAFETY: `h` comes from FindFirstVolumeW and is closed exactly once.
        unsafe { FindVolumeClose(h) };
        out
    }

    /// Drive letters and mount folders of a volume (`\\?\Volume{…}\`).
    fn volume_mounts(volume: &str) -> Vec<String> {
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNamesForVolumeNameW;
        let name = wide(volume);
        let mut len = 512u32;
        for _ in 0..4 {
            // One character reserve: the multi-string safely ends with two NULs.
            let mut buf = vec![0u16; len as usize + 1];
            let mut need = 0u32;
            // SAFETY: `name` is NUL-terminated; `buf` has `len` + 1 characters, `len` is stated.
            let ok = unsafe {
                GetVolumePathNamesForVolumeNameW(name.as_ptr(), buf.as_mut_ptr(), len, &mut need)
            };
            if ok != 0 {
                // List of NUL-terminated strings, terminated by an empty string.
                return buf
                    .split(|c| *c == 0)
                    .take_while(|s| !s.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect();
            }
            if io::Error::last_os_error().raw_os_error() != Some(ERROR_MORE_DATA) {
                return Vec::new();
            }
            len = need.max(len.saturating_mul(2)).min(1 << 20);
        }
        Vec::new()
    }

    /// File system (lower case) and label of a volume (`\\?\Volume{…}\`).
    fn volume_fs(volume: &str) -> (Option<String>, Option<String>) {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
        let root = wide(volume);
        let mut label = [0u16; 262];
        let mut fs = [0u16; 262];
        // SAFETY: `root` is NUL-terminated; both buffers have one character more than stated;
        // outputs not needed are null pointers (allowed).
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                label.as_mut_ptr(),
                (label.len() - 1) as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                (fs.len() - 1) as u32,
            )
        };
        if ok == 0 {
            return (None, None);
        }
        let f = from_wide(&fs).trim().to_ascii_lowercase();
        let l = from_wide(&label).trim().to_string();
        ((!f.is_empty()).then_some(f), (!l.is_empty()).then_some(l))
    }

    /// Volume (`\\?\Volume{…}\`) of the Windows folder.
    fn windows_volume() -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
        };
        use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
        let mut dir = vec![0u16; 1024];
        // SAFETY: the buffer has one character more than stated.
        let n = unsafe { GetWindowsDirectoryW(dir.as_mut_ptr(), (dir.len() - 1) as u32) };
        if n == 0 || n as usize >= dir.len() - 1 {
            return None;
        }
        let mut mp = vec![0u16; 1024];
        // SAFETY: `dir` is NUL-terminated (rest of the buffer is 0); `mp` as above.
        if unsafe { GetVolumePathNameW(dir.as_ptr(), mp.as_mut_ptr(), (mp.len() - 1) as u32) } == 0
        {
            return None;
        }
        let mut g = vec![0u16; 128];
        // SAFETY: `mp` is NUL-terminated; `g` has one character more than stated (50 suffice).
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(mp.as_ptr(), g.as_mut_ptr(), (g.len() - 1) as u32)
        };
        (ok != 0).then(|| from_wide(&g))
    }

    /// Is there a BitLocker signature at the start of the partition (raw data of the disk)?
    fn bitlocker_at(disk: &File, offset: u64) -> bool {
        let mut b = vec![0u8; 512];
        if read_exact_at(disk, offset, &mut b).is_err() {
            return false;
        }
        b.get(3..11) == Some(b"-FVE-FS-")
            || (b.get(3..11) == Some(b"MSWIN4.1")
                && b.get(424..428) == Some(&[0x3b, 0xd6, 0x67, 0x49]))
    }

    fn c_str(buf: &[u8], off: u32) -> Option<String> {
        if off == 0 {
            return None;
        }
        let s = buf.get(off as usize..)?;
        let end = s.iter().position(|b| *b == 0).unwrap_or(s.len());
        let t = String::from_utf8_lossy(&s[..end]).trim().to_string();
        (!t.is_empty()).then_some(t)
    }

    pub fn probe_device(path: &Path, file: &File) -> io::Result<SourceInfo> {
        let size = ioctl::<GET_LENGTH_INFORMATION>(file, IOCTL_DISK_GET_LENGTH_INFO, &[])
            .map(|(l, _)| l.Length as u64)
            // Without read access (query handle) only the geometry gives the size.
            .or_else(|| {
                ioctl::<DISK_GEOMETRY_EX>(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[])
                    .map(|(g, _)| g.DiskSize.max(0) as u64)
            })
            .ok_or_else(|| {
                io::Error::other(format!("Size of {} cannot be determined", path.display()))
            })?;
        let sector = ioctl::<DISK_GEOMETRY_EX>(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[])
            .map(|(g, _)| g.Geometry.BytesPerSector)
            .filter(|s| *s > 0)
            .unwrap_or(512);
        let mut q: STORAGE_PROPERTY_QUERY = unsafe { std::mem::zeroed() };
        q.PropertyId = StorageDeviceProperty;
        q.QueryType = PropertyStandardQuery;
        // SAFETY: q is a fully initialized POD struct.
        let qb = unsafe {
            std::slice::from_raw_parts(
                (&q as *const STORAGE_PROPERTY_QUERY).cast::<u8>(),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>(),
            )
        };
        let (vendor, model, serial, removable, bus) =
            match ioctl::<STORAGE_DEVICE_DESCRIPTOR>(file, IOCTL_STORAGE_QUERY_PROPERTY, qb) {
                Some((d, raw)) => (
                    c_str(&raw, d.VendorIdOffset),
                    c_str(&raw, d.ProductIdOffset),
                    c_str(&raw, d.SerialNumberOffset),
                    d.RemovableMedia,
                    Some(
                        match d.BusType {
                            7 => "USB",
                            17 => "NVMe",
                            11 => "SATA",
                            12 => "SD",
                            13 => "MMC",
                            16 => "Storage Spaces",
                            _ => "",
                        }
                        .to_string(),
                    )
                    .filter(|s| !s.is_empty()),
                ),
                None => (None, None, None, false, None),
            };
        let read_only = write_protected(file);
        Ok(SourceInfo {
            path: path.display().to_string(),
            kind: if path
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("physicaldrive")
            {
                "disk"
            } else {
                "partition"
            }
            .into(),
            container: None,
            size,
            sector_size: sector,
            physical_sector_size: None,
            vendor,
            model,
            serial,
            bus,
            removable,
            read_only,
            unlocked: None,
            ..SourceInfo::default()
        })
    }

    pub fn list_storage() -> Storage {
        let mut st = Storage::default();
        let mut denied = false;
        // (disk number, device)
        let mut disks: Vec<(u32, Device)> = Vec::new();
        for n in 0..64u32 {
            let path = format!(r"\\.\PhysicalDrive{n}");
            let Ok(q) = open_query(&path) else {
                continue;
            };
            let Ok(info) = probe_device(Path::new(&path), &q) else {
                continue;
            };
            if info.size == 0 {
                continue; // e.g. card reader without card
            }
            let (readable, note) = match File::open(&path) {
                Ok(_) => (true, None),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    denied = true;
                    (false, Some("Readable as administrator only.".to_string()))
                }
                Err(e) => (false, Some(e.to_string())),
            };
            disks.push((
                n,
                Device {
                    info,
                    partitions: Vec::new(),
                    readable,
                    note,
                    system: false,
                },
            ));
        }
        let win = windows_volume().map(|v| v.to_ascii_lowercase());
        // Volumes below their disk, across several disks as a group. An unlocked
        // BitLocker drive delivers plaintext via `\\.\X:` (ADR 0023).
        let mut any_unlocked = false;
        let mut parts: Vec<(u32, u64, SourceInfo)> = Vec::new();
        for guid in volume_names() {
            let dev = guid.trim_end_matches('\\').to_string();
            let Some(ext) = extents(&dev) else {
                continue; // CD/DVD, floppy, virtual volumes without a disk
            };
            let Some(&(first_disk, first_start, _)) = ext.first() else {
                continue;
            };
            let mut members: Vec<u32> = ext.iter().map(|e| e.0).collect();
            members.sort_unstable();
            members.dedup();
            let size: u64 = ext.iter().map(|e| e.2).sum();
            let mounts = volume_mounts(&guid);
            let (filesystem, label) = volume_fs(&guid);
            let letter = mounts
                .iter()
                .find(|m| m.len() == 3 && m.ends_with(":\\"))
                .and_then(|m| m.chars().next())
                .map(|c| c.to_ascii_uppercase());
            let path = letter.map_or_else(|| dev.clone(), |l| format!(r"\\.\{l}:"));
            let sector_size = disks
                .iter()
                .find(|(n, _)| *n == first_disk)
                .map_or(512, |(_, d)| d.info.sector_size);
            // BitLocker signature at the start of the (first) extent; needs administrator privileges.
            let encrypted = File::open(format!(r"\\.\PhysicalDrive{first_disk}"))
                .ok()
                .is_some_and(|disk| bitlocker_at(&disk, first_start));
            let readable = File::open(&path);
            let volume_readable = readable.as_ref().is_ok_and(|f| {
                let mut probe = vec![0u8; sector_size.max(512) as usize];
                read_exact_at(f, 0, &mut probe).is_ok()
            });
            let unlocked = encrypted && volume_readable;
            any_unlocked |= unlocked;
            let name = match letter {
                Some(l) => format!("Drive {l}:"),
                None => label
                    .clone()
                    .unwrap_or_else(|| "Volume without drive letter".to_string()),
            };
            let model = if unlocked {
                format!("{name} (BitLocker unlocked)")
            } else if encrypted {
                format!("{name} (BitLocker locked)")
            } else {
                name
            };
            let system = win.as_deref() == Some(guid.to_ascii_lowercase().as_str());
            let mut info = SourceInfo {
                path,
                kind: "volume".into(),
                size,
                sector_size,
                model: Some(model),
                unlocked: unlocked.then(|| "BitLocker".to_string()),
                filesystem,
                label,
                mounts,
                ..SourceInfo::default()
            };
            if let [disk] = members[..] {
                if system && let Some((_, d)) = disks.iter_mut().find(|(n, _)| *n == disk) {
                    d.system = true;
                }
                parts.push((disk, first_start, info));
                continue;
            }
            // Spanned volume (spanned/stripe/mirror on dynamic disks).
            info.model = info.model.map(|m| format!("Spanned volume – {m}"));
            info.members = members
                .iter()
                .map(|n| format!(r"\\.\PhysicalDrive{n}"))
                .collect();
            if system {
                for (n, d) in &mut disks {
                    if members.contains(n) {
                        d.system = true;
                    }
                }
            }
            let (readable, note) = match readable {
                Ok(_) => (true, None),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    denied = true;
                    (false, Some("Readable as administrator only.".to_string()))
                }
                Err(e) => (false, Some(e.to_string())),
            };
            st.groups.push(Device {
                info,
                partitions: Vec::new(),
                readable,
                note,
                system,
            });
        }
        parts.sort_by_key(|(disk, start, _)| (*disk, *start));
        for (disk, _, info) in parts {
            if let Some((_, d)) = disks.iter_mut().find(|(n, _)| *n == disk) {
                d.partitions.push(info);
            }
        }
        st.devices = disks.into_iter().map(|(_, d)| d).collect();
        if any_unlocked {
            st.hints.push(
                "Unlocked BitLocker drives deliver plaintext: an image of the drive is the decrypted volume, not the disk."
                    .into(),
            );
        }
        if denied {
            st.hints.push(
                "Under Windows, devices can only be read as administrator. Start the program with “Run as administrator”."
                    .into(),
            );
        }
        st
    }
}

#[cfg(target_os = "macos")]
#[path = "source_macos.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub fn probe_device(_path: &Path, file: &File) -> io::Result<SourceInfo> {
        use std::io::{Seek, SeekFrom};
        let mut f = file.try_clone()?;
        let size = f.seek(SeekFrom::End(0))?;
        Ok(SourceInfo {
            kind: "disk".into(),
            size,
            sector_size: 512,
            ..SourceInfo::default()
        })
    }

    pub fn list_storage() -> Storage {
        Storage {
            hints: vec![
                "Device list not available on this system – enter the device path directly.".into(),
            ],
            ..Storage::default()
        }
    }
}

#[cfg(test)]
mod reopen_tests {
    use super::*;

    fn disk(size: u64, serial: Option<&str>) -> SourceInfo {
        SourceInfo {
            path: "disk".into(),
            size,
            serial: serial.map(Into::into),
            ..SourceInfo::default()
        }
    }

    /// Only a whole disk can have an HPA/DCO; the note must not appear for anything else.
    #[test]
    fn physical_disks_only() {
        let info = |path: &str, kind: &str| SourceInfo {
            path: path.into(),
            kind: kind.into(),
            ..SourceInfo::default()
        };
        for p in [
            r"\\.\PhysicalDrive1",
            "/dev/sda",
            "/dev/nvme0n1",
            "/dev/disk4",
        ] {
            assert!(info(p, "disk").is_physical_disk(), "{p}");
        }
        for (p, k) in [
            (r"\\.\D:", "partition"),
            ("/dev/sda1", "partition"),
            ("/dev/disk4s1", "volume"),
            ("a.bin", "file"),
            ("a.E01", "image"),
            ("folder", "folder"),
            ("/dev/loop0", "disk"),
            ("/dev/dm-0", "disk"),
            ("/dev/mapper/x", "disk"),
            ("/dev/md127", "disk"),
        ] {
            assert!(!info(p, k).is_physical_disk(), "{p}");
        }
    }

    #[test]
    fn another_disk_under_the_same_path_is_detected() {
        let was = disk(1000, Some("A1 "));
        assert!(same_medium(&was, &disk(1000, Some("A1"))).is_ok());
        // Unknown serial number: only the size can be compared.
        assert!(same_medium(&was, &disk(1000, None)).is_ok());
        for now in [disk(1000, Some("B2")), disk(2000, Some("A1"))] {
            let e = same_medium(&was, &now).expect_err("other disk");
            assert!(is_other_medium(&e), "{e}");
        }
        // No medium is not another medium: waiting can help.
        let e = same_medium(&was, &disk(0, None)).expect_err("no medium");
        assert!(!is_other_medium(&e));
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn file_source_does_not_continue_with_a_replaced_file() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("a.bin");
        std::fs::write(&p, vec![1u8; 4096]).expect("write");
        let mut s = FileSource::open(&p).expect("open");
        s.reopen().expect("unchanged");
        std::fs::write(&p, vec![2u8; 8192]).expect("write");
        assert!(is_other_medium(&s.reopen().expect_err("replaced")));
    }

    /// A broken E01 must not be acquired as if the container file were the disk.
    #[test]
    fn unreadable_disk_image_is_an_error() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("a.E01");
        let mut b = flown6_image::container::ewf::SIG_EWF1.to_vec();
        b.extend_from_slice(&[0xffu8; 2000]);
        std::fs::write(&p, &b).expect("write");
        let e = open_source(&p).err().expect("error");
        assert!(e.to_string().contains("cannot be opened"), "{e}");
        // Any other file is still read 1:1.
        let p = d.path().join("a.bin");
        std::fs::write(&p, &b[8..]).expect("write");
        assert_eq!(open_source(&p).expect("open").info().kind, "file");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A sector is read as exactly that sector, not as a whole 4 KiB page: otherwise
    /// a readable sector next to a defective one would count as unreadable.
    #[test]
    fn direct_span_touches_only_requested_sectors() {
        assert_eq!(direct_span(1001 * 512, 512, 512), (1001 * 512, 512));
        assert_eq!(direct_span(1001 * 512 + 10, 600, 512), (1001 * 512, 1024));
        assert_eq!(direct_span(4096, 4096, 4096), (4096, 4096));
        assert_eq!(direct_span(1001 * 512, 512, 4096), (125 * 4096, 4096));
    }

    #[test]
    fn direct_reader_returns_exact_bytes() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("q.bin");
        let data: Vec<u8> = (0..(3 * 4096 + 512 + 100) as u32)
            .map(|i| (i.wrapping_mul(31) >> 3) as u8)
            .collect();
        std::fs::write(&p, &data).expect("write");
        // Not every file system supports O_DIRECT; then the source reads buffered anyway.
        let Ok(mut r) = DirectReader::open(&p, 512) else {
            return;
        };
        for (off, len) in [
            (0usize, 512usize),
            (512, 512),
            (1001, 700),
            (4096, 8192),
            (3 * 4096, 612),
            (0, data.len()),
        ] {
            let mut buf = vec![0u8; len];
            r.read_at(off as u64, &mut buf).expect("read");
            assert_eq!(buf, &data[off..off + len], "{off}+{len}");
        }
        let mut buf = vec![0u8; 512];
        assert!(r.read_at(data.len() as u64, &mut buf).is_err());
    }
}
