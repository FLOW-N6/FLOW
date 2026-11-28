//! Platform part of `live.rs` for Windows: disks via the extents of the volumes
//! (`IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`), shadow copies via WMI (`Win32_ShadowCopy`).

use super::*;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::Command;

const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const ERROR_MORE_DATA: i32 = 234;
/// No console window for PowerShell.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// NUL-terminated UTF-16 string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// UTF-16 buffer up to the first NUL.
fn from_wide(b: &[u16]) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..end])
}

/// Open for querying only (access 0), works without administrator privileges too.
fn open_query(path: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}

/// Disk numbers below a volume (`\\.\C:`, `\\?\Volume{…}`, shadow copy), without
/// trailing backslash.
fn extent_disks(volume: &str) -> Vec<u32> {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let Ok(f) = open_query(volume) else {
        return Vec::new();
    };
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
        let count = out
            .get(0..4)
            .and_then(|b| b.try_into().ok())
            .map_or(0, u32::from_le_bytes) as usize;
        if ok == 0 {
            // On ERROR_MORE_DATA the number of extents is already in the buffer.
            let need = 8 + 24 * count;
            if io::Error::last_os_error().raw_os_error() == Some(ERROR_MORE_DATA) && need > size {
                size = need;
                continue;
            }
            return Vec::new();
        }
        let raw = out.get(..got as usize).unwrap_or_default();
        // DISK_EXTENT (24 bytes) from offset 8: DiskNumber u32 first.
        return (0..count)
            .filter_map(|i| raw.get(8 + 24 * i..12 + 24 * i))
            .filter_map(|b| b.try_into().ok().map(u32::from_le_bytes))
            .collect();
    }
    Vec::new()
}

/// Volume (`\\?\Volume{…}`, without trailing backslash) that holds a file or folder.
fn volume_of(path: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    let p = wide(&path.to_string_lossy());
    let mut mp = vec![0u16; 1024];
    // SAFETY: `p` is NUL-terminated; `mp` has one character more than stated.
    if unsafe { GetVolumePathNameW(p.as_ptr(), mp.as_mut_ptr(), (mp.len() - 1) as u32) } == 0 {
        return None;
    }
    let mut g = vec![0u16; 128];
    // SAFETY: `mp` is NUL-terminated (rest of the buffer 0); `g` has one character more than stated.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(mp.as_ptr(), g.as_mut_ptr(), (g.len() - 1) as u32)
    };
    (ok != 0).then(|| from_wide(&g).trim_end_matches('\\').to_string())
}

fn drive(n: u32) -> String {
    format!(r"\\.\PhysicalDrive{n}")
}

pub fn backing_disks(path: &Path) -> Vec<String> {
    let s = path.to_string_lossy().to_string();
    let lower = s.to_ascii_lowercase();
    if let Some(n) = lower.strip_prefix(r"\\.\physicaldrive") {
        return n
            .trim_end_matches('\\')
            .parse::<u32>()
            .map(|n| vec![drive(n)])
            .unwrap_or_default();
    }
    // Devices: `\\.\C:`, `\\?\Volume{…}`, `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`.
    let is_device = lower.starts_with(r"\\?\volume{")
        || lower.starts_with(r"\\?\globalroot\")
        || (lower.starts_with(r"\\.\") && !lower.starts_with(r"\\.\pipe\"));
    if is_device {
        return extent_disks(s.trim_end_matches('\\'))
            .into_iter()
            .map(drive)
            .collect();
    }
    // File or folder; a target not created yet counts via the nearest existing
    // parent folder.
    let Ok(abs) = std::path::absolute(path) else {
        return Vec::new();
    };
    let mut cur: Option<&Path> = Some(&abs);
    while let Some(c) = cur {
        if c.exists() {
            break;
        }
        cur = c.parent();
    }
    let Some(existing) = cur else {
        return Vec::new();
    };
    volume_of(existing)
        .map(|v| extent_disks(&v).into_iter().map(drive).collect())
        .unwrap_or_default()
}

pub fn host_name() -> String {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };
    let mut len = 256u32;
    for _ in 0..3 {
        let mut buf = vec![0u16; len as usize + 1];
        let mut n = len;
        // SAFETY: `buf` has `len` + 1 characters, `len` is stated; `n` is valid.
        let ok = unsafe {
            GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut n)
        };
        if ok != 0 {
            let name = from_wide(&buf);
            if !name.is_empty() {
                return name;
            }
            break;
        }
        if io::Error::last_os_error().raw_os_error() != Some(ERROR_MORE_DATA) || n <= len {
            break;
        }
        len = n;
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// Product name, version and build from `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`
/// (e.g. `Windows 10 Pro 22H2 (Build 19045.5131)`; Windows 11 also says "Windows 10" there –
/// the build number ≥ 22000 tells them apart).
pub fn os_version() -> String {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let text = |name: &str| -> Option<String> {
        let value = wide(name);
        let mut buf = vec![0u16; 256];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: key and value names are NUL-terminated; `buf` holds `bytes` bytes.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        (r == 0).then(|| from_wide(&buf)).filter(|v| !v.is_empty())
    };
    let dword = |name: &str| -> Option<u32> {
        let value = wide(name);
        let mut v = 0u32;
        let mut bytes = 4u32;
        // SAFETY: as above; `v` holds 4 bytes.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut v as *mut u32).cast(),
                &mut bytes,
            )
        };
        (r == 0).then_some(v)
    };
    let mut out = text("ProductName").unwrap_or_else(|| "Windows".into());
    if let Some(v) = text("DisplayVersion").or_else(|| text("ReleaseId")) {
        out.push(' ');
        out.push_str(&v);
    }
    if let Some(b) = text("CurrentBuildNumber").or_else(|| text("CurrentBuild")) {
        match dword("UBR") {
            Some(u) => out.push_str(&format!(" (Build {b}.{u})")),
            None => out.push_str(&format!(" (Build {b})")),
        }
    }
    out
}

pub fn elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle; `token` is a valid output pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut got = 0u32;
    // SAFETY: `token` is open; `e` has exactly the stated size.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut e as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut got,
        )
    };
    // SAFETY: `token` comes from OpenProcessToken and is closed exactly once.
    unsafe { CloseHandle(token) };
    ok != 0 && e.TokenIsElevated != 0
}

/// Drive letter from `\\.\C:`, `C:` or `C:\` (upper case).
fn drive_letter(volume: &Path) -> Option<char> {
    let s = volume.to_string_lossy();
    let s = s
        .strip_prefix(r"\\.\")
        .or_else(|| s.strip_prefix(r"\\?\"))
        .unwrap_or(&s);
    let s = s.strip_suffix('\\').unwrap_or(s);
    let mut c = s.chars();
    match (c.next(), c.next(), c.next()) {
        (Some(l), Some(':'), None) if l.is_ascii_alphabetic() => Some(l.to_ascii_uppercase()),
        _ => None,
    }
}

/// `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` (safe to insert into a command).
fn is_guid(id: &str) -> bool {
    let Some(inner) = id.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    let parts: Vec<&str> = inner.split('-').collect();
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// PowerShell with full path from `System32` (runs as administrator: never via `PATH`) and with
/// a time limit – a hanging shadow copy service must not block the acquisition.
fn powershell(script: &str) -> io::Result<std::process::Output> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let exe = PathBuf::from(root)
        .join("System32")
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = Command::new(exe);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW);
    let (code, stdout, stderr) =
        crate::volatile::capture(&mut cmd, std::time::Duration::from_secs(600))?;
    Ok(std::process::Output {
        status: exit_status(code),
        stdout,
        stderr,
    })
}

fn exit_status(code: Option<i32>) -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(code.map_or(1, |c| c as u32))
}

/// Meaning of the return values of `Win32_ShadowCopy.Create`.
fn shadow_rc(rc: &str) -> &'static str {
    match rc {
        "1" => "access denied",
        "2" => "invalid parameter",
        "3" => "volume not found",
        "4" => "volume not supported",
        "5" => "shadow copy context not supported",
        "6" => "insufficient storage space",
        "7" => "volume is in use",
        "8" => "maximum number of shadow copies reached",
        "9" => "another shadow copy is being created",
        "10" => "rejected by the shadow copy provider",
        "11" => "shadow copy provider not registered",
        "12" => "shadow copy provider error",
        _ => "unknown error",
    }
}

pub fn snapshot_create(volume: &Path) -> io::Result<Snapshot> {
    let Some(l) = drive_letter(volume) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Shadow copy: {} is not a drive (expected e.g. C: or \\\\.\\C:)",
                volume.display()
            ),
        ));
    };
    // Single quotes only: the argument is put in double quotes for the command line.
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         $r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{Volume='{l}:\\'; Context='ClientAccessible'}}; \
         if ($r.ReturnValue -ne 0) {{ Write-Output ('RC=' + $r.ReturnValue); exit 3 }}; \
         $s = Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $r.ShadowID; \
         Write-Output ('ID=' + $s.ID); \
         Write-Output ('DEV=' + $s.DeviceObject)"
    );
    let out = powershell(&script).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("Shadow copy: PowerShell cannot be started: {e}"),
        )
    })?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let field = |k: &str| {
        stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix(k).map(|v| v.trim().to_string()))
            .filter(|v| !v.is_empty())
    };
    let admin = "Shadow copies need administrator privileges (start the program with \"Run as administrator\") and a running Volume Shadow Copy service.";
    if let Some(rc) = field("RC=") {
        return Err(io::Error::other(format!(
            "Shadow copy of {l}: failed, return value {rc} ({}). {admin}",
            shadow_rc(&rc)
        )));
    }
    match (field("ID="), field("DEV=")) {
        (Some(id), Some(dev)) if out.status.success() => Ok(Snapshot {
            device: PathBuf::from(dev),
            id,
        }),
        (id, _) => {
            // Created, but device path unknown: delete again.
            if let Some(id) = id {
                snapshot_delete(&id);
            }
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            Err(io::Error::other(format!(
                "Shadow copy of {l}: failed{}. {admin}",
                if err.is_empty() {
                    String::new()
                } else {
                    format!(": {}", err.lines().take(6).collect::<Vec<_>>().join(" "))
                }
            )))
        }
    }
}

pub fn snapshot_delete(id: &str) {
    if !is_guid(id) {
        return;
    }
    let _ = powershell(&format!(
        "Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq '{id}' | Remove-CimInstance"
    ));
}
