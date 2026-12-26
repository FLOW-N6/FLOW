//! Re-verifying an existing image or logical container (decision IMG-5): `flowN6 image verify`
//! and the "Verify image" action of FLOW Acquire share this.
//!
//! - Block images (E01, AFF4, raw, …): re-hashed with [`crate::verify_image`] and compared with
//!   the acquisition report next to the image, the hashes stored inside the image and hashes
//!   given by the user — each source on its own, so a report and an image that disagree cannot
//!   pass because one fills in for the other. Damage (unreadable chunks read as zeros, chunks
//!   failing their stored checksum) fails verification as well.
//! - Logical containers (AFF4-L, ZIP; ADR 0061): every file re-hashed and compared with the hash
//!   list (`<name>.files.csv`, `$FLOW/files.csv` in a ZIP, `aff4:hash` inside an AFF4-L), with
//!   missing and extra files named, and the overall hash compared with the report
//!   ([`crate::logical::verify_logical_container`]).

use crate::hash::{Digests, HashSet};
use crate::job::Event;
use crate::logical::LogicalCheck;
use crate::{AcquireError, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Expected hashes given by the user (each overrides the report's value of that algorithm).
#[derive(Debug, Clone, Default)]
pub struct Given {
    pub md5: Option<String>,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
}

/// Result of [`verify_existing`].
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub image: String,
    /// `block` or `logical`.
    pub kind: String,
    /// Acquisition report used for the expected values, if any.
    pub report: Option<String>,
    /// Bytes read (block: image size; logical: file contents).
    pub size: u64,
    /// Computed hashes (logical: the overall hash as `sha256`).
    pub hashes: Digests,
    /// Expected hashes (report and/or given; empty `sha256` = none).
    pub expected: Digests,
    /// Hashes the acquiring tool stored inside a block image (E01/AFF4).
    pub stored: Option<StoredDigests>,
    /// What was compared, e.g. `MD5`, `SHA-256 (stored in the image)`, `hash list`.
    pub compared: Vec<String>,
    /// What did not match.
    pub mismatches: Vec<String>,
    /// Block images: unreadable bytes (read as zeros) or damaged structures reported.
    pub damaged: bool,
    pub bad_bytes: u64,
    pub damage: Vec<String>,
    /// Logical containers: per-file result.
    pub logical: Option<LogicalCheck>,
    /// Logical containers: overall hash compared with the expected one.
    pub overall_match: Option<bool>,
    /// Something was compared and everything matched, without damage.
    pub ok: bool,
}

/// Hashes stored inside the image (serialisable copy of `flown6_image::StoredHashes`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct StoredDigests {
    pub md5: Option<String>,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
}

/// The acquisition report next to an image: `<name>.acquire.json` without the image's
/// extension (E01, AFF4, `.raw`, `.001`, `.zip`), or with it for raw images with another
/// extension (`disk.bin.acquire.json`).
pub fn find_report(image: &Path) -> Option<PathBuf> {
    [image.with_extension(""), image.to_path_buf()]
        .into_iter()
        .map(|base| {
            let mut s = base.into_os_string();
            s.push(".acquire.json");
            PathBuf::from(s)
        })
        .find(|p| p.is_file())
}

/// Re-verifies `image` (see the module documentation). `report`: the acquisition report to
/// take the expected hashes from (`None`: looked up next to the image, see [`find_report`]).
/// An unreadable report or image is an error; a mismatch is an [`Outcome`] with `ok: false`.
pub fn verify_existing(
    image: &Path,
    report: Option<&Path>,
    given: &Given,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let report_path = report.map(Path::to_path_buf).or_else(|| find_report(image));
    let mut expected = Digests::default();
    // FLOW wrote this file as a raw image: read as raw, whatever its content looks like.
    let mut raw = false;
    if let Some(p) = &report_path {
        let bytes =
            std::fs::read(p).map_err(|e| AcquireError::Verify(format!("{}: {e}", p.display())))?;
        let r: crate::Report = serde_json::from_slice(&bytes)
            .map_err(|e| AcquireError::Verify(format!("{}: {e}", p.display())))?;
        raw = r.target.format == crate::Format::Raw.as_str()
            && r.target
                .files
                .iter()
                .any(|f| Path::new(f).file_name() == image.file_name());
        if let Some(h) = r.hashes {
            expected = h;
        }
    }
    if let Some(s) = &given.md5 {
        expected.md5 = Some(s.to_ascii_lowercase());
    }
    if let Some(s) = &given.sha1 {
        expected.sha1 = Some(s.to_ascii_lowercase());
    }
    if let Some(s) = &given.sha256 {
        expected.sha256 = s.to_ascii_lowercase();
    }
    let mut out = Outcome {
        image: image.display().to_string(),
        report: report_path.map(|p| p.display().to_string()),
        ..Outcome::default()
    };
    if !raw && let Ok(flown6_image::Container::Files(_)) = flown6_image::open_container(image) {
        let c = crate::logical::verify_logical_container(image, on, cancel)?;
        let overall = (!expected.sha256.is_empty())
            .then(|| expected.sha256.eq_ignore_ascii_case(&c.list_sha256));
        if c.list.is_some() {
            out.compared.push("hash list".into());
        }
        if c.stored_checked.is_some() {
            out.compared.push("hashes stored in the container".into());
        }
        if overall.is_some() {
            out.compared.push("overall hash".into());
        }
        if !c.ok() {
            out.mismatches.push("files".into());
        }
        if overall == Some(false) {
            out.mismatches.push("overall hash".into());
        }
        out.kind = "logical".into();
        out.size = c.bytes;
        out.hashes = Digests {
            md5: None,
            sha1: None,
            sha256: c.list_sha256.clone(),
        };
        out.expected = Digests {
            md5: None,
            sha1: None,
            sha256: expected.sha256,
        };
        out.overall_match = overall;
        out.ok = c.ok() && overall != Some(false) && !out.compared.is_empty();
        out.logical = Some(c);
        return Ok(out);
    }
    out.kind = "block".into();
    let stored = if raw {
        None
    } else {
        flown6_image::stored_hashes(image)
    };
    let mut bad = 0u64;
    let mut damage = Vec::new();
    let verify = if raw {
        crate::verify_raw_image
    } else {
        crate::verify_image
    };
    let (got, size) = verify(
        image,
        HashSet {
            md5: true,
            sha1: true,
        },
        &mut |e| {
            match &e {
                Event::Progress { bad_bytes, .. } => bad = bad.max(*bad_bytes),
                Event::Log { message } if message.starts_with("Image damaged") => {
                    damage.push(message.clone());
                }
                _ => {}
            }
            on(e)
        },
        cancel,
    )?;
    let st = stored.clone().unwrap_or_default();
    for (name, want, in_image, have) in [
        (
            "MD5",
            expected.md5.as_deref(),
            st.md5.as_deref(),
            got.md5.as_deref(),
        ),
        (
            "SHA-1",
            expected.sha1.as_deref(),
            st.sha1.as_deref(),
            got.sha1.as_deref(),
        ),
        (
            "SHA-256",
            (!expected.sha256.is_empty()).then_some(expected.sha256.as_str()),
            st.sha256.as_deref(),
            Some(got.sha256.as_str()),
        ),
    ] {
        let Some(h) = have else { continue };
        for (label, want) in [
            (name.to_string(), want),
            (format!("{name} (stored in the image)"), in_image),
        ] {
            if let Some(w) = want {
                if !w.eq_ignore_ascii_case(h) {
                    out.mismatches.push(label.clone());
                }
                out.compared.push(label);
            }
        }
    }
    out.damaged = bad > 0 || !damage.is_empty();
    out.bad_bytes = bad;
    out.damage = damage;
    out.size = size;
    out.hashes = got;
    out.expected = expected;
    out.stored = stored.map(|h| StoredDigests {
        md5: h.md5,
        sha1: h.sha1,
        sha256: h.sha256,
    });
    out.ok = out.mismatches.is_empty() && !out.damaged && !out.compared.is_empty();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A raw image whose content is itself an archive or an image is verified as raw.
    #[test]
    fn raw_image_of_archive_content() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q.bin");
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        z.start_file("a.txt", zip::write::SimpleFileOptions::default())
            .expect("zip");
        std::io::Write::write_all(&mut z, b"hello").expect("zip");
        std::fs::write(&src, z.finish().expect("zip").into_inner()).expect("w");
        let o = crate::Options::new(src, d.path().join("img"), crate::Format::Raw);
        let no = AtomicBool::new(false);
        let r = crate::acquire(&o, &mut |_| {}, &no).expect("acquire");
        assert_eq!(r.verification.ok, Some(true), "{:?}", r.verification);
        let image = PathBuf::from(&r.target.files[0]);
        let v = verify_existing(&image, None, &Given::default(), &mut |_| {}, &no).expect("v");
        assert!(v.ok && v.kind == "block", "{v:?}");
    }

    /// A raw image with its report: match; a wrong given hash: mismatch named; without any
    /// expected value: nothing compared, not ok.
    #[test]
    fn block_image_against_report_and_given_hashes() {
        let d = tempfile::tempdir().expect("tmp");
        let src = d.path().join("q.bin");
        std::fs::write(&src, vec![5u8; 70_000]).expect("w");
        let mut o = crate::Options::new(src, d.path().join("img"), crate::Format::Raw);
        o.hashes = HashSet {
            md5: true,
            sha1: false,
        };
        let r = crate::acquire(&o, &mut |_| {}, &AtomicBool::new(false)).expect("acquire");
        let image = PathBuf::from(&r.target.files[0]);
        let no = AtomicBool::new(false);
        let v = verify_existing(&image, None, &Given::default(), &mut |_| {}, &no).expect("v");
        assert!(v.ok && v.kind == "block" && v.report.is_some(), "{v:?}");
        assert!(v.compared.contains(&"SHA-256".to_string()), "{v:?}");
        let wrong = Given {
            sha256: Some("0".repeat(64)),
            ..Given::default()
        };
        let v = verify_existing(&image, None, &wrong, &mut |_| {}, &no).expect("v");
        assert!(!v.ok && v.mismatches == ["SHA-256"], "{v:?}");
        std::fs::remove_file(v.report.as_deref().expect("report")).expect("rm");
        let v = verify_existing(&image, None, &Given::default(), &mut |_| {}, &no).expect("v");
        assert!(
            !v.ok && v.compared.is_empty() && v.report.is_none(),
            "{v:?}"
        );
    }
}
