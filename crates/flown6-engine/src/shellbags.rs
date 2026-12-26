//! ShellBags (ADR 0044): folders a user opened in Explorer.
//!
//! Windows remembers window position and view per opened folder in the `BagMRU` tree
//! (`UsrClass.dat` under `Local Settings\Software\Microsoft\Windows\Shell\BagMRU`, for NTUSER under
//! `Software\Microsoft\Windows\Shell\BagMRU`). Each node carries a shell item with the name of the
//! folder level; the path results from the chain from the root to the node. ShellBags prove
//! access to a folder – also on network shares, removable media and folders deleted since –
//! together with the time of the node's last modification.
//!
//! This module decodes only the **name** of a shell item (enough for the path). Covered:
//! drives (0x2F), directories/files (0x30–0x3F, ASCII short name and Unicode name from the
//! extension block), network locations (0x40–0x4F), root folders with GUID (0x1F). Own
//! implementation based on publicly documented format descriptions ([MS-SHLLINK], ShellBags docs).

/// Determines the readable name of a shell item (empty if not derivable). Names with control
/// characters count as not decodable and yield an empty string.
pub fn item_name(b: &[u8]) -> String {
    let n = item_name_inner(b);
    if n.chars().any(|c| (c as u32) < 0x20) {
        String::new()
    } else {
        n
    }
}

fn item_name_inner(b: &[u8]) -> String {
    if b.len() < 3 {
        return String::new();
    }
    let class = b[2];
    match class & 0x70 {
        0x10 => {
            // Root folder (0x1F): 16-byte GUID at offset 4.
            if b.len() >= 20 {
                guid_name(&b[4..20])
            } else {
                String::new()
            }
        }
        0x20 => {
            if b.len() >= 6 && b[3].is_ascii_alphabetic() && b[4] == b':' {
                // Volume/drive (0x2F): ASCII name at offset 3 (e.g. "C:\\").
                ascii(&b[3..])
                    .trim_end_matches('\0')
                    .trim_end_matches('\\')
                    .to_string()
            } else if b.len() >= 20 {
                // User/known-folder item (0x2E): GUID at offset 4 (e.g. Desktop); do not read it as a
                // drive name – that would give garbage.
                guid_name(&b[4..20])
            } else {
                String::new()
            }
        }
        0x30 => {
            // File/directory (0x31 folder, 0x32 file): Unicode name from the extension block,
            // otherwise ASCII short name at offset 14.
            dir_name(b)
        }
        0x40 => {
            // Network location (0x41/0x42/0x46/0x47): ASCII \\server or share name at offset 5.
            let s = ascii(b.get(5..).unwrap_or_default());
            s.trim_end_matches('\0')
                .trim_start_matches('\\')
                .to_string()
        }
        _ => String::new(),
    }
}

/// Path from a shell item list (PIDL: items with u16 length prefix, terminated by length 0), e.g.
/// in `ComDlg32\OpenSavePidlMRU`. `None` if the lengths do not add up exactly to a list or no
/// item yields a name.
pub fn pidl_path(b: &[u8]) -> Option<String> {
    let mut work = MAX_WORK;
    pidl_path_at(b, 0, &mut work)
}

/// Maximum depth of embedded shell item lists (each level searches the item again).
const MAX_EMBED: usize = 4;

/// Work budget of one [`pidl_path`] call (items walked plus byte positions searched for an
/// embedded list). Real lists need a few thousand steps; a crafted item with many candidate
/// drive items would otherwise cost quadratic time per nesting level. Exhausted: `None`.
const MAX_WORK: usize = 1 << 20;

fn pidl_path_at(b: &[u8], depth: usize, work: &mut usize) -> Option<String> {
    let mut i = 0usize;
    let mut names = Vec::new();
    loop {
        *work = work.checked_sub(1)?;
        let len = usize::from(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]));
        if len == 0 {
            break;
        }
        if len < 3 || i + len > b.len() {
            return None;
        }
        let item = &b[i..i + len];
        // Library and search views (Windows 7+, class 0x00/0x70 with property store) carry the
        // real path as an embedded shell item list starting at a drive item: it replaces the
        // previous (virtual) levels.
        if let Some(p) = embedded_path(item, depth, work) {
            names = vec![p];
        } else {
            let n = item_name(item);
            if !n.is_empty() && n != "My Computer" {
                names.push(n);
            }
        }
        i += len;
    }
    (!names.is_empty()).then(|| names.join("\\"))
}

/// Embedded shell item list starting at a drive item (`<len> 2F "X:\\"`) inside an item that is
/// itself not a drive/folder.
fn embedded_path(item: &[u8], depth: usize, work: &mut usize) -> Option<String> {
    if depth >= MAX_EMBED || matches!(item.get(2)? & 0x70, 0x20 | 0x30 | 0x40) || item.len() < 32 {
        return None;
    }
    (3..item.len().saturating_sub(6)).find_map(|i| {
        *work = work.saturating_sub(1);
        if *work == 0 {
            return None;
        }
        let w = &item[i..i + 6];
        let drive = w[2] == 0x2F
            && w[3].is_ascii_alphabetic()
            && w[4] == b':'
            && w[5] == b'\\'
            && usize::from(u16::from_le_bytes([w[0], w[1]])) >= 6;
        if !drive {
            return None;
        }
        pidl_path_at(&item[i..], depth + 1, work)
            .filter(|p| p.len() > 2 && p.as_bytes().get(1) == Some(&b':'))
    })
}

fn ascii(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).to_string()
}

/// Directory/file item: prefers the Unicode long name from the extension block (0xBEEF0004), at
/// the place its version puts it; if the block does not add up, robustly determined as the longest
/// UTF-16 plaintext run after the signature; otherwise the ASCII short name at offset 14.
fn dir_name(b: &[u8]) -> String {
    if let Some(at) = find_sig(b, 0xBEEF0004)
        // Only behind the signature: the item's own header would read as a two-letter name.
        && let Some(long) = at
            .checked_sub(4)
            .and_then(|start| block_name(&b[start..]))
            .or_else(|| longest_utf16(&b[at + 4..]))
    {
        return long;
    }
    ascii(&b[14.min(b.len())..])
        .trim_end_matches('\0')
        .to_string()
}

/// Long name of an extension block 0xBEEF0004 (`b` starts at the block): size, version,
/// signature, creation and access time (DOS), identifier; from version 7 the file reference;
/// length of the localized name, unknown values (versions 8 and 9), then the name up to U+0000.
/// `None` if the block does not have this structure.
fn block_name(b: &[u8]) -> Option<String> {
    let u16_at = |i: usize| b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
    let block = b.get(..usize::from(u16_at(0)?))?;
    let at = match u16_at(2)? {
        3..=6 => 20,
        7 => 38,
        8 => 42,
        9 => 46,
        _ => return None,
    };
    let units: Vec<u16> = block
        .get(at..)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let end = units.iter().position(|&u| u == 0)?;
    String::from_utf16(&units[..end])
        .ok()
        .filter(|n| !n.is_empty() && !n.starts_with('@') && !n.chars().any(char::is_control))
}

/// Longest null-terminated UTF-16LE plaintext run (at least two characters) in `b`. The name can
/// start at an even or odd byte position, so both alignments are checked.
fn longest_utf16(b: &[u8]) -> Option<String> {
    let printable = |u: u16| {
        u >= 0x20
            && u != 0xFFFD
            && char::from_u32(u as u32)
                .map(|c| !c.is_control())
                .unwrap_or(false)
    };
    // Scoring a run (folder names are almost always ASCII/Latin): first the most Latin characters (<0x100), then the fewest non-Latin characters
    // (a misaligned run drags CJK characters along): so "docs" wins over "裺docs".
    let score = |r: &[u16]| {
        let latin = r.iter().filter(|&&u| u < 0x100).count();
        (latin, -((r.len() - latin) as isize))
    };
    let mut best: Vec<u16> = Vec::new();
    // Localized names as resource references (`@shell32.dll,-21813`) are not a folder name.
    let flush = |cur: &mut Vec<u16>, best: &mut Vec<u16>| {
        if cur.len() >= 2 && cur[0] != u16::from(b'@') && score(cur) > score(best) {
            *best = cur.clone();
        }
        cur.clear();
    };
    for align in [0usize, 1] {
        let mut cur: Vec<u16> = Vec::new();
        let mut i = align;
        while i + 1 < b.len() {
            let u = u16::from_le_bytes([b[i], b[i + 1]]);
            if u != 0 && printable(u) {
                cur.push(u);
            } else {
                flush(&mut cur, &mut best);
            }
            i += 2;
        }
        flush(&mut cur, &mut best);
    }
    (best.len() >= 2).then(|| String::from_utf16_lossy(&best))
}

fn find_sig(b: &[u8], sig: u32) -> Option<usize> {
    let s = sig.to_le_bytes();
    b.windows(4).position(|w| w == s)
}

fn guid_name(g: &[u8]) -> String {
    // Some well-known known-folder GUIDs; otherwise the GUID itself.
    let hx = guid_str(g);
    match hx.as_str() {
        "20D04FE0-3AEA-1069-A2D8-08002B30309D" => "My Computer".into(),
        "59031A47-3F72-44A7-89C5-5595FE6B30EE" => "%USERPROFILE%".into(),
        "374DE290-123F-4565-9164-39C4925E467B" => "Downloads".into(),
        "B4BFCC3A-DB2C-424C-B029-7FE99A87C641" => "Desktop".into(),
        "F02C1A0D-BE21-4350-88B0-7367FC96EF3C" => "Network".into(),
        "FDD39AD0-238F-46AF-ADB4-6C85480369C7" => "Documents".into(),
        "450D8FBA-AD25-11D0-98A8-0800361B1103" => "Documents".into(),
        "33E28130-4E1E-4676-835A-98395C3BC3BB" => "Pictures".into(),
        "4BD8D571-6D19-48D3-BE97-422220080E43" => "Music".into(),
        "18989B1D-99B5-455B-841C-AB7C74E4DDFC" => "Videos".into(),
        "031E4825-7B94-4DC3-B131-E946B44C8DD5" => "Libraries".into(),
        "5E6C858F-0E22-4760-9AFE-EA3317B67173" => "Home".into(),
        "679F85CB-0220-4080-B29B-5540CC05AAB6" => "Quick access".into(),
        "645FF040-5081-101B-9F08-00AA002F954E" => "Recycle Bin".into(),
        "21EC2020-3AEA-1069-A2DD-08002B30309D" => "Control Panel".into(),
        _ => format!("{{{hx}}}"),
    }
}

fn guid_str(g: &[u8]) -> String {
    if g.len() < 16 {
        return String::new();
    }
    let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let d2 = u16::from_le_bytes([g[4], g[5]]);
    let d3 = u16::from_le_bytes([g[6], g[7]]);
    format!(
        "{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_folder_item_0x2e_is_not_a_drive() {
        // 0x2E item with the Desktop GUID (B4BFCC3A-DB2C-424C-B029-7FE99A87C641) at offset 4.
        let mut it = vec![0x16, 0x00, 0x2E, 0x00];
        it.extend_from_slice(&[
            0x3A, 0xCC, 0xBF, 0xB4, 0x2C, 0xDB, 0x4C, 0x42, 0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87,
            0xC6, 0x41,
        ]);
        it.extend_from_slice(&[0, 0]);
        assert_eq!(item_name(&it), "Desktop");
        let drive = [0x19, 0x00, 0x2F, b'C', b':', b'\\', 0, 0];
        assert_eq!(item_name(&drive), "C:");
    }

    use super::*;

    #[test]
    fn pidl_drive_and_dir() {
        let mut pidl = Vec::new();
        // My Computer (0x1F) + C:\ + folder "Taxes"
        let mut root = vec![20u8, 0, 0x1F, 0x50];
        root.extend_from_slice(&[
            0xE0, 0x4F, 0xD0, 0x20, 0xEA, 0x3A, 0x69, 0x10, 0xA2, 0xD8, 0x08, 0x00, 0x2B, 0x30,
            0x30, 0x9D,
        ]);
        pidl.extend_from_slice(&root);
        let mut drv = vec![0u8, 0, 0x2F];
        drv.extend_from_slice(b"C:\\\0");
        drv[0] = drv.len() as u8;
        pidl.extend_from_slice(&drv);
        let mut dir = vec![0u8; 14];
        dir[2] = 0x31;
        dir.extend_from_slice(b"Taxes\0");
        dir[0] = dir.len() as u8;
        pidl.extend_from_slice(&dir);
        pidl.extend_from_slice(&[0, 0]);
        assert_eq!(pidl_path(&pidl).as_deref(), Some("C:\\Taxes"));
        // Length does not add up: no path.
        assert_eq!(pidl_path(&pidl[..pidl.len() - 3]), None);
        assert_eq!(pidl_path(b"abc"), None);
    }

    #[test]
    fn pidl_library_view_with_embedded_path() {
        // Library (GUID) + view item (class 0x00) with embedded PIDL C:\\Data.
        let mut pidl = vec![20u8, 0, 0x1F, 0x42];
        pidl.extend_from_slice(&[
            0x25, 0x48, 0x1E, 0x03, 0x94, 0x7B, 0xC3, 0x4D, 0xB1, 0x31, 0xE9, 0x46, 0xB4, 0x4C,
            0x8D, 0xD5,
        ]);
        let mut inner = vec![0u8, 0, 0x2F];
        inner.extend_from_slice(b"C:\\\0");
        inner[0] = inner.len() as u8;
        let mut dir = vec![0u8; 14];
        dir[2] = 0x31;
        dir.extend_from_slice(b"Data\0");
        dir[0] = dir.len() as u8;
        let mut view = vec![0u8, 0, 0x00, 0x00];
        view.extend_from_slice(b"1SPS some property store bytes ");
        view.extend_from_slice(&inner);
        view.extend_from_slice(&dir);
        view.extend_from_slice(&[0, 0, 0, 0]);
        let n = view.len() as u16;
        view[..2].copy_from_slice(&n.to_le_bytes());
        pidl.extend_from_slice(&view);
        pidl.extend_from_slice(&[0, 0]);
        assert_eq!(pidl_path(&pidl).as_deref(), Some("C:\\Data"));
    }

    #[test]
    fn resource_name_is_skipped() {
        let mut b = vec![0u8; 14];
        b[2] = 0x31;
        b.extend_from_slice(b"USERS\0");
        b.extend_from_slice(&[0, 0, 3, 0]);
        b.extend_from_slice(&0xBEEF0004u32.to_le_bytes());
        b.extend_from_slice(&[0; 10]);
        for t in ["Users", "@shell32.dll,-21813"] {
            b.extend(t.encode_utf16().flat_map(u16::to_le_bytes));
            b.extend_from_slice(&[0, 0]);
        }
        assert_eq!(item_name(&b), "Users");
    }

    #[test]
    fn drive_item() {
        // 0x2F Volume "C:\\"
        let mut b = vec![0u8; 3];
        b[2] = 0x2F;
        b.extend_from_slice(b"C:\\\0");
        assert_eq!(item_name(&b), "C:");
    }

    #[test]
    fn dir_item_unicode() {
        // 0x31 directory: short name + BEEF0004 block with Unicode name "Confidential".
        let mut b = vec![0u8; 14];
        b[2] = 0x31;
        b.extend_from_slice(b"CONFID~1\0"); // short name
        // extension block
        let mut blk = Vec::new();
        blk.extend_from_slice(&[0, 0]); // size
        blk.extend_from_slice(&3u16.to_le_bytes()); // version 3
        blk.extend_from_slice(&0xBEEF0004u32.to_le_bytes());
        blk.extend_from_slice(&[0; 4]); // created
        blk.extend_from_slice(&[0; 4]); // accessed
        blk.extend_from_slice(&3u16.to_le_bytes()); // version in the block
        let name: Vec<u8> = "Confidential"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        blk.extend_from_slice(&name);
        blk.extend_from_slice(&[0, 0]);
        b.extend_from_slice(&blk);
        assert_eq!(item_name(&b), "Confidential");
    }

    /// A folder item as Windows 10 writes it (block version 9) with this name.
    fn win10_item(name: &str) -> Vec<u8> {
        let mut b = vec![0u8, 0, 0x31, 0, 0, 0, 0, 0, 0x21, 0x5B, 0x11, 0x40, 0x10, 0];
        b.extend_from_slice(b"SHORT~1\0");
        let start = b.len();
        let mut blk = vec![0u8, 0, 9, 0];
        blk.extend_from_slice(&0xBEEF0004u32.to_le_bytes());
        blk.extend_from_slice(&[0x21, 0x5B, 0x11, 0x40, 0x21, 0x5B, 0x12, 0x40, 0x2E, 0]);
        blk.extend_from_slice(&[0, 0, 0x41, 0x42, 0x43, 0, 0, 0, 0x44, 0x45]);
        blk.extend_from_slice(&[0; 8]);
        blk.extend_from_slice(&[0, 0]); // no localized name
        blk.extend_from_slice(&[0xC3, 0xB2, 0xA1, 0x00, 0, 0, 0, 0]);
        blk.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        blk.extend_from_slice(&(start as u16).to_le_bytes());
        let n = blk.len() as u16;
        blk[..2].copy_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&blk);
        let n = b.len() as u16;
        b[..2].copy_from_slice(&n.to_le_bytes());
        b
    }

    /// Names of every script and length come from the block, never from the item header.
    #[test]
    fn dir_item_names_in_other_scripts() {
        for name in [
            "Документы",
            "写真",
            "新しいフォルダー",
            "Φωτογραφίες",
            "ab",
            "x",
            "📷 Fotos",
            "Größe Büro",
        ] {
            assert_eq!(item_name(&win10_item(name)), name);
        }
        // A block whose size does not fit: the text after the signature, else the short name.
        let mut b = win10_item("Steuer 2026");
        b[22] = 0xFF;
        b[23] = 0xFF;
        assert!(item_name(&b).ends_with("Steuer 2026"));
        let mut b = win10_item("");
        b[22] = 0xFF;
        b[23] = 0xFF;
        b.truncate(30);
        assert_eq!(item_name(&b), "SHORT~1");
    }

    /// Short network items and deeply embedded lists: no panic, bounded depth.
    #[test]
    fn short_and_nested_items() {
        for b in [&[3u8, 0, 0x41][..], &[4, 0, 0x42, 0], &[5, 0, 0x46, 0, 0]] {
            let _ = item_name(b);
            let _ = pidl_path(b);
        }
        // Item (class 0x00) embedding a list that again contains such an item …
        let mut inner = vec![6u8, 0, 0x2F, b'C', b':', b'\\', 0, 0];
        for _ in 0..200 {
            let mut item = vec![0u8, 0, 0x00];
            item.extend(vec![0u8; 29]);
            item.extend(&inner);
            let len = item.len() as u16;
            item[..2].copy_from_slice(&len.to_le_bytes());
            item.extend([0, 0]);
            inner = item;
        }
        let t = std::time::Instant::now();
        let _ = pidl_path(&inner);
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }

    /// An item full of candidate drive items whose lists never close: every candidate walks
    /// to the end of the item (quadratic). The work budget ends the search.
    #[test]
    fn crafted_candidates_hit_the_work_budget() {
        let mut item = vec![0u8, 0, 0x00];
        item.extend(vec![0u8; 29]);
        while item.len() < 0xFFF0 {
            item.extend_from_slice(&[6, 0, 0x2F, b'C', b':', b'\\']);
        }
        // A last item that overruns the end: no candidate list adds up.
        item.extend_from_slice(&[0xFF, 0x00]);
        let len = item.len() as u16;
        item[..2].copy_from_slice(&len.to_le_bytes());
        item.extend([0, 0]);
        let mut work = MAX_WORK;
        let t = std::time::Instant::now();
        assert_eq!(pidl_path_at(&item, 0, &mut work), None);
        assert_eq!(work, 0, "budget exhausted");
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }
}
