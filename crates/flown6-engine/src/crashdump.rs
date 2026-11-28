//! Crash dumps (ADR 0053): kernel dumps (`PAGEDU64`/`PAGEDUMP`, e.g. `Windows\Minidump\*.dmp`
//! and `MEMORY.DMP`) and user-mode minidumps (`MDMP`, e.g. Windows Error Reporting,
//! Chrome/Electron Crashpad, ProcDump).
//!
//! Kernel dump: bugcheck code and parameters, system time of the crash, Windows build, processors.
//! Only the 4 KiB header (DUMP_HEADER32/64) is read. User-mode minidump: time (header), process ID
//! and process start (MiscInfo), main module = first module of the module list (program path), exception code
//! and address (exception stream), Windows build (SystemInfo).
//!
//! Own implementation based on the publicly documented structures (Microsoft
//! `minidumpapiset.h`/MINIDUMP_* for user dumps; DUMP_HEADER from public debugger and
//! Volatility descriptions for kernel dumps).

/// Read access (offset, length), shared with the other selective parsers.
pub use crate::bytes::At;
use crate::bytes::{le16, le32, le64};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Dump {
    /// `kernel` or `user`.
    pub dump_type: &'static str,
    /// `PAGEDU64`, `PAGEDUMP` or `MDMP`.
    pub format: &'static str,
    /// Time of the crash: kernel FILETIME, user Unix seconds (see `time_unix`).
    pub time_filetime: Option<i64>,
    pub time_unix: Option<i64>,
    pub bugcheck_code: Option<String>,
    pub bugcheck_name: Option<&'static str>,
    pub bugcheck_parameters: Vec<String>,
    pub os_build: Option<i64>,
    pub processors: Option<i64>,
    pub process: Option<String>,
    pub process_id: Option<i64>,
    pub process_created: Option<i64>,
    pub exception_code: Option<String>,
    pub exception_name: Option<&'static str>,
    pub exception_address: Option<String>,
    pub modules: Option<i64>,
}

/// FILETIME only if plausible (1990–2100).
fn plausible_filetime(v: u64) -> Option<i64> {
    const Y1990: u64 = 122_756_256_000_000_000;
    const Y2100: u64 = 157_469_184_000_000_000;
    (Y1990..Y2100).contains(&v).then_some(v as i64)
}

/// Known bugcheck codes (a selection of the most frequent, names as in the Microsoft documentation).
fn bugcheck_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x0A => "IRQL_NOT_LESS_OR_EQUAL",
        0x1A => "MEMORY_MANAGEMENT",
        0x1E => "KMODE_EXCEPTION_NOT_HANDLED",
        0x24 => "NTFS_FILE_SYSTEM",
        0x3B => "SYSTEM_SERVICE_EXCEPTION",
        0x50 => "PAGE_FAULT_IN_NONPAGED_AREA",
        0x7A => "KERNEL_DATA_INPAGE_ERROR",
        0x7B => "INACCESSIBLE_BOOT_DEVICE",
        0x7E => "SYSTEM_THREAD_EXCEPTION_NOT_HANDLED",
        0x7F => "UNEXPECTED_KERNEL_MODE_TRAP",
        0x9F => "DRIVER_POWER_STATE_FAILURE",
        0xC2 => "BAD_POOL_CALLER",
        0xC5 => "DRIVER_CORRUPTED_EXPOOL",
        0xD1 => "DRIVER_IRQL_NOT_LESS_OR_EQUAL",
        0xE2 => "MANUALLY_INITIATED_CRASH",
        0xEF => "CRITICAL_PROCESS_DIED",
        0xF4 => "CRITICAL_OBJECT_TERMINATION",
        0x101 => "CLOCK_WATCHDOG_TIMEOUT",
        0x109 => "CRITICAL_STRUCTURE_CORRUPTION",
        0x116 => "VIDEO_TDR_FAILURE",
        0x124 => "WHEA_UNCORRECTABLE_ERROR",
        0x133 => "DPC_WATCHDOG_VIOLATION",
        0x139 => "KERNEL_SECURITY_CHECK_FAILURE",
        0x13A => "KERNEL_MODE_HEAP_CORRUPTION",
        0x154 => "UNEXPECTED_STORE_EXCEPTION",
        0x1E0 => "MANUALLY_INITIATED_POWER_BUTTON_HOLD",
        0xDEADDEAD => "MANUALLY_INITIATED_CRASH1",
        _ => return None,
    })
}

/// Known exception codes (NTSTATUS).
fn exception_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x8000_0003 => "BREAKPOINT",
        0xC000_0005 => "ACCESS_VIOLATION",
        0xC000_001D => "ILLEGAL_INSTRUCTION",
        0xC000_0094 => "INTEGER_DIVIDE_BY_ZERO",
        0xC000_00FD => "STACK_OVERFLOW",
        0xC000_0374 => "HEAP_CORRUPTION",
        0xC000_0409 => "STACK_BUFFER_OVERRUN",
        0xC000_0602 => "UNKNOWN_EXCEPTION (fail fast)",
        0xE06D_7363 => "C++ exception",
        _ => return None,
    })
}

pub fn parse(r: &mut dyn At) -> Option<Dump> {
    let head = r.at(0, 8)?;
    match &head[..] {
        b"PAGEDU64" => kernel(r, true),
        b"PAGEDUMP" => kernel(r, false),
        h if h.starts_with(b"MDMP") => user(r),
        _ => None,
    }
}

fn kernel(r: &mut dyn At, is64: bool) -> Option<Dump> {
    let h = r.at(0, 0x1000)?;
    // DUMP_HEADER64: MinorVersion (= build) 0x0C, MachineImageType 0x30, NumberProcessors 0x34,
    // BugCheckCode 0x38, parameters 0x40–0x58, SystemTime 0xFA8. DUMP_HEADER32 (pointers 4 bytes):
    // MachineImageType 0x20, NumberProcessors 0x24, BugCheckCode 0x28, parameters 0x2C–0x38,
    // SystemTime 0xFC0 (only taken over if plausible).
    let (code, params, time, cpus) = if is64 {
        (
            le32(&h, 0x38)?,
            (0..4)
                .filter_map(|i| le64(&h, 0x40 + 8 * i))
                .map(|p| format!("0x{p:016X}"))
                .collect::<Vec<_>>(),
            le64(&h, 0xFA8),
            le32(&h, 0x34),
        )
    } else {
        (
            le32(&h, 0x28)?,
            (0..4)
                .filter_map(|i| le32(&h, 0x2C + 4 * i))
                .map(|p| format!("0x{p:08X}"))
                .collect::<Vec<_>>(),
            le64(&h, 0xFC0),
            le32(&h, 0x24),
        )
    };
    Some(Dump {
        dump_type: "kernel",
        format: if is64 { "PAGEDU64" } else { "PAGEDUMP" },
        time_filetime: time.and_then(plausible_filetime),
        bugcheck_code: Some(format!("0x{code:08X}")),
        bugcheck_name: bugcheck_name(code),
        bugcheck_parameters: params,
        os_build: le32(&h, 0x0C).map(i64::from),
        processors: cpus.filter(|&c| (1..=4096).contains(&c)).map(i64::from),
        ..Dump::default()
    })
}

fn user(r: &mut dyn At) -> Option<Dump> {
    let h = r.at(0, 32)?;
    let n = le32(&h, 8)?.min(4096) as usize;
    let dir_rva = u64::from(le32(&h, 12)?);
    let stamp = le32(&h, 20)?;
    let mut d = Dump {
        dump_type: "user",
        format: "MDMP",
        time_unix: (stamp > 0).then_some(i64::from(stamp)),
        ..Dump::default()
    };
    let dir = r.at(dir_rva, n * 12)?;
    for e in dir.as_chunks::<12>().0 {
        let ty = le32(e, 0)?;
        let size = le32(e, 4)? as usize;
        let rva = u64::from(le32(e, 8)?);
        match ty {
            // ModuleListStream: count, then MINIDUMP_MODULE (108 bytes), name RVA at +20.
            4 => {
                let Some(b) = r.at(rva, 4 + 108) else {
                    continue;
                };
                let count = le32(&b, 0).unwrap_or(0);
                d.modules = Some(i64::from(count));
                if count > 0
                    && let Some(name_rva) = le32(&b, 4 + 20)
                {
                    d.process = read_string(r, u64::from(name_rva));
                }
            }
            // ExceptionStream: ThreadId, alignment, MINIDUMP_EXCEPTION (code +8, address +24).
            6 if size >= 32 => {
                if let Some(b) = r.at(rva, 32) {
                    if let Some(c) = le32(&b, 8) {
                        d.exception_code = Some(format!("0x{c:08X}"));
                        d.exception_name = exception_name(c);
                    }
                    d.exception_address = le64(&b, 24).map(|a| format!("0x{a:016X}"));
                }
            }
            // SystemInfoStream: MajorVersion +8, MinorVersion +12, BuildNumber +16, processors +6 (u8).
            7 if size >= 20 => {
                if let Some(b) = r.at(rva, 20) {
                    d.os_build = le32(&b, 16).map(i64::from);
                    d.processors = b.get(6).map(|&c| i64::from(c));
                }
            }
            // MiscInfoStream: Flags1 +4 (1 = process ID, 2 = times), ProcessId +8, CreateTime +12.
            15 if size >= 24 => {
                if let Some(b) = r.at(rva, 24) {
                    let flags = le32(&b, 4).unwrap_or(0);
                    if flags & 1 != 0 {
                        d.process_id = le32(&b, 8).map(i64::from);
                    }
                    if flags & 2 != 0 {
                        d.process_created = le32(&b, 12).filter(|&t| t > 0).map(i64::from);
                    }
                }
            }
            _ => {}
        }
    }
    Some(d)
}

/// MINIDUMP_STRING: length in bytes (u32), then UTF-16LE.
fn read_string(r: &mut dyn At, rva: u64) -> Option<String> {
    let len = le32(&r.at(rva, 4)?, 0)? as usize;
    if len == 0 || len > 4096 || !len.is_multiple_of(2) {
        return None;
    }
    let b = r.at(rva + 4, len)?;
    let u: Vec<u16> = (0..len / 2).filter_map(|i| le16(&b, 2 * i)).collect();
    Some(String::from_utf16_lossy(&u))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn kernel64() {
        let mut h = vec![0u8; 0x1000];
        h[..8].copy_from_slice(b"PAGEDU64");
        h[0x0C..0x10].copy_from_slice(&7601u32.to_le_bytes());
        h[0x34..0x38].copy_from_slice(&2u32.to_le_bytes());
        h[0x38..0x3C].copy_from_slice(&0x0Au32.to_le_bytes());
        h[0x48..0x50].copy_from_slice(&2u64.to_le_bytes());
        h[0xFA8..0xFB0].copy_from_slice(&0x01D6_1764_F8D5_EBEBu64.to_le_bytes());
        let d = parse(&mut h).unwrap();
        assert_eq!(d.bugcheck_code.as_deref(), Some("0x0000000A"));
        assert_eq!(d.bugcheck_name, Some("IRQL_NOT_LESS_OR_EQUAL"));
        assert_eq!(d.bugcheck_parameters[1], "0x0000000000000002");
        assert_eq!(d.os_build, Some(7601));
        assert_eq!(d.processors, Some(2));
        assert_eq!(d.time_filetime, Some(0x01D6_1764_F8D5_EBEB));
    }

    #[test]
    fn user_minidump() {
        let mut f = vec![0u8; 0x200];
        f[..4].copy_from_slice(b"MDMP");
        f[8..12].copy_from_slice(&3u32.to_le_bytes());
        f[12..16].copy_from_slice(&32u32.to_le_bytes());
        f[20..24].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        // Directory at 32: modules (4) @0x60, exception (6) @0x100, MiscInfo (15) @0x140
        for (i, (ty, size, rva)) in [(4u32, 112u32, 0x60u32), (6, 168, 0x100), (15, 24, 0x140)]
            .iter()
            .enumerate()
        {
            let o = 32 + 12 * i;
            f[o..o + 4].copy_from_slice(&ty.to_le_bytes());
            f[o + 4..o + 8].copy_from_slice(&size.to_le_bytes());
            f[o + 8..o + 12].copy_from_slice(&rva.to_le_bytes());
        }
        f[0x60..0x64].copy_from_slice(&1u32.to_le_bytes());
        f[0x64 + 20..0x64 + 24].copy_from_slice(&0x1A0u32.to_le_bytes());
        f[0x108..0x10C].copy_from_slice(&0xC000_0005u32.to_le_bytes());
        f[0x118..0x120].copy_from_slice(&0x7FF6_1234u64.to_le_bytes());
        f[0x144..0x148].copy_from_slice(&3u32.to_le_bytes());
        f[0x148..0x14C].copy_from_slice(&4242u32.to_le_bytes());
        f[0x14C..0x150].copy_from_slice(&1_699_999_000u32.to_le_bytes());
        let name: Vec<u8> = "C:\\x\\kite.exe"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        f[0x1A0..0x1A4].copy_from_slice(&(name.len() as u32).to_le_bytes());
        f.resize(0x1A4 + name.len(), 0);
        f[0x1A4..].copy_from_slice(&name);
        let d = parse(&mut f).unwrap();
        assert_eq!(d.dump_type, "user");
        assert_eq!(d.process.as_deref(), Some("C:\\x\\kite.exe"));
        assert_eq!(d.exception_name, Some("ACCESS_VIOLATION"));
        assert_eq!(d.process_id, Some(4242));
        assert_eq!(d.process_created, Some(1_699_999_000));
        assert_eq!(d.time_unix, Some(1_700_000_000));
    }

    #[test]
    fn junk() {
        assert!(parse(&mut b"PAGEDU64".to_vec()).is_none());
        assert!(parse(&mut b"hello world".to_vec()).is_none());
    }
}
