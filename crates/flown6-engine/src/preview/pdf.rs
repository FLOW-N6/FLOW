//! First page of a PDF as thumbnail, rendered by pdfium (ADR 0029).
//!
//! pdfium never runs inside Processing itself but in the helper program `flown6-pdfthumb`, which is
//! shipped with FLOW and loads the bundled pdfium library. It is looked up via
//! `FLOWN6_PDFTHUMB`, otherwise next to the running program, otherwise in the `PATH`. It only delivers
//! pixels; FLOW creates the JPEG itself ([`flown6_case::thumb::thumb_from_rgb`]). Its identifier
//! (version and hash of the library) is recorded in `meta.preview_tools`. If the helper or the library
//! is missing, there is no thumbnail for PDFs (notice in the run).
//!
//! Hardening (PDFs from evidence are not trustworthy): a separate process per file, no
//! input, hard time limit, bounded file size and output, fixed pixel limit; the
//! helper sets up no form environment (no JavaScript) and limits itself under
//! Unix (memory, CPU time, no writing of files). A crash or wrong
//! output only means: no thumbnail. The time limit depends on the machine load and is
//! therefore recorded as [`ThumbError::PdfTimeout`] in the run report.

use super::{ThumbError, run_bounded};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

pub const MIME: &str = "application/pdf";
/// Time limit for rendering a first page.
pub const PDF_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest PDF for which a thumbnail is attempted (the helper reads it into memory).
pub const MAX_PDF_BYTES: u64 = 256 << 20;
/// Longest edge of the rendered image; the thumbnail made from it is at most 256 pixels.
const EDGE: u32 = 512;
/// Header of the helper's output; followed by width, height (u32 LE) and RGB pixels.
const MAGIC: &[u8; 8] = b"FLOWPIX1";
const HEADER: usize = MAGIC.len() + 8;
const PROGRAM: &str = if cfg!(windows) {
    "flown6-pdfthumb.exe"
} else {
    "flown6-pdfthumb"
};

/// The helper with the pdfium library loaded: path and identifier, determined once per process.
pub struct PdfRenderer {
    bin: PathBuf,
    /// E.g. `pdfium 150.0.7890.0 sha256:0123456789abcdef`.
    pub version: String,
}

/// PDF rendering, if the helper and pdfium are present.
pub fn renderer() -> Option<&'static PdfRenderer> {
    static R: OnceLock<Option<PdfRenderer>> = OnceLock::new();
    R.get_or_init(|| PdfRenderer::probe(program())).as_ref()
}

/// `FLOWN6_PDFTHUMB`, otherwise the helper next to the running program, otherwise in the `PATH`.
/// Cargo test programs live in `deps/`, the helper one level above.
fn program() -> PathBuf {
    if let Some(p) = std::env::var_os("FLOWN6_PDFTHUMB") {
        return PathBuf::from(p);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let dir = exe.parent()?;
            let dir = if dir.ends_with("deps") || dir.ends_with("examples") {
                dir.parent()?
            } else {
                dir
            };
            Some(dir.join(PROGRAM))
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(PROGRAM))
}

impl PdfRenderer {
    /// Queries the identifier (`--version`); `None` if the program or pdfium is missing.
    fn probe(bin: PathBuf) -> Option<PdfRenderer> {
        let mut cmd = Command::new(&bin);
        cmd.arg("--version");
        let (status, out) = run_bounded(cmd, "pdfium", 1024, Duration::from_secs(20)).ok()??;
        let version = String::from_utf8(out)
            .ok()?
            .lines()
            .next()?
            .trim()
            .to_string();
        (status.success() && version.starts_with("pdfium ") && version.len() <= 200)
            .then_some(PdfRenderer { bin, version })
    }

    /// Thumbnail (JPEG) of the first page; `None` if it cannot be rendered.
    pub fn first_page(&self, input: &Path) -> Result<Option<Vec<u8>>, ThumbError> {
        self.first_page_within(input, PDF_TIMEOUT)
    }

    fn first_page_within(
        &self,
        input: &Path,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, ThumbError> {
        let mut cmd = Command::new(&self.bin);
        cmd.arg(input).arg(EDGE.to_string());
        let max_out = HEADER + (EDGE * EDGE * 3) as usize;
        let Some((status, out)) = run_bounded(cmd, "pdfium", max_out, timeout)? else {
            return Err(ThumbError::PdfTimeout);
        };
        if !status.success() {
            return Ok(None);
        }
        Ok(parse_pixels(&out)
            .and_then(|(w, h, rgb)| flown6_case::thumb::thumb_from_rgb(w, h, rgb.to_vec())))
    }
}

/// Checks the helper's output: header, dimensions within the edge, matching length.
fn parse_pixels(out: &[u8]) -> Option<(u32, u32, &[u8])> {
    let rest = out.strip_prefix(MAGIC.as_slice())?;
    let w = u32::from_le_bytes(rest.get(0..4)?.try_into().ok()?);
    let h = u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?);
    let rgb = rest.get(8..)?;
    ((1..=EDGE).contains(&w) && (1..=EDGE).contains(&h) && rgb.len() == (w * h * 3) as usize)
        .then_some((w, h, rgb))
}

/// Thumbnail of the first page of a PDF available as bytes (blob, decrypted attachment).
/// `None` if there is none – also on time limit.
pub fn thumbnail_of_bytes(data: &[u8]) -> Option<Vec<u8>> {
    let r = renderer()?;
    if data.len() as u64 > MAX_PDF_BYTES {
        return None;
    }
    let dir = tempfile::tempdir().ok()?;
    let tmp = dir.path().join("input");
    std::fs::write(&tmp, data).ok()?;
    r.first_page(&tmp).ok().flatten()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Single-page PDF, 200 × 100 points, left half black; no font.
    pub(crate) fn minimal_pdf() -> Vec<u8> {
        let content = "0 0 100 100 re f\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_string(),
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            ),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        let n = objects.len() + 1;
        out.extend_from_slice(format!("xref\n0 {n}\n0000000000 65535 f \n").as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {n} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }

    #[test]
    fn output_of_the_helper_is_checked() {
        let mut ok = MAGIC.to_vec();
        ok.extend_from_slice(&2u32.to_le_bytes());
        ok.extend_from_slice(&1u32.to_le_bytes());
        ok.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(parse_pixels(&ok), Some((2, 1, &[1u8, 2, 3, 4, 5, 6][..])));
        assert_eq!(parse_pixels(&ok[..ok.len() - 1]), None, "too short");
        let mut long = ok.clone();
        long.push(0);
        assert_eq!(parse_pixels(&long), None, "too long");
        let mut big = MAGIC.to_vec();
        big.extend_from_slice(&(EDGE + 1).to_le_bytes());
        big.extend_from_slice(&1u32.to_le_bytes());
        big.extend(std::iter::repeat_n(0u8, (EDGE as usize + 1) * 3));
        assert_eq!(parse_pixels(&big), None, "over the edge");
        assert_eq!(parse_pixels(b"\x89PNG"), None);
        assert_eq!(parse_pixels(b""), None);
    }

    #[test]
    fn missing_helper_means_no_renderer() {
        let dir = tempfile::tempdir().expect("tmp");
        assert!(PdfRenderer::probe(dir.path().join("fehlt")).is_none());
    }

    /// A substitute helper (shell) with the output format of the real one: call, identifier,
    /// conversion to a JPEG, time limit and error cases – without pdfium.
    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join(name);
        std::fs::write(&bin, format!("#!/bin/sh\n{body}\n")).expect("script");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        bin
    }

    #[cfg(unix)]
    #[test]
    fn stand_in_helper_yields_a_deterministic_jpeg() {
        let dir = tempfile::tempdir().expect("tmp");
        // 2 × 2 pixels: red, green, blue, white.
        let bin = script(
            dir.path(),
            "pdfthumb",
            r#"if [ "$1" = "--version" ]; then echo "pdfium 1.2.3.4 sha256:00"; exit 0; fi
[ -f "$1" ] || exit 1
printf 'FLOWPIX1\002\000\000\000\002\000\000\000'
printf '\377\000\000\000\377\000\000\000\377\377\377\377'"#,
        );
        let r = PdfRenderer::probe(bin).expect("renderer");
        assert_eq!(r.version, "pdfium 1.2.3.4 sha256:00");
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, minimal_pdf()).expect("write");
        let a = r.first_page(&pdf).expect("ok").expect("thumb");
        assert!(a.starts_with(b"\xFF\xD8\xFF"), "JPEG");
        assert_eq!(Some(a), r.first_page(&pdf).expect("ok"), "deterministic");
        assert_eq!(r.first_page(&dir.path().join("fehlt.pdf")), Ok(None));
    }

    #[cfg(unix)]
    #[test]
    fn broken_output_and_missing_library_give_no_thumbnail() {
        let dir = tempfile::tempdir().expect("tmp");
        let garbage = PdfRenderer {
            bin: script(dir.path(), "muell", "printf 'FLOWPIX1\\377\\377\\377\\377'"),
            version: "pdfium test".into(),
        };
        assert_eq!(garbage.first_page(&dir.path().join("a.pdf")), Ok(None));
        // Exit 3: pdfium library missing.
        let no_lib = script(dir.path(), "ohne", "echo 'pdfium not found' >&2; exit 3");
        assert!(PdfRenderer::probe(no_lib).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn timeout_is_its_own_error() {
        let dir = tempfile::tempdir().expect("tmp");
        let r = PdfRenderer {
            bin: script(dir.path(), "haengt", "exec sleep 30"),
            version: "pdfium test".into(),
        };
        let start = std::time::Instant::now();
        let got = r.first_page_within(&dir.path().join("a.pdf"), Duration::from_millis(200));
        assert_eq!(got, Err(ThumbError::PdfTimeout));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "process terminated"
        );
        let msg = ThumbError::PdfTimeout.to_string();
        assert!(msg.contains("pdfium time limit (30 s)"), "{msg}");
    }

    /// With the real helper and pdfium, if both are present
    /// (`cargo build -p flown6-pdfthumb`, `python3 tools/fetch_pdfium.py`).
    #[test]
    fn real_pdfium_first_page() {
        let Some(r) = renderer() else {
            eprintln!("flown6-pdfthumb or pdfium missing – test skipped");
            return;
        };
        let dir = tempfile::tempdir().expect("tmp");
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, minimal_pdf()).expect("write");
        let a = r.first_page(&pdf).expect("ok").expect("thumb");
        assert!(a.starts_with(b"\xFF\xD8\xFF"), "JPEG");
        assert_eq!(Some(a.clone()), r.first_page(&pdf).expect("ok"));
        assert_eq!(Some(a), thumbnail_of_bytes(&minimal_pdf()));
        std::fs::write(&pdf, b"%PDF-1.4 kaputt").expect("write");
        assert_eq!(r.first_page(&pdf), Ok(None));
    }
}
