//! file extractor: one artifact per matched file, metadata only (media, logs, timestamps).
//! Fields: path, name, extension, size, mtime, ctime, atime, btime (with milliseconds where the
//! file system keeps them), fn_mtime, fn_ctime, fn_atime, fn_btime (NTFS `$FILE_NAME` times),
//! inode, sha256, md5, mime, preview_kind, content; plus (ADR 0037) attributes, hidden, system, stream (alternate data
//! Stream), extension_mismatch, detected_type, detected_mime, claimed_type, expected_extensions.
//!
//! With `source.types` it yields only files of these kinds (recognised by content,
//! [`flown6_case::filetype`]); `content` as `media_ref` turns them into media with a thumbnail.
//! The pseudo kind `extension_mismatch` selects files whose extension does not match the content
//! ([`flown6_case::signature::mismatch`]), `hidden_data` hidden data: attribute "hidden",
//! alternate data streams, the slack of MFT entries (`[deleted]/mft-slack/…`) and, on
//! file systems without Windows attributes, names starting with a dot (`.bash_history`), plus the
//! fields `hidden_reason` and `strings` (readable strings, only for MFT slack).
//! `renamed_executable` (ADR 0054) selects Windows programs (`.exe/.scr/.com`) whose name does not match the
//! original name from the version resource ([`crate::pe`]), plus the fields
//! `pe_original_filename`, `pe_internal_name`, `pe_description`, `pe_company`, `pe_product`,
//! `pe_version` (computed only with this pseudo kind).
//! Pictures also carry their capture data ([`crate::exif`]): `exif_taken` (UTC, only with a
//! stated offset), `exif_taken_time` (ISO, with the offset when stated, else local time without
//! zone), `exif_taken_local`, `exif_offset`, `camera_make`, `camera_model`, `lens`,
//! `software`, `exposure`, `f_number`, `iso`, `focal_length_mm`, `flash`, `width`, `height`,
//! `latitude`, `longitude`, `altitude_m`, `gps_accuracy_m`; pictures and videos `origin`
//! (camera, screenshot, received, download — read from the folder, see [`origin`]).

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct FileExtractor;

impl Extractor for FileExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let e = ctx.entry;
        let mut head = vec![0u8; flown6_case::filetype::HEAD_BYTES];
        let n = read_up_to(file, &mut head)?;
        head.truncate(n);
        let name = e.path.rsplit('/').next().unwrap_or(&e.path).to_string();
        let ft = flown6_case::filetype::detect(&head, &name);
        let mm = mismatch(e, &head, &name);
        let reason = hidden_reason(e);
        // Read the version resource only if a description looks for renamed programs.
        let pe = if spec.types.iter().any(|t| t == RENAMED_EXECUTABLE) {
            pe_info(file, e, &head, &name)
        } else {
            None
        };
        let renamed = pe.as_ref().is_some_and(|v| {
            v.original_filename
                .as_deref()
                .is_some_and(|o| crate::pe::renamed(&name, o, v.company_name.as_deref()))
        });
        let encryption =
            if spec.types.iter().any(|t| t == ENCRYPTED) && crate::encrypted::candidate(&head) {
                crate::encrypted::detect(&mut crate::bytes::SeekAt::new(file, e.size, PROBE_MAX))
            } else {
                None
            };
        if !type_selected(
            &spec.types,
            ft.map(|t| t.kind),
            mm.is_some(),
            reason.is_some(),
        ) && !(renamed && spec.types.iter().any(|t| t == RENAMED_EXECUTABLE))
            && !(encryption.is_some() && spec.types.iter().any(|t| t == ENCRYPTED))
        {
            return Ok(());
        }
        // Detected type: every unique signature of the shared table, including formats that do not
        // count for the extension check (SQLite, plist).
        let found = flown6_case::magic::identify_strong(&head);
        let ext = name.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase());
        let t = |v: Option<i64>| v.map_or(Value::Null, Value::Int);
        let mut m = IndexMap::new();
        m.insert("path".into(), Value::Text(e.path.clone()));
        m.insert("name".into(), Value::Text(name));
        m.insert("extension".into(), ext.map_or(Value::Null, Value::Text));
        m.insert(
            "size".into(),
            Value::Int(i64::try_from(e.size).unwrap_or(i64::MAX)),
        );
        // Size from the file system metadata when the content is lost (deleted NTFS file whose
        // clusters were reused: `size` is 0).
        m.insert(
            "recorded_size".into(),
            e.recorded_size.map_or(Value::Null, |s| {
                Value::Int(i64::try_from(s).unwrap_or(i64::MAX))
            }),
        );
        // File-system times: Unix seconds; with sub-second precision (schema 12) the exact
        // point in time, so `format: unix_s` keeps the milliseconds.
        for (name, i) in [
            ("mtime", flown6_image::T_M),
            ("ctime", flown6_image::T_C),
            ("atime", flown6_image::T_A),
            ("btime", flown6_image::T_B),
        ] {
            m.insert(name.into(), fs_time(e, i));
        }
        // NTFS `$FILE_NAME` times next to the `$STANDARD_INFORMATION` times (timestomping).
        for (name, i) in [
            ("fn_mtime", flown6_image::T_M),
            ("fn_ctime", flown6_image::T_C),
            ("fn_atime", flown6_image::T_A),
            ("fn_btime", flown6_image::T_B),
        ] {
            m.insert(
                name.into(),
                e.fn_time(i)
                    .map_or(Value::Null, |ms| Value::Date(i128::from(ms) * 1_000_000)),
            );
        }
        m.insert(
            "inode".into(),
            e.inode.clone().map_or(Value::Null, Value::Text),
        );
        // sha256/md5 are set by the runner from source_files (hashed once).
        m.insert("sha256".into(), Value::Null);
        m.insert("md5".into(), Value::Null);
        m.insert(
            "mime".into(),
            ft.map(|t| t.mime)
                .or_else(|| flown6_case::thumb::sniff_mime(&head))
                .map_or(Value::Null, |s| Value::Text(s.to_string())),
        );
        m.insert(
            "preview_kind".into(),
            ft.map_or(Value::Null, |t| Value::Text(t.kind.to_string())),
        );
        m.insert("content".into(), Value::Text(e.path.clone()));
        let attrs = e.attributes;
        m.insert(
            "attributes".into(),
            attrs.map_or(Value::Null, |a| {
                Value::Text(flown6_image::attribute_names(a).join(", "))
            }),
        );
        m.insert(
            "hidden".into(),
            attrs.map_or(Value::Null, |a| Value::Bool(a & 0x2 != 0)),
        );
        m.insert(
            "system".into(),
            attrs.map_or(Value::Null, |a| Value::Bool(a & 0x4 != 0)),
        );
        m.insert(
            "stream".into(),
            e.stream.clone().map_or(Value::Null, Value::Text),
        );
        m.insert(
            "hidden_reason".into(),
            reason.map_or(Value::Null, |r| Value::Text(r.to_string())),
        );
        let strings = if e.deleted.as_deref() == Some(MFT_SLACK) {
            let mut all = head.clone();
            let mut rest = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(&mut *file, 1 << 16), &mut rest)?;
            all.extend_from_slice(&rest);
            Value::Text(readable_strings(&all, 6).join("\n"))
        } else {
            Value::Null
        };
        m.insert("strings".into(), strings);
        m.insert("extension_mismatch".into(), Value::Bool(mm.is_some()));
        let text = |s: Option<&'static str>| s.map_or(Value::Null, |s| Value::Text(s.to_string()));
        m.insert(
            "detected_type".into(),
            text(found.map(|f| f.label).or(mm.map(|_| "unknown"))),
        );
        m.insert("detected_mime".into(), text(found.map(|f| f.mime)));
        m.insert(
            "claimed_type".into(),
            text(mm.and_then(|x| x.claimed).map(|c| c.label)),
        );
        m.insert(
            "expected_extensions".into(),
            found.map_or(Value::Null, |f| Value::Text(f.extensions.join(", "))),
        );
        let pv = |f: fn(&crate::pe::VersionInfo) -> &Option<String>| {
            pe.as_ref()
                .and_then(|v| f(v).clone())
                .map_or(Value::Null, Value::Text)
        };
        m.insert(
            "encryption".into(),
            encryption.map_or(Value::Null, |s| Value::Text(s.to_string())),
        );
        // Capture data of pictures (EXIF) and where a medium comes from, by its folder.
        let kind = ft.map(|t| t.kind);
        let exif = if kind == Some("image") {
            use std::io::{Read, SeekFrom};
            let mut buf = Vec::new();
            if file.seek(SeekFrom::Start(0)).is_ok() {
                let _ = (&mut *file).take(EXIF_BYTES).read_to_end(&mut buf);
            }
            crate::exif::read(&buf)
        } else {
            None
        };
        let x = exif.as_ref();
        let ts = |v: Option<&String>| v.map_or(Value::Null, |s| Value::Text(s.clone()));
        let fl = |v: Option<f64>| v.map_or(Value::Null, Value::Float);
        m.insert(
            "origin".into(),
            if matches!(kind, Some("image" | "video")) {
                text(origin(&e.path))
            } else {
                Value::Null
            },
        );
        m.insert("exif_taken".into(), t(x.and_then(|x| x.taken_utc)));
        m.insert(
            "exif_taken_local".into(),
            ts(x.and_then(|x| x.taken_local.as_ref())),
        );
        m.insert("exif_offset".into(), ts(x.and_then(|x| x.offset.as_ref())));
        m.insert(
            "exif_taken_time".into(),
            ts(x.and_then(|x| x.taken_iso.as_ref())),
        );
        m.insert("camera_make".into(), ts(x.and_then(|x| x.make.as_ref())));
        m.insert("camera_model".into(), ts(x.and_then(|x| x.model.as_ref())));
        m.insert("lens".into(), ts(x.and_then(|x| x.lens.as_ref())));
        m.insert("software".into(), ts(x.and_then(|x| x.software.as_ref())));
        m.insert("exposure".into(), ts(x.and_then(|x| x.exposure.as_ref())));
        m.insert("f_number".into(), fl(x.and_then(|x| x.f_number)));
        m.insert("iso".into(), t(x.and_then(|x| x.iso)));
        m.insert(
            "focal_length_mm".into(),
            fl(x.and_then(|x| x.focal_length_mm)),
        );
        m.insert(
            "flash".into(),
            x.and_then(|x| x.flash_fired)
                .map_or(Value::Null, Value::Bool),
        );
        m.insert("width".into(), t(x.and_then(|x| x.width)));
        m.insert("height".into(), t(x.and_then(|x| x.height)));
        m.insert("latitude".into(), fl(x.and_then(|x| x.latitude)));
        m.insert("longitude".into(), fl(x.and_then(|x| x.longitude)));
        m.insert("altitude_m".into(), fl(x.and_then(|x| x.altitude_m)));
        m.insert(
            "gps_accuracy_m".into(),
            fl(x.and_then(|x| x.gps_accuracy_m)),
        );
        m.insert("pe_original_filename".into(), pv(|v| &v.original_filename));
        m.insert("pe_internal_name".into(), pv(|v| &v.internal_name));
        m.insert("pe_description".into(), pv(|v| &v.file_description));
        m.insert("pe_company".into(), pv(|v| &v.company_name));
        m.insert("pe_product".into(), pv(|v| &v.product_name));
        m.insert("pe_version".into(), pv(|v| &v.file_version));
        emit(Row {
            source_ref: format!("0:{}", e.size),
            node: Value::Map(m),
            key: None,
            index: None,
        })
    }
}

/// Does the file match `source.types`? Empty = all; `extension_mismatch` selects misnamed
/// files, the other entries the kind from [`flown6_case::filetype`].
pub(crate) fn type_selected(
    types: &[String],
    kind: Option<&str>,
    mismatch: bool,
    hidden: bool,
) -> bool {
    types.is_empty()
        || types.iter().any(|t| match t.as_str() {
            MISMATCH => mismatch,
            HIDDEN_DATA => hidden,
            t => kind == Some(t),
        })
}

/// Wrong extension? No verdict for reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`), whose content
/// reads as zeros because it lies elsewhere.
pub(crate) fn mismatch(
    e: &flown6_image::Entry,
    head: &[u8],
    name: &str,
) -> Option<flown6_case::signature::Mismatch> {
    // Reparse point without readable content (cloud placeholder, WIM-backed WOF): the
    // main stream reads as zeros. WOF files with data in the volume are decompressed
    // (ADR 0038) and checked normally.
    if e.attributes.is_some_and(|a| a & 0x400 != 0) && head.iter().all(|&b| b == 0) {
        return None;
    }
    flown6_case::signature::mismatch(head, name, e.size)
}

/// Pseudo kind in `source.types` for files with a wrong extension (ADR 0037).
pub(crate) const MISMATCH: &str = "extension_mismatch";
/// Pseudo kind in `source.types` for hidden data (ADR 0037).
pub(crate) const HIDDEN_DATA: &str = "hidden_data";
/// Pseudo kind in `source.types` for renamed Windows programs (ADR 0054).
pub(crate) const RENAMED_EXECUTABLE: &str = "renamed_executable";
/// Pseudo kind in `source.types` for password-protected files (ADR 0058).
pub(crate) const ENCRYPTED: &str = "encrypted";

/// Largest single read of the PE and encryption probes.
const PROBE_MAX: usize = 1 << 20;

/// Version resource of a Windows program (only `.exe/.scr/.com` with an `MZ` header).
fn pe_info(
    file: &mut dyn ReadSeek,
    e: &flown6_image::Entry,
    head: &[u8],
    name: &str,
) -> Option<crate::pe::VersionInfo> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    if !matches!(ext.as_str(), "exe" | "scr" | "com") || !head.starts_with(b"MZ") {
        return None;
    }
    crate::pe::version_info(&mut crate::bytes::SeekAt::new(file, e.size, PROBE_MAX))
}
/// State of the entries with the slack of MFT entries (`flown6_image` NTFS reader).
const MFT_SLACK: &str = "mft-slack";

/// Why an entry counts as hidden data; `None` for ordinary files.
pub(crate) fn hidden_reason(e: &flown6_image::Entry) -> Option<&'static str> {
    if e.deleted.as_deref() == Some(MFT_SLACK) {
        Some("mft_slack")
    } else if ntfs_metafile(&e.path) {
        // `$MFT`, `$Secure:$SDS` … are hidden and system, but file system management.
        None
    } else if e.stream.as_deref() == Some("WofCompressedData") {
        // Content of WOF-compressed files (CompactOS), not a hidden stream.
        None
    } else if e.stream.is_some() {
        Some("alternate_data_stream")
    } else if e.attributes.is_some_and(|a| a & 0x2 != 0) {
        Some("hidden_attribute")
    } else if e.attributes.is_none()
        && e.deleted.is_none()
        && e.path
            .rsplit('/')
            .next()
            .is_some_and(|n| n.starts_with('.') && n.len() > 1)
    {
        // Unix convention: name starting with a dot (only the name itself, otherwise every file
        // under `.git/` would count). Only without Windows attributes; otherwise on NTFS/FAT the attribute decides.
        Some("dot_name")
    } else {
        None
    }
}

/// NTFS metadata file (`$MFT`, `$Extend/…`) at the root of the file system, also behind a
/// partition prefix (`p2/$MFT`) and as a named stream (`$Secure:$SDS`).
fn ntfs_metafile(path: &str) -> bool {
    const META: &[&str] = &[
        "$MFT", "$MFTMirr", "$LogFile", "$Volume", "$AttrDef", "$Bitmap", "$Boot", "$BadClus",
        "$Secure", "$UpCase", "$Quota", "$Extend",
    ];
    path.split('/')
        .take(2)
        .any(|seg| META.contains(&seg.split(':').next().unwrap_or(seg)))
}

/// Readable strings (printable ASCII, as 8-bit text or UTF-16LE) of at least `min` characters, in
/// the order of their occurrence, without repetitions.
fn readable_strings(b: &[u8], min: usize) -> Vec<String> {
    let printable = |c: u8| (0x20..0x7f).contains(&c) || c == b'\t';
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut push = |at: usize, s: String| {
        if s.trim().len() >= min {
            out.push((at, s));
        }
    };
    let mut cur = String::new();
    for (i, &c) in b.iter().enumerate() {
        if printable(c) {
            cur.push(c as char);
        } else if !cur.is_empty() {
            push(i - cur.len(), std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        push(b.len() - cur.len(), cur);
    }
    for start in 0..2 {
        let mut cur = String::new();
        let mut at = start;
        for (k, w) in b[start.min(b.len())..]
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
        {
            if w[1] == 0 && printable(w[0]) {
                if cur.is_empty() {
                    at = start + 2 * k;
                }
                cur.push(w[0] as char);
            } else if !cur.is_empty() {
                push(at, std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            push(at, cur);
        }
    }
    out.sort_by_key(|(at, _)| *at);
    let mut seen = std::collections::HashSet::new();
    out.into_iter()
        .map(|(_, s)| s)
        .filter(|s| seen.insert(s.clone()))
        .collect()
}

/// So many bytes from the start of a picture are searched for its capture data (EXIF stands
/// near the beginning; in HEIC files right after the item table).
const EXIF_BYTES: u64 = 256 * 1024;

/// Where a picture or video comes from, as far as its folder says so: the camera roll, the
/// screenshot folder, files received in a messenger, or downloads. None for every other folder
/// (app data, system, anything not named here) — the value is a reading of the path, not a fact
/// about the file.
pub(crate) fn origin(path: &str) -> Option<&'static str> {
    let p = format!("/{}", path.to_ascii_lowercase());
    let has = |parts: &[&str]| parts.iter().any(|s| p.contains(s));
    if has(&["/.thumbnails/", "/thumbnails/", "/cache/", "/caches/"]) {
        None
    } else if has(&["/screenshots/"]) {
        Some("screenshot")
    } else if has(&["/dcim/", "/camera roll/", "/pictures/camera/"]) {
        // Phones store screenshots as PNG in the camera roll; the camera itself writes no PNG.
        if p.ends_with(".png") {
            Some("screenshot")
        } else {
            Some("camera")
        }
    } else if has(&[
        "/whatsapp/media/",
        "/message/media/",
        "/sms/attachments/",
        "/telegram/",
        "/signal/attachments",
        "/messenger/",
    ]) {
        Some("received")
    } else if has(&["/download/", "/downloads/"]) {
        Some("download")
    } else {
        None
    }
}

fn read_up_to(r: &mut dyn ReadSeek, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        let n = std::io::Read::read(r, &mut buf[done..])?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

/// A file-system time of an entry as a field value: the exact point in time (with
/// milliseconds) where the file system keeps sub-second precision, Unix seconds otherwise,
/// `null` if absent.
fn fs_time(e: &flown6_image::Entry, i: usize) -> Value {
    match (e.time_ms(i), e.time(i)) {
        (Some(ms), _) => Value::Date(i128::from(ms) * 1_000_000),
        (None, Some(s)) => Value::Int(s),
        (None, None) => Value::Null,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use flown6_image::Entry;

    fn entry(path: &str, attrs: Option<u32>, stream: Option<&str>) -> Entry {
        let mut e = Entry::new(path, 10);
        e.attributes = attrs;
        e.stream = stream.map(str::to_string);
        e
    }

    #[test]
    fn hidden_reasons() {
        assert_eq!(
            hidden_reason(&entry("a.txt:Secrets.txt", Some(0x20), Some("Secrets.txt"))),
            Some("alternate_data_stream")
        );
        assert_eq!(
            hidden_reason(&entry("Users/x/desktop.ini", Some(0x26), None)),
            Some("hidden_attribute")
        );
        assert_eq!(
            hidden_reason(&entry("Users/x/a.txt", Some(0x20), None)),
            None
        );
        assert_eq!(
            hidden_reason(&entry("home/x/.bash_history", None, None)),
            Some("dot_name")
        );
        assert_eq!(
            hidden_reason(&entry("home/x/.git/config", None, None)),
            None
        );
        assert_eq!(
            hidden_reason(&entry(".bashrc", Some(0x20), None)),
            None,
            "NTFS: Attribut entscheidet"
        );
        assert_eq!(hidden_reason(&entry("$MFT", Some(0x6), None)), None);
        assert_eq!(
            hidden_reason(&entry(
                "Windows/x.dll:WofCompressedData",
                Some(0x620),
                Some("WofCompressedData")
            )),
            None
        );
        assert_eq!(
            hidden_reason(&entry("p2/$Secure:$SDS", Some(0x6), Some("$SDS"))),
            None
        );
        let mut slack = Entry::deleted("mft-slack", "a.txt.mft-slack", 40);
        slack.inode = Some("171".into());
        assert_eq!(hidden_reason(&slack), Some("mft_slack"));
    }

    #[test]
    fn strings_ascii_and_utf16() {
        let mut b = b"\0\0ab\0Hello World\0\0".to_vec();
        for c in "Notes for later".encode_utf16() {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&[0xFF, 0xFF]);
        assert_eq!(readable_strings(&b, 6), ["Hello World", "Notes for later"]);
    }

    #[test]
    fn selection() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(type_selected(&[], None, false, false));
        assert!(type_selected(&t(&["image"]), Some("image"), false, false));
        assert!(!type_selected(&t(&["image"]), None, true, true));
        assert!(type_selected(&t(&[MISMATCH]), None, true, false));
        assert!(type_selected(&t(&[HIDDEN_DATA]), None, false, true));
        assert!(!type_selected(
            &t(&[HIDDEN_DATA]),
            Some("image"),
            true,
            false
        ));
    }
}
