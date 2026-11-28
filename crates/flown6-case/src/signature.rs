//! File signatures and matching against the file extension: files whose extension does not match
//! the content (e.g. a ZIP archive named `photo.jpg`), ADR 0037.
//!
//! The formats come from the shared table [`crate::magic`]; only those with
//! `mismatch` count. Formats that apps store under arbitrary extensions (SQLite, binary plists,
//! texture caches, registry hives) and weak signatures (MP3 frame sync, `BM`) are left out,
//! so the category does not drown in noise.
//!
//! A file counts as misnamed if
//! - its content has a known signature but the extension is not one of its extensions, or
//! - the extension requires a signature (e.g. `.jpg`, `.pdf`, `.docx`, `.exe`) but the content
//!   carries none or a different one.
//!
//! Without an extension, with a neutral extension (`.bin`, `.dat`, `.tmp` …) or without content there is no verdict.

use crate::magic::{
    AVI, BMP, BZIP2, EBML, EVTX, FLAC, GIF, GZIP, JPEG, LNK, MP4, OGG, OLE2, PDF, PE, PNG, PSD,
    PST, RAR, RTF, SEVEN_Z, TIFF, WAV, WEBP, XZ, ZIP,
};

/// Format detected from the content (an entry of the shared table [`crate::magic`]).
pub type Signature = crate::magic::Format;

/// Result of the check for a misnamed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch {
    /// Detected format; `None` if the extension requires a signature but the content has none.
    pub detected: Option<Signature>,
    /// Format the extension promises (if the extension belongs to a known signature).
    pub claimed: Option<Signature>,
}

/// All formats that count in the check (for tests and docs).
pub fn signatures() -> impl Iterator<Item = &'static Signature> {
    crate::magic::FORMATS.iter().filter(|f| f.mismatch)
}

/// Extensions whose format always carries a signature at the start: if it is missing, the file
/// is misnamed. Not included: formats with an optional signature (MP3 without ID3, old MOV files,
/// `.db`, `.doc` as RTF …).
const STRICT: &[(&str, Signature)] = &[
    ("jpg", JPEG),
    ("jpeg", JPEG),
    ("png", PNG),
    ("gif", GIF),
    ("webp", WEBP),
    ("tif", TIFF),
    ("tiff", TIFF),
    ("heic", MP4),
    ("mp4", MP4),
    ("m4a", MP4),
    ("3gp", MP4),
    ("pdf", PDF),
    ("zip", ZIP),
    ("docx", ZIP),
    ("xlsx", ZIP),
    ("pptx", ZIP),
    ("odt", ZIP),
    ("ods", ZIP),
    ("odp", ZIP),
    ("epub", ZIP),
    ("apk", ZIP),
    ("jar", ZIP),
    ("7z", SEVEN_Z),
    ("rar", RAR),
    ("gz", GZIP),
    ("bz2", BZIP2),
    ("xz", XZ),
    ("doc", OLE2),
    ("rtf", RTF),
    ("bmp", BMP),
    ("xls", OLE2),
    ("ppt", OLE2),
    ("msg", OLE2),
    ("msi", OLE2),
    ("exe", PE),
    ("dll", PE),
    ("sys", PE),
    ("scr", PE),
    ("ogg", OGG),
    ("wav", WAV),
    ("avi", AVI),
    ("mkv", EBML),
    ("webm", EBML),
    ("flac", FLAC),
    ("evtx", EVTX),
    ("lnk", LNK),
    ("pst", PST),
    ("psd", PSD),
];

/// Extensions without a specific format: programs store all sorts of things under them (caches,
/// intermediate states, backups). There is no verdict for them.
const NEUTRAL: &[&str] = &[
    "bin",
    "dat",
    "data",
    "tmp",
    "temp",
    "cache",
    "bak",
    "old",
    "orig",
    "part",
    "partial",
    "crdownload",
    "download",
    "blob",
    "dmp",
    "chunk",
    "obj",
    "idx",
    "pack",
    "sav",
    "backup",
];

/// Format from the start of the file, as far as it counts in the check (without weak signatures and without
/// formats that apps store under arbitrary extensions).
pub fn signature(head: &[u8]) -> Option<Signature> {
    crate::magic::identify(head).filter(|f| f.mismatch)
}

/// Extension of a file name (lower case, without dot); `None` without a dot or for `.name`.
pub fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() || ext.len() > 12 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// Checks whether the extension of `name` matches the content (`head`); `Some` for a misnamed
/// file. `size` 0 (empty, deleted without content) never gives a verdict.
pub fn mismatch(head: &[u8], name: &str, size: u64) -> Option<Mismatch> {
    if size == 0 || head.is_empty() {
        return None;
    }
    // Windows component store: deltas (`PA30`/`PA19`, also behind a 4-byte checksum) and
    // compressed manifests (`DCM\x01` …) carry the extension of the target file.
    if [
        &head[..head.len().min(4)],
        head.get(4..8).unwrap_or_default(),
    ]
    .iter()
    .any(|h| *h == b"PA30" || *h == b"PA19")
        || (head.len() >= 4 && head.starts_with(b"DC") && head[3] == 1)
    {
        return None;
    }
    let ext = extension(name)?;
    // Backups in the component store: `datei.dll_0d29dca9` counts as `.dll`.
    let ext = match ext.rsplit_once('_') {
        Some((base, tag)) if tag.len() == 8 && tag.bytes().all(|c| c.is_ascii_hexdigit()) => {
            base.to_string()
        }
        _ => ext,
    };
    // Purely numeric extensions: versions (`libc.so.6`), rotations (`syslog.1`), parts (`.001`).
    if ext.bytes().all(|c| c.is_ascii_digit()) || NEUTRAL.contains(&ext.as_str()) {
        return None;
    }
    let claimed = STRICT
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, s)| *s)
        .or_else(|| signatures().find(|s| s.extensions[0] == ext).copied());
    match signature(head) {
        Some(found) if found.extensions.contains(&ext.as_str()) => None,
        Some(found) => Some(Mismatch {
            detected: Some(found),
            claimed,
        }),
        None => {
            let strict = STRICT.iter().any(|(e, _)| *e == ext);
            // Weak signatures (BMP "BM", MP3 frames) clear a file with a matching
            // extension, but never accuse one.
            let weak_ok =
                crate::magic::identify(head).is_some_and(|f| f.extensions.contains(&ext.as_str()));
            (strict && !weak_ok).then_some(Mismatch {
                detected: None,
                claimed,
            })
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn zip() -> Vec<u8> {
        let mut z = b"PK\x03\x04\x14\0\0\0\x08\0".to_vec();
        z.resize(64, 0);
        z
    }

    #[test]
    fn zip_named_jpg() {
        let m = mismatch(&zip(), "photo.jpg", 4096).unwrap();
        assert_eq!(m.detected.unwrap().label, "ZIP");
        assert_eq!(m.claimed.unwrap().label, "JPEG");
    }

    #[test]
    fn matching_extensions_pass() {
        assert_eq!(mismatch(&zip(), "Plan.DOCX", 10), None);
        assert_eq!(mismatch(b"\xFF\xD8\xFF\xE0\0\x10JFIF", "a.jpeg", 10), None);
        assert_eq!(mismatch(b"%PDF-1.7\n", "x.pdf", 10), None);
        assert_eq!(
            mismatch(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", "Thumbs.db", 10),
            None
        );
    }

    #[test]
    fn strict_extension_without_signature() {
        let m = mismatch(b"just some text, not an image", "foto.jpg", 28).unwrap();
        assert_eq!(m.detected, None);
        assert_eq!(m.claimed.unwrap().label, "JPEG");
        let m = mismatch(&[0x37u8; 64], "geheim.docx", 64).unwrap();
        assert_eq!(m.claimed.unwrap().label, "ZIP");
        // Text disguised as an image (a note in `note.bmp`).
        let m = mismatch(b"meeting at the harbour == tuesday", "note.bmp", 33).unwrap();
        assert_eq!(m.detected, None);
        assert_eq!(m.claimed.unwrap().label, "BMP");
        assert!(mismatch(b"plain text pretending", "brief.doc", 21).is_some());
        assert!(mismatch(b"plain text pretending", "brief.rtf", 21).is_some());
    }

    #[test]
    fn weak_signature_exonerates_matching_extension() {
        // Real BMP: only "BM" as a (weak) signature – no wrong extension.
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&70u32.to_le_bytes());
        bmp.resize(70, 0);
        bmp[14] = 40;
        assert!(mismatch(&bmp, "bild.bmp", 70).is_none());
        // RTF under .doc (Word saves this way) and OLE2 under .doc are fine.
        assert!(mismatch(b"{\\rtf1\\ansi hello}", "brief.doc", 18).is_none());
        let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole.resize(512, 0);
        assert!(mismatch(&ole, "brief.doc", 512).is_none());
    }

    #[test]
    fn no_verdict() {
        // no extension, neutral, numeric, empty, unknown extension without signature
        assert_eq!(mismatch(&zip(), "archive", 10), None);
        assert_eq!(mismatch(&zip(), "f_000123.dat", 10), None);
        assert_eq!(mismatch(&zip(), "syslog.1", 10), None);
        assert_eq!(mismatch(&zip(), "x.jpg", 0), None);
        assert_eq!(mismatch(b"hello", "notes.txt", 5), None);
        assert_eq!(
            mismatch(b"SQLite format 3\0", "store.jpg", 16).map(|m| m.detected),
            Some(None)
        );
    }

    #[test]
    fn windows_component_store() {
        let mut delta = b"\x6c\xc1\xf4\xeaPA30Z\xe0".to_vec();
        delta.resize(32, 0);
        assert_eq!(mismatch(&delta, "ptpprov.dll", 2994), None);
        assert_eq!(mismatch(b"PA30\0\0\0\0\0\0", "a.png", 10), None);
        assert_eq!(mismatch(b"DCM\x01PA30", "x.manifest", 10), None);
        let mut pe = vec![0u8; 0x100];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3C] = 0x80;
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        assert_eq!(mismatch(&pe, "x.dll_0d29dca9", 0x100), None);
        assert_eq!(mismatch(&pe, "WEB.rs", 0x100), None);
        assert!(mismatch(&pe, "x.png_0d29dca9", 0x100).is_some());
    }

    #[test]
    fn jpeg_named_txt() {
        let m = mismatch(b"\xFF\xD8\xFF\xE0\0\x10JFIF", "notes.txt", 10).unwrap();
        assert_eq!(m.detected.unwrap().mime, "image/jpeg");
        assert_eq!(m.claimed, None);
    }

    #[test]
    fn pe_needs_plausible_header() {
        let mut pe = vec![0u8; 0x100];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x18] = 0x40;
        pe[0x3C] = 0x80;
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        assert_eq!(signature(&pe), Some(PE));
        assert!(mismatch(&pe, "urlaub.jpg", 0x100).is_some());
        let mut fake = pe.clone();
        fake[0x80..0x84].copy_from_slice(b"XX\0\0");
        assert_eq!(signature(&fake), None, "MZ without PE header at e_lfanew");
        assert_eq!(signature(b"MZ is a text"), None);
    }
}
