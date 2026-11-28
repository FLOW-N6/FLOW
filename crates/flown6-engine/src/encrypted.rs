//! Detect password-protected files (ADR 0058): the finding list "Encrypted files" shows where
//! content is hidden (archives, documents), so that it can be opened specifically.
//!
//! Detected (according to the public format descriptions):
//! - ZIP: bit 0 of the general-purpose flags in a local header or an entry of the central
//!   directory (ZipCrypto and WinZip AES).
//! - PDF: reference `/Encrypt` in the trailer (at the end, or at the start for linearized PDFs). Often only
//!   permissions are restricted (empty user password) – hence "encrypted", not "password".
//! - Office 2007 and later (OOXML) with password: OLE container with the stream `EncryptedPackage`.
//! - 7-Zip: AES coder (ID `06 F1 07 01`) in the header at the end of the file.
//! - RAR 5: encryption header (type 4) directly after the signature (encrypted file names).

/// Read access (offset, length), shared with the other selective parsers.
pub use crate::bytes::At;

const TAIL: u64 = 64 << 10;

fn find(h: &[u8], n: &[u8]) -> bool {
    h.windows(n.len()).any(|w| w == n)
}

/// Is the format a candidate at all (detected by header)?
pub fn candidate(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"%PDF")
        || head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
        || head.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C])
        || head.starts_with(b"Rar!\x1a\x07\x01\x00")
}

/// Kind of encryption, if the file is password-protected.
pub fn detect(r: &mut dyn At) -> Option<&'static str> {
    let size = r.size();
    let head = r.at(0, size.min(TAIL) as usize)?;
    let tail = || size.saturating_sub(TAIL);
    if head.starts_with(b"PK\x03\x04") {
        if head.get(6).is_some_and(|f| f & 1 != 0) {
            return Some("ZIP (password)");
        }
        let t = r.at(tail(), (size - tail()) as usize)?;
        let mut i = 0;
        while let Some(p) = t[i..].windows(4).position(|w| w == b"PK\x01\x02") {
            let at = i + p;
            if t.get(at + 8).is_some_and(|f| f & 1 != 0) {
                return Some("ZIP (password)");
            }
            i = at + 4;
        }
        return None;
    }
    if head.starts_with(b"%PDF") {
        let t = r.at(tail(), (size - tail()) as usize)?;
        return (find(&t, b"/Encrypt") || find(&head, b"/Encrypt")).then_some("PDF (encrypted)");
    }
    if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        // Directory entries usually lie at the start or at the end; check both areas.
        let name: Vec<u8> = "EncryptedPackage"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let first = r.at(0, size.min(1 << 20) as usize)?;
        if find(&first, &name) {
            return Some("Office (password)");
        }
        let t = r.at(tail(), (size - tail()) as usize)?;
        return find(&t, &name).then_some("Office (password)");
    }
    if head.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        // Start header: offset (from byte 32) and length of the next header.
        let off = u64::from_le_bytes(head.get(12..20)?.try_into().ok()?);
        let len = u64::from_le_bytes(head.get(20..28)?.try_into().ok()?);
        let start = 32u64.checked_add(off)?;
        let next = r.at(start, len.min(1 << 20) as usize)?;
        return find(&next, &[0x06, 0xF1, 0x07, 0x01]).then_some("7-Zip (AES)");
    }
    if head.starts_with(b"Rar!\x1a\x07\x01\x00") {
        // First header: CRC32 (4), size (vint), type (vint) – type 4 = encryption header.
        let mut p = 12usize;
        while head.get(p).is_some_and(|b| b & 0x80 != 0) {
            p += 1;
        }
        p += 1;
        return (head.get(p) == Some(&4)).then_some("RAR5 (encrypted headers)");
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let mut zip = b"PK\x03\x04\x14\x00\x01\x00".to_vec();
        zip.resize(100, 0);
        assert_eq!(detect(&mut zip), Some("ZIP (password)"));
        let mut plain = b"PK\x03\x04\x14\x00\x00\x00".to_vec();
        plain.resize(60, 0);
        let mut cd = b"PK\x01\x02\x14\x00\x14\x00\x01\x00".to_vec();
        cd.resize(46, 0);
        plain.extend_from_slice(&cd);
        assert_eq!(detect(&mut plain.clone()), Some("ZIP (password)"));
        plain[60 + 8] = 0;
        assert_eq!(detect(&mut plain), None);
        assert_eq!(
            detect(&mut b"%PDF-1.7\n...trailer << /Encrypt 5 0 R >>".to_vec()),
            Some("PDF (encrypted)")
        );
        assert_eq!(
            detect(&mut b"%PDF-1.7\n...trailer << /Root 1 0 R >>".to_vec()),
            None
        );
        let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole.resize(512, 0);
        ole.extend("EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(detect(&mut ole), Some("Office (password)"));
        let mut rar = b"Rar!\x1a\x07\x01\x00".to_vec();
        rar.extend_from_slice(&[0, 0, 0, 0, 0x0B, 0x04]);
        assert_eq!(detect(&mut rar), Some("RAR5 (encrypted headers)"));
        assert!(!candidate(b"hello"));
    }
}
