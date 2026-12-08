//! File format from the content (magic bytes): the one table that gallery/preview
//! ([`crate::filetype`]), MIME detection ([`crate::thumb::sniff_mime`]) and extension matching
//! ([`crate::signature`], ADR 0037) read from.
//!
//! Each format is listed here exactly once, with short name, MIME type, kind (`preview_kind` of the
//! canonical data layer or `office`), usual extensions and two flags:
//! - `weak`: the signature is weak (`BM`, MP3 frame sync). It suffices for a preview, but not
//!   as a finding ("detected type") and not for extension matching.
//! - `mismatch`: the format counts in extension matching. It is off for weak signatures and
//!   for formats that apps store under arbitrary extensions (SQLite, binary plists, texture caches).
//!
//! Where the signature is ambiguous (ZIP and OLE2 containers), [`office`] looks into the content.

/// A format detected from the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// Short name, e.g. `ZIP`, `JPEG`, `Windows program (PE/MZ)`.
    pub label: &'static str,
    pub mime: &'static str,
    /// Kind for gallery and viewer (`image`, `video`, `audio`, `pdf`, `office`); `None` for everything
    /// without a preview. ZIP and OLE2 get their kind only via [`office`].
    pub kind: Option<&'static str>,
    /// Usual extensions (lower case, without dot); the first is the typical one.
    pub extensions: &'static [&'static str],
    pub weak: bool,
    pub mismatch: bool,
}

/// At most this many bytes from the start of the file are evaluated by [`identify`] (one cluster size: costs
/// no more than 512 bytes when reading, but is enough for Office tables of contents and PDF).
pub const HEAD_BYTES: usize = 4096;

const fn f(
    label: &'static str,
    mime: &'static str,
    kind: Option<&'static str>,
    extensions: &'static [&'static str],
) -> Format {
    Format {
        label,
        mime,
        kind,
        extensions,
        weak: false,
        mismatch: true,
    }
}

/// Like [`f`], but not in extension matching.
const fn quiet(mut fmt: Format) -> Format {
    fmt.mismatch = false;
    fmt
}

/// Weak signature: only for preview/MIME, no finding.
const fn weak(mut fmt: Format) -> Format {
    fmt.weak = true;
    fmt.mismatch = false;
    fmt
}

const IMAGE: Option<&str> = Some("image");
const VIDEO: Option<&str> = Some("video");
const AUDIO: Option<&str> = Some("audio");

pub const JPEG: Format = f(
    "JPEG",
    "image/jpeg",
    IMAGE,
    &["jpg", "jpeg", "jpe", "jfif", "jif", "thm"],
);
pub const PNG: Format = f("PNG", "image/png", IMAGE, &["png", "apng"]);
pub const GIF: Format = f("GIF", "image/gif", IMAGE, &["gif"]);
pub const WEBP: Format = f("WebP", "image/webp", IMAGE, &["webp"]);
pub const BMP: Format = weak(f("BMP", "image/bmp", IMAGE, &["bmp", "dib"]));
pub const TIFF: Format = f(
    "TIFF",
    "image/tiff",
    IMAGE,
    &[
        "tif", "tiff", "dng", "cr2", "nef", "nrw", "arw", "srf", "sr2", "orf", "rw2", "pef", "srw",
        "erf", "3fr", "kdc", "dcr", "mos", "iiq", "raw",
    ],
);
pub const ICO: Format = f("Windows icon (ICO)", "image/x-icon", IMAGE, &["ico"]);
pub const KTX: Format = quiet(f("KTX", "image/ktx", IMAGE, &["ktx"]));
pub const KTX2: Format = quiet(f("KTX2", "image/ktx2", IMAGE, &["ktx2"]));
/// Apple texture container (`.atx`, app snapshots): image, but without a built-in decoder.
pub const APPLE_TEXTURE: Format = quiet(f(
    "Apple texture",
    "image/x-apple-texture",
    IMAGE,
    &["atx", "ktx"],
));
pub const PSD: Format = f(
    "Photoshop",
    "image/vnd.adobe.photoshop",
    None,
    &["psd", "psb"],
);

/// ISO-BMFF (`ftyp`): one format for extension matching, different MIME types depending on the brand.
const ISO_BMFF_LABEL: &str = "MP4/QuickTime/HEIF (ISO-BMFF)";
const ISO_BMFF_EXT: &[&str] = &[
    "mp4", "m4v", "m4a", "m4b", "m4p", "m4r", "mov", "qt", "3gp", "3g2", "3gpp", "heic", "heif",
    "hif", "avif", "cr3", "f4v", "f4a", "f4p", "mj2", "jp2", "jpx", "jpm", "ismv", "isma", "cmfv",
    "cmfa", "aax", "mpg4", "dvb", "crm",
];
pub const MP4: Format = f(ISO_BMFF_LABEL, "video/mp4", VIDEO, ISO_BMFF_EXT);
pub const QUICKTIME: Format = f(ISO_BMFF_LABEL, "video/quicktime", VIDEO, ISO_BMFF_EXT);
pub const MP4_AUDIO: Format = f(ISO_BMFF_LABEL, "audio/mp4", AUDIO, ISO_BMFF_EXT);
pub const HEIC: Format = f(ISO_BMFF_LABEL, "image/heic", IMAGE, ISO_BMFF_EXT);

pub const AVI: Format = f("AVI", "video/x-msvideo", VIDEO, &["avi", "divx"]);
pub const EBML: Format = f(
    "Matroska/WebM",
    "video/webm",
    VIDEO,
    &["mkv", "webm", "mka", "mks", "mk3d"],
);
pub const WAV: Format = f("WAVE", "audio/wav", AUDIO, &["wav", "wave", "bwf"]);
pub const OGG: Format = f(
    "Ogg",
    "audio/ogg",
    AUDIO,
    &["ogg", "oga", "ogv", "ogx", "opus", "spx", "ogm"],
);
const MP3_EXT: &[&str] = &["mp3", "mp2", "mpga", "aac"];
pub const ID3: Format = f("MP3 (ID3)", "audio/mpeg", AUDIO, MP3_EXT);
/// MP3 without an ID3 header (frame sync only) or with an unknown ID3 version.
pub const MP3: Format = weak(f("MP3", "audio/mpeg", AUDIO, MP3_EXT));
pub const FLAC: Format = f("FLAC", "audio/flac", AUDIO, &["flac"]);
pub const AMR: Format = f("AMR", "audio/amr", AUDIO, &["amr", "3ga"]);
/// Core Audio Format (system sounds, speech output on iOS/macOS).
pub const CAF: Format = f("Core Audio (CAF)", "audio/x-caf", AUDIO, &["caf"]);
pub const AIFF: Format = f("AIFF", "audio/aiff", AUDIO, &["aif", "aiff", "aifc"]);

pub const PDF: Format = f("PDF", "application/pdf", Some("pdf"), &["pdf", "ai", "fdf"]);
pub const RTF: Format = f(
    "RTF",
    "application/rtf",
    Some("office"),
    &["rtf", "doc", "wri"],
);
pub const ZIP: Format = f(
    "ZIP",
    "application/zip",
    None,
    &[
        "zip",
        "zipx",
        "jar",
        "war",
        "ear",
        "aar",
        "apk",
        "aab",
        "apks",
        "xapk",
        "apkm",
        "ipa",
        "docx",
        "docm",
        "dotx",
        "dotm",
        "xlsx",
        "xlsm",
        "xltx",
        "xltm",
        "xlsb",
        "xlam",
        "pptx",
        "pptm",
        "potx",
        "potm",
        "ppsx",
        "ppsm",
        "ppam",
        "sldx",
        "vsdx",
        "vsdm",
        "vssx",
        "vstx",
        "odt",
        "ods",
        "odp",
        "odg",
        "odf",
        "odc",
        "odb",
        "ott",
        "ots",
        "otp",
        "otg",
        "sxw",
        "sxc",
        "sxi",
        "epub",
        "kmz",
        "xpi",
        "nupkg",
        "vsix",
        "appx",
        "appxbundle",
        "msix",
        "msixbundle",
        "3mf",
        "usdz",
        "cbz",
        "oxps",
        "xps",
        "pages",
        "numbers",
        "key",
        "whl",
        "egg",
        "idml",
        "sketch",
        "mrpack",
        "mcpack",
        "mcworld",
        "ora",
        "kra",
        "fla",
        "xd",
        "gdoc",
        "one",
        "onepkg",
        "wmz",
        "itsx",
        "sb3",
        "pkpass",
        "ggb",
        "twbx",
        "pbix",
        "qgz",
        "smpk",
        "scrivx",
    ],
);
pub const OLE2: Format = f(
    "OLE2 (old Office, MSI, Outlook message)",
    "application/x-ole-storage",
    None,
    &[
        "doc", "dot", "xls", "xlt", "xla", "ppt", "pps", "pot", "msg", "msi", "msp", "mst", "pub",
        "vsd", "vss", "vst", "mpp", "db", "wps", "wpt", "sdb", "mdz", "xlb", "xlw", "max", "ppa",
        "suo", "adp", "mtw", "msc", "hwp", "apr", "wiz", "sldprt", "sldasm", "slddrw", "ole",
        "oft",
    ],
);
pub const SEVEN_Z: Format = f("7-Zip", "application/x-7z-compressed", None, &["7z"]);
pub const RAR: Format = f("RAR", "application/vnd.rar", None, &["rar", "cbr", "r00"]);
pub const GZIP: Format = f(
    "gzip",
    "application/gzip",
    None,
    &[
        "gz", "tgz", "gzip", "svgz", "emz", "wmz", "z", "taz", "cpgz", "loggz",
    ],
);
pub const BZIP2: Format = f(
    "bzip2",
    "application/x-bzip2",
    None,
    &["bz2", "tbz2", "tbz", "bz"],
);
pub const XZ: Format = f("xz", "application/x-xz", None, &["xz", "txz"]);
pub const PE: Format = f(
    "Windows program (PE/MZ)",
    "application/vnd.microsoft.portable-executable",
    None,
    &[
        "exe", "dll", "sys", "scr", "ocx", "cpl", "com", "drv", "efi", "mui", "ax", "tlb", "ime",
        "acm", "mun", "node", "pyd", "fon", "winmd", "rll", "bpl", "dpl", "tsp", "xll", "wll",
        "olb", "ppi", "flt", "iec", "ds", "vxd", "386", "api", "lex", "spl", "cmd_", "msstyles",
        "mllr", "so", "vdm", "rs",
    ],
);
pub const EVTX: Format = f("Windows event log", "application/x-evtx", None, &["evtx"]);
pub const LNK: Format = f(
    "Windows shortcut",
    "application/x-ms-shortcut",
    None,
    &["lnk"],
);
pub const PST: Format = f(
    "Outlook data file",
    "application/vnd.ms-outlook",
    None,
    &["pst", "ost"],
);
/// OneNote section and notebook table of contents (MS-ONESTORE revision store, ADR 0092).
pub const ONENOTE: Format = f("OneNote section", "application/onenote", None, &["one"]);
pub const ONENOTE_TOC: Format = f(
    "OneNote table of contents",
    "application/onenote",
    None,
    &["onetoc2"],
);
pub const SQLITE: Format = quiet(f(
    "SQLite",
    "application/vnd.sqlite3",
    None,
    &["sqlite", "sqlite3", "db", "sqlitedb", "db3"],
));
pub const BPLIST: Format = quiet(f(
    "Binary plist",
    "application/x-bplist",
    None,
    &["plist", "bplist"],
));

/// All formats of the table (the ISO-BMFF variants individually).
pub const FORMATS: &[Format] = &[
    JPEG,
    PNG,
    GIF,
    WEBP,
    BMP,
    TIFF,
    ICO,
    KTX,
    KTX2,
    APPLE_TEXTURE,
    PSD,
    MP4,
    QUICKTIME,
    MP4_AUDIO,
    HEIC,
    AVI,
    EBML,
    WAV,
    OGG,
    ID3,
    MP3,
    FLAC,
    AMR,
    CAF,
    AIFF,
    PDF,
    RTF,
    ZIP,
    OLE2,
    SEVEN_Z,
    RAR,
    GZIP,
    BZIP2,
    XZ,
    PE,
    EVTX,
    LNK,
    PST,
    ONENOTE,
    ONENOTE_TOC,
    SQLITE,
    BPLIST,
];

/// Format from the start of the file (up to [`HEAD_BYTES`]; most formats need only 32 bytes).
pub fn identify(head: &[u8]) -> Option<Format> {
    let starts = |m: &[u8]| head.starts_with(m);
    let at = |off: usize, m: &[u8]| head.get(off..off + m.len()) == Some(m);
    let found = if starts(b"\xFF\xD8\xFF") {
        JPEG
    } else if starts(b"\x89PNG\r\n\x1a\n") {
        PNG
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        GIF
    } else if starts(b"RIFF") && at(8, b"WEBP") {
        WEBP
    } else if starts(b"RIFF") && at(8, b"WAVE") {
        WAV
    } else if starts(b"RIFF") && at(8, b"AVI ") {
        AVI
    } else if starts(b"II*\0") || starts(b"MM\0*") {
        TIFF
    } else if at(4, b"ftyp") {
        iso_bmff(head)
    } else if ico(head) {
        ICO
    } else if starts(b"OggS\0") {
        OGG
    } else if starts(b"ID3") {
        if head.get(3).is_some_and(|v| (2..=4).contains(v)) {
            ID3
        } else {
            MP3
        }
    } else if starts(b"#!AMR") {
        AMR
    } else if starts(b"caff\x00\x01") {
        CAF
    } else if starts(b"FORM") && (at(8, b"AIFF") || at(8, b"AIFC")) {
        AIFF
    } else if starts(b"\xABKTX 11\xBB\r\n\x1a\n") {
        KTX
    } else if starts(b"\xABKTX 20\xBB\r\n\x1a\n") {
        KTX2
    } else if starts(b"AAPL\r\n\x1a\n") {
        APPLE_TEXTURE
    } else if starts(b"\x1A\x45\xDF\xA3") {
        EBML
    } else if starts(b"SQLite format 3\0") {
        SQLITE
    } else if starts(b"bplist00") {
        BPLIST
    } else if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") || starts(b"PK\x07\x08") {
        ZIP
    } else if starts(b"7z\xBC\xAF\x27\x1C") {
        SEVEN_Z
    } else if starts(b"Rar!\x1A\x07") {
        RAR
    } else if starts(b"\x1F\x8B\x08") {
        GZIP
    } else if starts(b"BZh") && head.get(3).is_some_and(|c| (b'1'..=b'9').contains(c)) {
        BZIP2
    } else if starts(b"\xFD7zXZ\0") {
        XZ
    } else if starts(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        OLE2
    } else if starts(b"{\\rtf") {
        RTF
    } else if starts(b"MZ") && pe_header(head) {
        PE
    } else if starts(b"fLaC") {
        FLAC
    } else if starts(b"ElfFile\0") {
        EVTX
    } else if starts(b"\x4C\0\0\0\x01\x14\x02\0\0\0\0\0\xC0\0\0\0\0\0\0\x46") {
        LNK
    } else if starts(b"!BDN") {
        PST
    } else if starts(&ONENOTE_GUID) {
        ONENOTE
    } else if starts(&ONENOTE_TOC_GUID) {
        ONENOTE_TOC
    } else if starts(b"8BPS") {
        PSD
    } else if head.len() >= 5
        && head[..head.len().min(1024)]
            .windows(5)
            .any(|w| w == b"%PDF-")
    {
        // According to the specification the header may be within the first 1024 bytes.
        PDF
    } else if starts(b"BM") && head.len() > 14 {
        BMP
    } else if mpeg_audio_frames(head) {
        MP3
    } else {
        return None;
    };
    Some(found)
}

/// `guidFileType` of a OneNote section, `{7B5C52E4-D88C-4DA7-AEB1-5378D02996D3}` as stored.
const ONENOTE_GUID: [u8; 16] = [
    0xE4, 0x52, 0x5C, 0x7B, 0x8C, 0xD8, 0xA7, 0x4D, 0xAE, 0xB1, 0x53, 0x78, 0xD0, 0x29, 0x96, 0xD3,
];
/// `guidFileType` of a table of contents, `{43FF2FA1-EFD9-4C76-9EE2-10EA5722765F}`.
const ONENOTE_TOC_GUID: [u8; 16] = [
    0xA1, 0x2F, 0xFF, 0x43, 0xD9, 0xEF, 0x76, 0x4C, 0x9E, 0xE2, 0x10, 0xEA, 0x57, 0x22, 0x76, 0x5F,
];

/// Format with an unambiguous signature (without weak hits) – the "detected type" of a finding.
pub fn identify_strong(head: &[u8]) -> Option<Format> {
    identify(head).filter(|f| !f.weak)
}

/// ISO-BMFF by major brand and compatible brands.
fn iso_bmff(head: &[u8]) -> Format {
    let Some(brand) = head.get(8..12) else {
        return MP4;
    };
    if brand.starts_with(b"hei") || brand == b"mif1" || brand == b"heix" {
        HEIC
    } else if audio_brand(brand) || ftyp_compatible(head).any(audio_brand) {
        // Audio MP4 (iTunes brands, also only as a compatible brand): no video, no preview image
        MP4_AUDIO
    } else if brand == b"qt  " {
        QUICKTIME
    } else {
        MP4
    }
}

/// Brands of an audio MP4 (`.m4a`, audiobook, protected, Flash audio).
fn audio_brand(b: &[u8]) -> bool {
    matches!(b, b"M4A " | b"M4B " | b"M4P " | b"F4A " | b"F4B ")
}

/// Compatible brands of the `ftyp` box (from byte 16 to the end of the box or of the data).
fn ftyp_compatible(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let size = data
        .get(0..4)
        .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let end = size.min(data.len()).min(256);
    data.get(16..end.max(16))
        .unwrap_or(&[])
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| c.as_slice())
}

/// ICO: `00 00 01 00`, count > 0 and a plausible first directory entry (reserved 0,
/// planes 0/1, colour depth 0/1/4/8/16/24/32, data behind the directory). Without this check
/// every file with four matching bytes would be an icon.
fn ico(h: &[u8]) -> bool {
    if !h.starts_with(&[0, 0, 1, 0]) || h.len() < 22 {
        return false;
    }
    let u16_at = |o: usize| u16::from_le_bytes([h[o], h[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
    let count = u16_at(4);
    count > 0
        && h[9] == 0
        && u16_at(10) <= 1
        && matches!(u16_at(12), 0 | 1 | 4 | 8 | 16 | 24 | 32)
        && u32_at(14) > 0
        && u32_at(18) >= 6 + 16 * u32::from(count)
}

/// MZ header with a reference to a PE header (`e_lfanew`): `PE\0\0` there if the location is in
/// the beginning read, otherwise only a plausible reference (< 64 KiB). Pure DOS programs and
/// text starting with "MZ" do not count.
fn pe_header(head: &[u8]) -> bool {
    let Some(b) = head.get(0x3C..0x40) else {
        return false;
    };
    let lfanew = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    if !(0x40..0x1_0000).contains(&lfanew) {
        return false;
    }
    match head.get(lfanew..lfanew + 4) {
        Some(p) => p == b"PE\0\0",
        None => head.len() <= lfanew,
    }
}

/// Length of an MPEG audio frame (layer II/III) with the header at `h[0..4]`; `None` if the header
/// is invalid. Layer I does not count: `FF FE`/`FF FF` (UTF-16 BOM, padding bytes) would otherwise be MP3.
fn mpeg_frame_len(h: &[u8]) -> Option<usize> {
    let (&b0, &b1, &b2) = (h.first()?, h.get(1)?, h.get(2)?);
    if b0 != 0xFF || b1 & 0xE0 != 0xE0 {
        return None;
    }
    let version = (b1 >> 3) & 3; // 0 = 2.5, 1 = reserved, 2 = MPEG-2, 3 = MPEG-1
    let layer = (b1 >> 1) & 3; // 1 = III, 2 = II, 3 = I, 0 = reserved
    let bitrate = usize::from(b2 >> 4);
    let rate = usize::from((b2 >> 2) & 3);
    if version == 1 || !(layer == 1 || layer == 2) || bitrate == 0 || bitrate == 15 || rate == 3 {
        return None;
    }
    const V1_L2: [usize; 15] = [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ];
    const V1_L3: [usize; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let kbps = match (version, layer) {
        (3, 2) => V1_L2[bitrate],
        (3, _) => V1_L3[bitrate],
        _ => V2[bitrate],
    };
    let hz = [44_100, 48_000, 32_000][rate]
        >> match version {
            3 => 0,
            2 => 1,
            _ => 2,
        };
    let factor = if layer == 1 && version != 3 { 72 } else { 144 };
    Some(factor * kbps * 1000 / hz + usize::from((b2 >> 1) & 1))
}

/// MPEG audio without an ID3 header: valid frame header at the start and, as far as `data` reaches, the next
/// frame right behind it (same version and layer).
fn mpeg_audio_frames(data: &[u8]) -> bool {
    let Some(len) = mpeg_frame_len(data) else {
        return false;
    };
    match data.get(len..len + 4) {
        Some(next) => mpeg_frame_len(next).is_some() && next[1] & 0x1E == data[1] & 0x1E,
        // Too little data for the second frame: only if nothing speaks against it either.
        None => data.len() >= 4,
    }
}

/// Office document, detected from the content of a ZIP or OLE2 container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Office {
    Word,
    Excel,
    PowerPoint,
    OdfText,
    OdfSpreadsheet,
    OdfPresentation,
    /// Outlook message (OLE2): not an Office document with a preview.
    OutlookMessage,
    /// Container is recognised, but not an Office document (EPUB, APK, MSI …).
    Other,
}

impl Office {
    /// MIME type and kind; `None` for non-documents.
    pub fn mime(self, ole: bool) -> Option<&'static str> {
        Some(match (self, ole) {
            (Office::Word, false) => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            (Office::Excel, false) => {
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            }
            (Office::PowerPoint, false) => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            (Office::Word, true) => "application/msword",
            (Office::Excel, true) => "application/vnd.ms-excel",
            (Office::PowerPoint, true) => "application/vnd.ms-powerpoint",
            (Office::OdfText, _) => "application/vnd.oasis.opendocument.text",
            (Office::OdfSpreadsheet, _) => "application/vnd.oasis.opendocument.spreadsheet",
            (Office::OdfPresentation, _) => "application/vnd.oasis.opendocument.presentation",
            (Office::OutlookMessage | Office::Other, _) => return None,
        })
    }
}

/// Document type from the content of a ZIP (OOXML, OpenDocument) or OLE2 container (Word, Excel,
/// PowerPoint, Outlook). `None` if the start of the file is not enough – then the
/// extension decides.
pub fn office(head: &[u8]) -> Option<Office> {
    if head.starts_with(b"PK\x03\x04") {
        zip_office(head)
    } else if head.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        ole_office(head)
    } else {
        None
    }
}

/// ZIP: OpenDocument/EPUB name their type in the first entry `mimetype`; OOXML is recognised by the
/// names of the local entries (`word/`, `xl/`, `ppt/`), which are usually in the first KiB.
fn zip_office(head: &[u8]) -> Option<Office> {
    if head.get(30..38) == Some(b"mimetype") {
        let rest = &head[38..head.len().min(38 + 80)];
        for (m, o) in [
            (
                &b"application/vnd.oasis.opendocument.text"[..],
                Office::OdfText,
            ),
            (
                b"application/vnd.oasis.opendocument.spreadsheet",
                Office::OdfSpreadsheet,
            ),
            (
                b"application/vnd.oasis.opendocument.presentation",
                Office::OdfPresentation,
            ),
        ] {
            if rest.starts_with(m) {
                return Some(o);
            }
        }
        return Some(Office::Other);
    }
    let mut p = 0;
    while let Some(i) = head[p..].windows(4).position(|w| w == b"PK\x03\x04") {
        let at = p + i;
        p = at + 4;
        let Some(len) = head.get(at + 26..at + 28) else {
            break;
        };
        let len = usize::from(u16::from_le_bytes([len[0], len[1]]));
        let Some(name) = head.get(at + 30..at + 30 + len) else {
            break;
        };
        if name.starts_with(b"word/") {
            return Some(Office::Word);
        }
        if name.starts_with(b"xl/") {
            return Some(Office::Excel);
        }
        if name.starts_with(b"ppt/") {
            return Some(Office::PowerPoint);
        }
    }
    None
}

/// OLE2: names of the directory entries (UTF-16LE). The directory is often further back; if it
/// is not in the start of the file, there is no verdict.
fn ole_office(head: &[u8]) -> Option<Office> {
    let has = |name: &str| {
        let needle: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        head.windows(needle.len()).any(|w| w == needle.as_slice())
    };
    if has("__substg1.0_") || has("__properties_version1.0") {
        Some(Office::OutlookMessage)
    } else if has("WordDocument") {
        Some(Office::Word)
    } else if has("Workbook") || has("Book\0") {
        Some(Office::Excel)
    } else if has("PowerPoint Document") {
        Some(Office::PowerPoint)
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn table_is_consistent() {
        for f in FORMATS {
            assert!(!f.extensions.is_empty(), "{}", f.label);
            assert!(
                f.extensions.iter().all(|e| *e == e.to_ascii_lowercase()),
                "{}",
                f.label
            );
            assert!(!(f.weak && f.mismatch), "{}", f.label);
            if let Some(k) = f.kind {
                assert!(crate::filetype::KINDS.contains(&k), "{}", f.label);
            }
        }
    }

    #[test]
    fn ftyp_variants_share_label() {
        let ftyp = |brand: &[u8]| {
            let mut v = 16u32.to_be_bytes().to_vec();
            v.extend(b"ftyp");
            v.extend(brand);
            v.extend([0; 4]);
            v
        };
        assert_eq!(identify(&ftyp(b"heic")), Some(HEIC));
        assert_eq!(identify(&ftyp(b"qt  ")), Some(QUICKTIME));
        assert_eq!(identify(&ftyp(b"isom")), Some(MP4));
        assert_eq!(identify(b"\0\0\0\x08ftyp"), Some(MP4));
        assert_eq!(HEIC.label, MP4.label);
    }

    #[test]
    fn onenote_by_file_type_guid() {
        let mut one = ONENOTE_GUID.to_vec();
        one.resize(64, 0);
        assert_eq!(identify_strong(&one), Some(ONENOTE));
        let mut toc = ONENOTE_TOC_GUID.to_vec();
        toc.resize(64, 0);
        assert_eq!(identify_strong(&toc), Some(ONENOTE_TOC));
        assert_eq!(identify(&ONENOTE_GUID[..15]), None);
    }

    #[test]
    fn weak_signatures() {
        let mut bmp = b"BM".to_vec();
        bmp.resize(20, 0);
        assert_eq!(identify(&bmp), Some(BMP));
        assert_eq!(identify_strong(&bmp), None);
        assert_eq!(identify(b"ID3\x09"), Some(MP3));
        assert_eq!(identify(b"ID3\x03\0"), Some(ID3));
    }

    #[test]
    fn ico_needs_valid_directory() {
        let mut ico = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
        ico.extend(1128u32.to_le_bytes());
        ico.extend(22u32.to_le_bytes());
        assert_eq!(identify(&ico), Some(ICO));
        let mut bad = ico.clone();
        bad[12] = 7;
        assert_eq!(identify(&bad), None);
        assert_eq!(identify(&[0, 0, 1, 0, 0, 0]), None);
    }

    #[test]
    fn zip_stored_pdf_is_zip() {
        let mut z = b"PK\x03\x04".to_vec();
        z.resize(40, 0);
        z.extend(b"%PDF-1.4");
        assert_eq!(identify(&z), Some(ZIP));
    }

    fn zip_entries(names: &[&str]) -> Vec<u8> {
        let mut z = Vec::new();
        for n in names {
            let mut h = b"PK\x03\x04".to_vec();
            h.resize(26, 0);
            h.extend((n.len() as u16).to_le_bytes());
            h.extend([0, 0]);
            h.extend(n.as_bytes());
            h.extend([0x55; 40]); // compressed data
            z.extend(h);
        }
        z
    }

    #[test]
    fn ooxml_from_content() {
        let docx = zip_entries(&["[Content_Types].xml", "_rels/.rels", "word/document.xml"]);
        assert_eq!(office(&docx), Some(Office::Word));
        let xlsx = zip_entries(&["[Content_Types].xml", "xl/workbook.xml"]);
        assert_eq!(office(&xlsx), Some(Office::Excel));
        let pptx = zip_entries(&["[Content_Types].xml", "ppt/presentation.xml"]);
        assert_eq!(office(&pptx), Some(Office::PowerPoint));
        assert_eq!(office(&zip_entries(&["a.txt", "b/c.jpg"])), None);
        // Name longer than the beginning read: no panic.
        let mut cut = zip_entries(&["word/document.xml"]);
        cut.truncate(35);
        assert_eq!(office(&cut), None);
    }

    #[test]
    fn ole_from_directory_names() {
        let ole = |name: &str| {
            let mut v = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1".to_vec();
            v.resize(512, 0);
            v.extend("Root Entry".encode_utf16().flat_map(u16::to_le_bytes));
            v.resize(640, 0);
            v.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
            v.resize(768, 0);
            v
        };
        assert_eq!(office(&ole("WordDocument")), Some(Office::Word));
        assert_eq!(office(&ole("Workbook")), Some(Office::Excel));
        assert_eq!(
            office(&ole("PowerPoint Document")),
            Some(Office::PowerPoint)
        );
        assert_eq!(
            office(&ole("__substg1.0_0037001F")),
            Some(Office::OutlookMessage)
        );
        assert_eq!(office(&ole("Catalog")), None);
    }
}
