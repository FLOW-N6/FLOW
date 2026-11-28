//! Version information of Windows programs (PE, ADR 0054): `OriginalFilename`, `InternalName`,
//! `FileDescription`, `CompanyName`, `ProductName`, `FileVersion` from the `RT_VERSION` resource.
//!
//! Purpose: detect renamed programs – `magnify.exe` that is really `cmd.exe`
//! (accessibility backdoor), a tool disguising itself as `svchost.exe`. Windows programs carry
//! their original name in the version resource; if the file name differs from it, the file
//! has been renamed.
//!
//! Own implementation based on the Microsoft PE/COFF specification (DOS header, COFF header, optional
//! header, section table, resource directory) and the documented VS_VERSIONINFO structure.

/// Read access (offset, length), shared with the other selective parsers.
pub use crate::bytes::At;
use crate::bytes::{le16, le32};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct VersionInfo {
    pub original_filename: Option<String>,
    pub internal_name: Option<String>,
    pub file_description: Option<String>,
    pub company_name: Option<String>,
    pub product_name: Option<String>,
    pub file_version: Option<String>,
}

const RT_VERSION: u32 = 16;
const MAX_VERSION: usize = 64 << 10;

/// Version information of a PE program; `None` without a valid PE header or without a version resource.
pub fn version_info(r: &mut dyn At) -> Option<VersionInfo> {
    let dos = r.at(0, 64)?;
    if dos.get(..2) != Some(b"MZ") {
        return None;
    }
    let pe = u64::from(le32(&dos, 0x3C)?);
    let coff = r.at(pe, 24)?;
    if coff.get(..4) != Some(b"PE\0\0") {
        return None;
    }
    let sections = usize::from(le16(&coff, 6)?).min(96);
    let opt_size = usize::from(le16(&coff, 20)?);
    let opt = r.at(pe + 24, opt_size)?;
    let dirs = match le16(&opt, 0)? {
        0x10b => 96,
        0x20b => 112,
        _ => return None,
    };
    let res_rva = le32(&opt, dirs + 2 * 8)?;
    if res_rva == 0 {
        return None;
    }
    let table = r.at(pe + 24 + opt_size as u64, sections * 40)?;
    let secs: Vec<(u32, u32, u32)> = table
        .as_chunks::<40>()
        .0
        .iter()
        .filter_map(|s| {
            let vsize = le32(s, 8)?;
            let va = le32(s, 12)?;
            let raw_size = le32(s, 16)?;
            let raw = le32(s, 20)?;
            Some((va, vsize.max(raw_size), raw))
        })
        .collect();
    let to_off = |rva: u32| -> Option<u64> {
        secs.iter()
            .find(|(va, size, _)| rva >= *va && rva < va.saturating_add(*size))
            .map(|(va, _, raw)| u64::from(*raw) + u64::from(rva - va))
    };
    let base = to_off(res_rva)?;
    // Type RT_VERSION → first name → first language → data description.
    let mut off = find_entry(r, base, 0, Some(RT_VERSION))?;
    for _ in 0..2 {
        if off & 0x8000_0000 == 0 {
            break;
        }
        off = find_entry(r, base, off & 0x7FFF_FFFF, None)?;
    }
    if off & 0x8000_0000 != 0 {
        return None;
    }
    let data = r.at(base + u64::from(off), 16)?;
    let size = (le32(&data, 4)? as usize).min(MAX_VERSION);
    let blob = r.at(to_off(le32(&data, 0)?)?, size)?;
    parse_version(&blob)
}

/// Entry of a resource directory: with `id` the entry with this number, otherwise the first.
fn find_entry(r: &mut dyn At, base: u64, dir: u32, id: Option<u32>) -> Option<u32> {
    let h = r.at(base + u64::from(dir), 16)?;
    let n = usize::from(le16(&h, 12)?) + usize::from(le16(&h, 14)?);
    let entries = r.at(base + u64::from(dir) + 16, n.min(4096) * 8)?;
    entries.as_chunks::<8>().0.iter().find_map(|e| {
        let name = le32(e, 0)?;
        let target = le32(e, 4)?;
        match id {
            Some(id) if name != id => None,
            _ => Some(target),
        }
    })
}

/// Values of the StringFileInfo: every string is `wLength, wValueLength, wType, szKey (UTF-16,
/// NUL), alignment to 4 bytes, value (UTF-16, NUL)`. The key is searched for as UTF-16 in the
/// blob; the value follows after the alignment relative to the start of the blob.
fn parse_version(blob: &[u8]) -> Option<VersionInfo> {
    let get = |key: &str| -> Option<String> {
        let pat: Vec<u8> = key
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let pos = blob.windows(pat.len()).position(|w| w == pat.as_slice())?;
        // The key is 6 bytes after the start of the structure; wValueLength = characters incl. NUL.
        let start = pos.checked_sub(6)?;
        let chars = usize::from(le16(blob, start + 2)?);
        let mut v = pos + pat.len();
        v = v.next_multiple_of(4);
        let end = v.checked_add(chars * 2)?.min(blob.len());
        let s = crate::bytes::utf16le_z(blob.get(v..end)?)
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    };
    let vi = VersionInfo {
        original_filename: get("OriginalFilename"),
        internal_name: get("InternalName"),
        file_description: get("FileDescription"),
        company_name: get("CompanyName"),
        product_name: get("ProductName"),
        file_version: get("FileVersion"),
    };
    (vi != VersionInfo::default()).then_some(vi)
}

/// Base name without `.mui` and extension, lower case: `CMD.EXE.MUI` → `cmd`.
fn stem(n: &str) -> String {
    let n = n.trim().to_lowercase();
    let n = n.strip_suffix(".mui").unwrap_or(&n);
    n.rsplit_once('.').map_or(n, |(s, _)| s).to_string()
}

/// Microsoft programs that attackers use renamed: shells and "living off the land" tools.
const SHELLS_AND_LOLBINS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "powershell_ise",
    "explorer",
    "taskmgr",
    "regedit",
    "regedt32",
    "rundll32",
    "regsvr32",
    "mshta",
    "wscript",
    "cscript",
    "certutil",
    "bitsadmin",
    "msbuild",
    "installutil",
    "regasm",
    "regsvcs",
    "wmic",
    "net",
    "net1",
    "sc",
    "schtasks",
    "at",
    "reg",
    "vssadmin",
    "wevtutil",
    "bcdedit",
    "ntdsutil",
    "netsh",
    "whoami",
    "msiexec",
    "csc",
    "cdb",
    "procdump",
    "psexec",
    "mstsc",
    "ftp",
    "tftp",
    "nltest",
    "dsquery",
    "esentutl",
    "diskshadow",
    "wbadmin",
    "cmstp",
    "odbcconf",
    "forfiles",
    "pcalua",
    "makecab",
    "expand",
    "curl",
    "tar",
];

fn common_prefix(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

/// Is `name` (file name in the image) a suspiciously renamed program? Basic rule: the name does not
/// match the original name of the version resource (extension, `.mui`, case do not
/// count; copies with a suffix like "setup (1).exe" neither). Because Microsoft names many programs
/// differently internally (Magnify → ScreenMagnifier, Narrator → SR), for Microsoft programs a finding only counts
/// if the original name is a shell or a known attacker tool (cmd.exe as
/// sethc.exe, certutil.exe as update.exe). For other vendors, variants with a common
/// beginning (at least five characters) do not count as a rename.
pub fn renamed(name: &str, original: &str, company: Option<&str>) -> bool {
    let (a, b) = (stem(name), stem(original));
    if b.is_empty() || a.starts_with(&b) || b.starts_with(&a) {
        return false;
    }
    let microsoft = company.is_some_and(|c| c.to_lowercase().contains("microsoft"));
    if microsoft {
        SHELLS_AND_LOLBINS.contains(&b.as_str())
    } else {
        common_prefix(&a, &b) < 5
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    /// String structure of the StringFileInfo (aligned from `at`).
    fn string_entry(out: &mut Vec<u8>, key: &str, val: &str) {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let start = out.len();
        let v = utf16z(val);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&((v.len() / 2) as u16).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&utf16z(key));
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out.extend_from_slice(&v);
        let len = (out.len() - start) as u16;
        out[start..start + 2].copy_from_slice(&len.to_le_bytes());
    }

    /// Minimal PE32+ with one section .rsrc (RVA 0x1000 = file offset 0x400) and a version resource.
    fn sample(original: &str) -> Vec<u8> {
        let mut f = vec![0u8; 0x400];
        f[..2].copy_from_slice(b"MZ");
        f[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        f[0x80..0x84].copy_from_slice(b"PE\0\0");
        f[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        f[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        let opt = 0x98;
        f[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        f[opt + 112 + 16..opt + 112 + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        let sec = opt + 240;
        f[sec..sec + 5].copy_from_slice(b".rsrc");
        f[sec + 8..sec + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        f[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        f[sec + 16..sec + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        f[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes());
        // Resources: type directory @0, name @0x18, language @0x30, data @0x48, blob @0x60.
        let mut r = vec![0u8; 0x60];
        let dir = |r: &mut Vec<u8>, at: usize, id: u32, target: u32| {
            r[at + 14..at + 16].copy_from_slice(&1u16.to_le_bytes());
            r[at + 16..at + 20].copy_from_slice(&id.to_le_bytes());
            r[at + 20..at + 24].copy_from_slice(&target.to_le_bytes());
        };
        dir(&mut r, 0, 16, 0x8000_0018);
        dir(&mut r, 0x18, 1, 0x8000_0030);
        dir(&mut r, 0x30, 0x409, 0x48);
        let mut blob = Vec::new();
        blob.extend_from_slice(&[0; 6]);
        blob.extend_from_slice(&utf16z("VS_VERSION_INFO"));
        string_entry(&mut blob, "CompanyName", "Microsoft Corporation");
        string_entry(&mut blob, "FileDescription", "Windows Command Processor");
        string_entry(&mut blob, "InternalName", "cmd");
        string_entry(&mut blob, "OriginalFilename", original);
        r[0x48..0x4C].copy_from_slice(&0x1060u32.to_le_bytes());
        r[0x4C..0x50].copy_from_slice(&(blob.len() as u32).to_le_bytes());
        r.extend_from_slice(&blob);
        f.extend_from_slice(&r);
        f
    }

    #[test]
    fn reads_version_info() {
        let v = version_info(&mut sample("Cmd.Exe.MUI")).unwrap();
        assert_eq!(v.original_filename.as_deref(), Some("Cmd.Exe.MUI"));
        assert_eq!(v.internal_name.as_deref(), Some("cmd"));
        assert_eq!(v.company_name.as_deref(), Some("Microsoft Corporation"));
        assert_eq!(
            v.file_description.as_deref(),
            Some("Windows Command Processor")
        );
        let ms = Some("Microsoft Corporation");
        assert!(renamed("Magnify.exe", "Cmd.Exe.MUI", ms));
        assert!(!renamed("cmd.exe", "Cmd.Exe.MUI", ms));
        // Microsoft's own internal names are not a finding.
        assert!(!renamed("Magnify.exe", "ScreenMagnifier.exe", ms));
        assert!(!renamed("Narrator.exe", "SR.exe", ms));
        assert!(renamed("update.exe", "CertUtil.exe", ms));
        assert!(!renamed(
            "ChromeSetup (1).exe",
            "ChromeSetup.exe",
            Some("Google LLC")
        ));
        assert!(!renamed(
            "FlashPlayerApp.exe",
            "FlashPlayerCPLApp.cpl",
            Some("Adobe Systems Incorporated")
        ));
        assert!(renamed(
            "svchost.exe",
            "psexec.c",
            Some("Sysinternals - www.sysinternals.com")
        ));
        assert!(renamed(
            "svchost.exe",
            "mimikatz.exe",
            Some("gentilkiwi (Benjamin DELPY)")
        ));
        assert!(renamed("svchost.exe", "agent.exe", None));
        assert!(!renamed("x.exe", "", None));
    }

    #[test]
    fn junk() {
        assert!(version_info(&mut b"MZ".to_vec()).is_none());
        assert!(version_info(&mut vec![0; 512]).is_none());
    }

    /// Section with PointerToRawData near u32::MAX (overflow at raw + distance) and damaged
    /// variants: no panic.
    #[test]
    fn hostile_section_table() {
        let mut f = sample("Cmd.Exe");
        let sec = 0x98 + 240;
        f[sec + 20..sec + 24].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        assert!(version_info(&mut f).is_none());
        for mut m in crate::value::corrupt_variants(&sample("Cmd.Exe"), 3000) {
            let _ = version_info(&mut m);
        }
    }
}
