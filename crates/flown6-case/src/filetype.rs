//! File type of a file from its beginning (magic bytes), for gallery and preview.
//!
//! What counts is the content, not the extension: a renamed JPEG file stays an image. The
//! formats are in the shared table [`crate::magic`]; the extension only helps where the
//! beginning read decides nothing (see [`detect`]).

/// Kind of the file as gallery and viewer distinguish them (`preview_kind` of the canonical
/// data layer, plus `office`).
pub const KINDS: [&str; 6] = ["image", "video", "audio", "pdf", "office", "text"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileType {
    pub mime: &'static str,
    /// One of [`KINDS`].
    pub kind: &'static str,
}

/// This many bytes from the start of the file are needed by [`detect`].
pub const HEAD_BYTES: usize = crate::magic::HEAD_BYTES;

/// Detects the type from `head` (start of the file, up to [`HEAD_BYTES`]) and the file name.
///
/// Authoritative is [`crate::magic::identify`]. The extension only counts where the beginning read
/// decides nothing: MP4 without an audio brand as `.m4a`, ZIP/OLE2 without a recognisable table of contents,
/// iWork packages and plain text.
pub fn detect(head: &[u8], name: &str) -> Option<FileType> {
    use crate::magic;
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let t = |mime, kind| Some(FileType { mime, kind });
    if let Some(fmt) = magic::identify(head) {
        // MP4 without an audio brand: whether it contains only sound is told only by the `moov` tree; the extension decides.
        if fmt == magic::MP4 && matches!(ext.as_str(), "m4a" | "m4b" | "m4r") {
            return t("audio/mp4", "audio");
        }
        if fmt == magic::ZIP || fmt == magic::OLE2 {
            let ole = fmt == magic::OLE2;
            return match magic::office(head) {
                Some(o) => o.mime(ole).and_then(|m| t(m, "office")),
                None if ole => ole_by_extension(&ext),
                None => zip_by_extension(&ext),
            };
        }
        return fmt.kind.and_then(|k| t(fmt.mime, k));
    }
    let bom = head.starts_with(b"\xEF\xBB\xBF");
    if (bom || matches!(ext.as_str(), "txt" | "md" | "csv" | "log")) && looks_like_text(head) {
        return t("text/plain", "text");
    }
    None
}

/// OLE2 without a directory at the start of the file: old Office formats only via the extension.
fn ole_by_extension(ext: &str) -> Option<FileType> {
    let t = |mime, kind| Some(FileType { mime, kind });
    match ext {
        "doc" | "dot" => t("application/msword", "office"),
        "xls" | "xlt" => t("application/vnd.ms-excel", "office"),
        "ppt" | "pps" => t("application/vnd.ms-powerpoint", "office"),
        _ => None,
    }
}

/// ZIP whose content at the start of the file reveals no document type: OOXML with unusual
/// entry order and iWork packages (ZIP with own preview `preview.jpg` or
/// `QuickLook/Thumbnail.*`) via the extension; the content is checked when building the preview image.
fn zip_by_extension(ext: &str) -> Option<FileType> {
    let t = |mime, kind| Some(FileType { mime, kind });
    match ext {
        "docx" | "docm" | "dotx" => t(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "office",
        ),
        "xlsx" | "xlsm" | "xltx" => t(
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "office",
        ),
        "pptx" | "pptm" | "potx" => t(
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "office",
        ),
        "pages" => t("application/vnd.apple.pages", "office"),
        "numbers" => t("application/vnd.apple.numbers", "office"),
        "key" => t("application/vnd.apple.keynote", "office"),
        _ => None,
    }
}

/// Valid UTF-8 (possibly cut off at the end) without control characters except tab/line break.
fn looks_like_text(head: &[u8]) -> bool {
    let valid = match std::str::from_utf8(head) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return false,
    };
    !valid.is_empty()
        && valid
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r' | '\u{feff}'))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn content_beats_extension() {
        let jpeg = b"\xFF\xD8\xFF\xE0\0\x10JFIF";
        assert_eq!(detect(jpeg, "foto.txt").map(|t| t.kind), Some("image"));
        assert_eq!(detect(b"%PDF-1.7", "x").map(|t| t.kind), Some("pdf"));
        assert_eq!(
            detect(b"hallo welt\n", "a.txt").map(|t| t.kind),
            Some("text")
        );
        assert_eq!(
            detect(b"hallo welt\n", "a.log").map(|t| t.kind),
            Some("text")
        );
        assert_eq!(detect(b"hallo welt\n", "a.conf"), None);
        assert_eq!(
            detect(b"\xEF\xBB\xBFhallo welt\n", "a.conf").map(|t| t.kind),
            Some("text"),
            "UTF-8 with BOM is text, whatever the extension"
        );
        assert_eq!(detect(b"\x00\x01\x02", "a.txt"), None);
        let mut docx = b"PK\x03\x04".to_vec();
        docx.resize(64, 0);
        assert_eq!(detect(&docx, "Plan.DOCX").map(|t| t.kind), Some("office"));
        assert_eq!(detect(&docx, "archiv.zip"), None);
        let mut odt = b"PK\x03\x04".to_vec();
        odt.resize(30, 0);
        odt.extend_from_slice(b"mimetypeapplication/vnd.oasis.opendocument.text");
        assert_eq!(
            detect(&odt, "x.bin").map(|t| t.mime),
            Some("application/vnd.oasis.opendocument.text")
        );
        assert_eq!(
            detect(b"ftyp", "x"),
            None,
            "too short for detection, but no panic"
        );
    }

    fn zip_entries(names: &[&str]) -> Vec<u8> {
        let mut z = Vec::new();
        for n in names {
            z.extend(b"PK\x03\x04");
            z.resize(z.len() + 22, 0);
            z.extend((n.len() as u16).to_le_bytes());
            z.extend([0, 0]);
            z.extend(n.as_bytes());
            z.extend([0x55; 40]);
        }
        z
    }

    #[test]
    fn office_from_content_not_extension() {
        let xlsx = zip_entries(&["[Content_Types].xml", "xl/workbook.xml"]);
        let t = detect(&xlsx, "umbenannt.zip").unwrap();
        assert_eq!(t.kind, "office");
        assert!(t.mime.contains("spreadsheetml"));
        // Content beats extension: spreadsheet with a .docx name stays a spreadsheet.
        assert!(
            detect(&xlsx, "Plan.docx")
                .unwrap()
                .mime
                .contains("spreadsheetml")
        );
        // Content without document entries: extension decides as before.
        let other = zip_entries(&["a.txt"]);
        assert_eq!(detect(&other, "Plan.docx").map(|t| t.kind), Some("office"));
        assert_eq!(detect(&other, "a.zip"), None);

        let mut msg = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1".to_vec();
        msg.resize(512, 0);
        msg.extend(
            "__substg1.0_0037001F"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        assert_eq!(detect(&msg, "brief.doc"), None, "Outlook message, not Word");
        let mut word = msg.clone();
        word.truncate(512);
        word.extend("WordDocument".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(
            detect(&word, "x.bin").map(|t| t.mime),
            Some("application/msword")
        );
    }

    #[test]
    fn ico_and_new_media_without_extension() {
        let mut ico = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
        ico.extend(1128u32.to_le_bytes());
        ico.extend(22u32.to_le_bytes());
        assert_eq!(detect(&ico, "favicon").map(|t| t.kind), Some("image"));
        assert_eq!(
            detect(b"fLaC\0\0\0\x22", "x").map(|t| t.kind),
            Some("audio")
        );
        assert_eq!(
            detect(b"RIFF\0\0\0\0AVI LIST", "x").map(|t| t.kind),
            Some("video")
        );
        assert_eq!(
            detect(b"8BPS\0\x01", "bild.jpg"),
            None,
            "PSD without preview"
        );
    }
}
