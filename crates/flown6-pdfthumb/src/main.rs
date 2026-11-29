//! FLOW helper program: renders the first page of a PDF through pdfium and writes the pixels to
//! stdout ([ADR 0029](../../../docs/decisions/0029-document-thumbnails.md)).
//!
//! PDFs from evidence are not trustworthy, and pdfium is a large C++ library. That is why
//! rendering does not run in processing itself but in this short-lived process: one call per
//! file, time limit at the caller, and here additional limits for file size, pixel count and
//! (on Unix) memory, CPU time and file writing. No form environment is set up, so pdfium runs
//! neither JavaScript nor form actions. A crash only hits this process; the PDF then stays
//! without a thumbnail.
//!
//! Usage:
//!   flown6-pdfthumb --version          → `pdfium <version> sha256:<id>` (exit 3 without pdfium)
//!   flown6-pdfthumb <file.pdf> [edge]  → `FLOWPIX1`, width and height (u32 LE), RGB pixels
//!
//! pdfium is loaded at run time and only searched in fixed places ([`find_library`]), never via
//! the system search path. The caller produces the JPEG (deterministic, `flown6_case::thumb`).
//!
//! The output is meant for a pipe: on Unix the process may not write any files.

use std::ffi::{c_char, c_double, c_int, c_ulong, c_void};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Header of the output; then width and height (u32 LE) and `width × height × 3` bytes of RGB.
pub const MAGIC: &[u8; 8] = b"FLOWPIX1";
/// Largest PDF that is read.
const MAX_PDF_BYTES: u64 = 256 << 20;
/// Longest edge of the rendered image: default and upper limit (limits the pixel count).
const DEFAULT_EDGE: u32 = 512;
const MAX_EDGE: u32 = 1024;

const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;
const EXIT_NO_PDFIUM: i32 = 3;

/// File name of the pdfium library on this platform.
const LIB_NAME: &str = if cfg!(windows) {
    "pdfium.dll"
} else if cfg!(target_os = "macos") {
    "libpdfium.dylib"
} else {
    "libpdfium.so"
};

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let code = match args.as_slice() {
        [a] if a == "--version" => match find_library() {
            Some(lib) => match version(&lib) {
                Ok(v) => {
                    use std::io::Write as _;
                    let _ = writeln!(std::io::stdout(), "{v}");
                    0
                }
                Err(e) => fail(EXIT_NO_PDFIUM, &e),
            },
            None => fail(EXIT_NO_PDFIUM, "pdfium not found"),
        },
        [input] | [input, _] if !input.to_string_lossy().starts_with("--") => {
            let edge = match args.get(1).map(|e| e.to_string_lossy().parse::<u32>()) {
                None => DEFAULT_EDGE,
                Some(Ok(e)) if (1..=MAX_EDGE).contains(&e) => e,
                Some(_) => std::process::exit(fail(EXIT_USAGE, "edge: 1 to 1024")),
            };
            match find_library() {
                None => fail(EXIT_NO_PDFIUM, "pdfium not found"),
                Some(lib) => {
                    limit_process();
                    match read_pdf(Path::new(input))
                        .and_then(|data| render(&lib, &data, edge))
                        .and_then(|page| write_page(&page))
                    {
                        Ok(()) => 0,
                        Err(e) => fail(EXIT_FAILED, &e),
                    }
                }
            }
        }
        _ => fail(
            EXIT_USAGE,
            "usage: flown6-pdfthumb --version | <file.pdf> [edge]",
        ),
    };
    std::process::exit(code);
}

/// Message for the caller (FLOW reads it with the exit code); this helper writes no log.
fn fail(code: i32, msg: &str) -> i32 {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "flown6-pdfthumb: {msg}");
    code
}

/// Searches pdfium in fixed places: `FLOWN6_PDFIUM` (file or folder), otherwise next to the
/// program, in `pdfium/` next to it, in `../lib/` or `../lib/flowN6/` (installation with `bin/`
/// and `lib/`) or in `../Frameworks/` (macOS app bundle). No loading via the system search path:
/// which library rendered must be certain.
fn find_library() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FLOWN6_PDFIUM").map(PathBuf::from) {
        let p = if p.is_dir() { p.join(LIB_NAME) } else { p };
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join(LIB_NAME),
        dir.join("pdfium").join(LIB_NAME),
        dir.join("../lib").join(LIB_NAME),
        dir.join("../lib/flowN6").join(LIB_NAME),
        dir.join("../Frameworks").join(LIB_NAME),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Identifier of the library for `meta.preview_tools`: version from the `VERSION` file next to
/// it or in an app bundle's `Resources/pdfium/` (lines `MAJOR=`, `MINOR=`, `BUILD=`, `PATCH=`), plus the start of its SHA-256. pdfium itself
/// does not reveal a version; the hash makes the value unique even without `VERSION`.
fn version(lib: &Path) -> Result<String, String> {
    use sha2::Digest;
    let bytes = std::fs::read(lib).map_err(|e| format!("{}: {e}", lib.display()))?;
    let hex: String = sha2::Sha256::digest(&bytes)
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    // Next to the library; in a macOS app bundle (library in Contents/Frameworks/) the data files
    // live in Contents/Resources/pdfium/.
    let number = lib
        .parent()
        .into_iter()
        .flat_map(|d| [d.join("VERSION"), d.join("../Resources/pdfium/VERSION")])
        .find_map(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| version_number(&t));
    Ok(match number {
        Some(n) => format!("pdfium {n} sha256:{hex}"),
        None => format!("pdfium sha256:{hex}"),
    })
}

fn version_number(text: &str) -> Option<String> {
    let part = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
    };
    Some(format!(
        "{}.{}.{}.{}",
        part("MAJOR")?,
        part("MINOR")?,
        part("BUILD")?,
        part("PATCH")?
    ))
}

fn read_pdf(path: &Path) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("not readable: {e}"))?;
    let mut data = Vec::new();
    f.take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("not readable: {e}"))?;
    if data.len() as u64 > MAX_PDF_BYTES {
        return Err("PDF too large".into());
    }
    Ok(data)
}

/// Rendered page: width, height, RGB (3 bytes per pixel).
#[derive(Debug, PartialEq, Eq)]
struct Page {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

fn write_page(p: &Page) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    out.write_all(MAGIC)
        .and_then(|()| out.write_all(&p.width.to_le_bytes()))
        .and_then(|()| out.write_all(&p.height.to_le_bytes()))
        .and_then(|()| out.write_all(&p.rgb))
        .and_then(|()| out.flush())
        .map_err(|e| format!("output: {e}"))
}

/// Pixel dimensions for a page of `w` × `h` points, longest edge `edge`.
fn target_size(w: f64, h: f64, edge: u32) -> Option<(u32, u32)> {
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return None;
    }
    let scale = f64::from(edge) / w.max(h);
    let px = |v: f64| ((v * scale).round() as u32).clamp(1, edge);
    Some((px(w), px(h)))
}

type Handle = *mut c_void;
/// `FPDF_ANNOT`: also draw annotations (stamps, highlights), as a reader shows them.
const FPDF_ANNOT: c_int = 0x01;

/// Loads a symbol from pdfium.
///
/// # Safety
/// `T` must match the signature of the function in pdfium.
unsafe fn sym<'l, T>(
    lib: &'l libloading::Library,
    name: &str,
) -> Result<libloading::Symbol<'l, T>, String> {
    unsafe { lib.get(name.as_bytes()) }.map_err(|e| format!("pdfium without {name}: {e}"))
}

/// Renders the first page of `data` with the library `lib_path`.
///
/// Uses only the core of the public pdfium interface that has been stable for years
/// (`fpdfview.h`), so the library can be swapped without rebuilding FLOW. The form interface
/// (`FPDFDOC_InitFormFillEnvironment`) is never called.
fn render(lib_path: &Path, data: &[u8], edge: u32) -> Result<Page, String> {
    let size = c_int::try_from(data.len()).map_err(|_| "PDF too large".to_string())?;
    // SAFETY: the library comes from one of the fixed places (find_library). The signatures
    // match fpdfview.h; handles are only passed back to pdfium and released before unloading;
    // `data` lives longer than the document.
    unsafe {
        let lib = libloading::Library::new(lib_path)
            .map_err(|e| format!("pdfium not loadable ({}): {e}", lib_path.display()))?;
        let init = sym::<unsafe extern "C" fn()>(&lib, "FPDF_InitLibrary")?;
        let destroy = sym::<unsafe extern "C" fn()>(&lib, "FPDF_DestroyLibrary")?;
        let last_error = sym::<unsafe extern "C" fn() -> c_ulong>(&lib, "FPDF_GetLastError")?;
        let load = sym::<unsafe extern "C" fn(*const c_void, c_int, *const c_char) -> Handle>(
            &lib,
            "FPDF_LoadMemDocument",
        )?;
        let close_doc = sym::<unsafe extern "C" fn(Handle)>(&lib, "FPDF_CloseDocument")?;
        let page_count = sym::<unsafe extern "C" fn(Handle) -> c_int>(&lib, "FPDF_GetPageCount")?;
        let load_page =
            sym::<unsafe extern "C" fn(Handle, c_int) -> Handle>(&lib, "FPDF_LoadPage")?;
        let close_page = sym::<unsafe extern "C" fn(Handle)>(&lib, "FPDF_ClosePage")?;
        let page_w = sym::<unsafe extern "C" fn(Handle) -> c_double>(&lib, "FPDF_GetPageWidth")?;
        let page_h = sym::<unsafe extern "C" fn(Handle) -> c_double>(&lib, "FPDF_GetPageHeight")?;
        let bmp_create =
            sym::<unsafe extern "C" fn(c_int, c_int, c_int) -> Handle>(&lib, "FPDFBitmap_Create")?;
        let bmp_fill = sym::<unsafe extern "C" fn(Handle, c_int, c_int, c_int, c_int, c_ulong)>(
            &lib,
            "FPDFBitmap_FillRect",
        )?;
        let bmp_buffer =
            sym::<unsafe extern "C" fn(Handle) -> *const u8>(&lib, "FPDFBitmap_GetBuffer")?;
        let bmp_stride =
            sym::<unsafe extern "C" fn(Handle) -> c_int>(&lib, "FPDFBitmap_GetStride")?;
        let bmp_destroy = sym::<unsafe extern "C" fn(Handle)>(&lib, "FPDFBitmap_Destroy")?;
        let render_page = sym::<
            unsafe extern "C" fn(Handle, Handle, c_int, c_int, c_int, c_int, c_int, c_int),
        >(&lib, "FPDF_RenderPageBitmap")?;

        init();
        let result = (|| {
            let doc = load(data.as_ptr().cast(), size, std::ptr::null());
            if doc.is_null() {
                return Err(match last_error() {
                    3 => "not a valid PDF".to_string(),
                    4 => "PDF is password-protected".to_string(),
                    5 => "PDF with unsupported encryption".to_string(),
                    n => format!("PDF not loadable (pdfium error {n})"),
                });
            }
            let result = (|| {
                if page_count(doc) < 1 {
                    return Err("PDF without pages".to_string());
                }
                let page = load_page(doc, 0);
                if page.is_null() {
                    return Err("first page not loadable".to_string());
                }
                let result = (|| {
                    let (w, h) = target_size(page_w(page), page_h(page), edge)
                        .ok_or_else(|| "invalid page size".to_string())?;
                    let (wi, hi) = (w as c_int, h as c_int);
                    // Without alpha channel: 4 bytes per pixel in the order B, G, R, unused.
                    let bmp = bmp_create(wi, hi, 0);
                    if bmp.is_null() {
                        return Err("bitmap could not be created".to_string());
                    }
                    bmp_fill(bmp, 0, 0, wi, hi, 0xFFFF_FFFF);
                    render_page(bmp, page, 0, 0, wi, hi, 0, FPDF_ANNOT);
                    let stride = usize::try_from(bmp_stride(bmp)).unwrap_or(0);
                    let buf = bmp_buffer(bmp);
                    let result = if buf.is_null() || stride < w as usize * 4 {
                        Err("bitmap without data".to_string())
                    } else {
                        let pixels = std::slice::from_raw_parts(buf, stride * h as usize);
                        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
                        for row in pixels.chunks_exact(stride) {
                            for px in row[..w as usize * 4].as_chunks::<4>().0 {
                                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
                            }
                        }
                        Ok(Page {
                            width: w,
                            height: h,
                            rgb,
                        })
                    };
                    bmp_destroy(bmp);
                    result
                })();
                close_page(page);
                result
            })();
            close_doc(doc);
            result
        })();
        destroy();
        result
    }
}

/// Limits for the own process before pdfium is loaded: address space, CPU time (in case the
/// caller can no longer enforce its time limit), no writing of files, no core dump. Whatever the
/// system does not know or refuses is skipped.
#[cfg(unix)]
fn limit_process() {
    let set = |resource, value: u64| {
        let lim = libc::rlimit {
            rlim_cur: value as libc::rlim_t,
            rlim_max: value as libc::rlim_t,
        };
        // SAFETY: setrlimit only reads the passed structure.
        unsafe {
            libc::setrlimit(resource, &lim);
        }
    };
    #[cfg(target_pointer_width = "64")]
    set(libc::RLIMIT_AS, 4 << 30);
    set(libc::RLIMIT_CPU, 120);
    set(libc::RLIMIT_FSIZE, 0);
    set(libc::RLIMIT_CORE, 0);
}

#[cfg(not(unix))]
fn limit_process() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_size_keeps_aspect_and_bounds() {
        assert_eq!(target_size(595.0, 842.0, 512), Some((362, 512)));
        assert_eq!(target_size(842.0, 595.0, 512), Some((512, 362)));
        // Extreme aspect ratios: never 0 pixels, never more than the edge.
        assert_eq!(target_size(1.0, 1e9, 512), Some((1, 512)));
        assert_eq!(target_size(0.0, 842.0, 512), None);
        assert_eq!(target_size(f64::NAN, 842.0, 512), None);
        assert_eq!(target_size(f64::INFINITY, 842.0, 512), None);
        assert_eq!(target_size(-5.0, 842.0, 512), None);
    }

    #[test]
    fn version_from_version_file() {
        let text = "MAJOR=150\nMINOR=0\nBUILD=7890\nPATCH=0\n";
        assert_eq!(version_number(text).as_deref(), Some("150.0.7890.0"));
        assert_eq!(version_number("MAJOR=1\n"), None);
        assert_eq!(version_number("MAJOR=x\nMINOR=0\nBUILD=1\nPATCH=0"), None);
        let dir = tempfile::tempdir().expect("tmp");
        let lib = dir.path().join(LIB_NAME);
        std::fs::write(&lib, b"keine Bibliothek").expect("write");
        let bare = version(&lib).expect("version");
        assert!(bare.starts_with("pdfium sha256:"), "{bare}");
        std::fs::write(dir.path().join("VERSION"), text).expect("write");
        let full = version(&lib).expect("version");
        assert!(full.starts_with("pdfium 150.0.7890.0 sha256:"), "{full}");
    }

    #[test]
    fn missing_or_broken_library_is_an_error() {
        let dir = tempfile::tempdir().expect("tmp");
        let lib = dir.path().join(LIB_NAME);
        assert!(render(&lib, b"%PDF-1.4", 64).is_err());
        std::fs::write(&lib, b"keine Bibliothek").expect("write");
        let err = render(&lib, b"%PDF-1.4", 64).expect_err("not loadable");
        assert!(err.contains("not loadable"), "{err}");
    }

    /// Stub library with the same symbols as pdfium: checks loading, call order, row stride
    /// (`stride`) and the conversion B, G, R → R, G, B. Does not replace a test against the real
    /// pdfium ([`real_pdfium_renders_first_page`]).
    const STUB: &str = r#"
use std::os::raw::{c_char, c_double, c_int, c_ulong, c_void};
pub struct Bmp { w: usize, h: usize, stride: usize, buf: Vec<u8> }
static mut LAST: c_ulong = 0;
#[no_mangle] pub extern "C" fn FPDF_InitLibrary() {}
#[no_mangle] pub extern "C" fn FPDF_DestroyLibrary() {}
#[no_mangle] pub unsafe extern "C" fn FPDF_GetLastError() -> c_ulong { LAST }
#[no_mangle] pub unsafe extern "C" fn FPDF_LoadMemDocument(d: *const u8, n: c_int, _p: *const c_char) -> *mut c_void {
    if n >= 4 && std::slice::from_raw_parts(d, 4) == b"%PDF" { 1 as *mut c_void } else { LAST = 3; std::ptr::null_mut() }
}
#[no_mangle] pub extern "C" fn FPDF_CloseDocument(_d: *mut c_void) {}
#[no_mangle] pub extern "C" fn FPDF_GetPageCount(_d: *mut c_void) -> c_int { 1 }
#[no_mangle] pub extern "C" fn FPDF_LoadPage(_d: *mut c_void, i: c_int) -> *mut c_void { if i == 0 { 2 as *mut c_void } else { std::ptr::null_mut() } }
#[no_mangle] pub extern "C" fn FPDF_ClosePage(_p: *mut c_void) {}
#[no_mangle] pub extern "C" fn FPDF_GetPageWidth(_p: *mut c_void) -> c_double { 200.0 }
#[no_mangle] pub extern "C" fn FPDF_GetPageHeight(_p: *mut c_void) -> c_double { 100.0 }
#[no_mangle] pub extern "C" fn FPDFBitmap_Create(w: c_int, h: c_int, _a: c_int) -> *mut Bmp {
    let (w, h) = (w as usize, h as usize);
    let stride = w * 4 + 8;
    Box::into_raw(Box::new(Bmp { w, h, stride, buf: vec![0; stride * h] }))
}
#[no_mangle] pub unsafe extern "C" fn FPDFBitmap_FillRect(b: *mut Bmp, _l: c_int, _t: c_int, _w: c_int, _h: c_int, c: c_ulong) {
    let b = &mut *b;
    for y in 0..b.h { for x in 0..b.w { let o = y * b.stride + x * 4;
        b.buf[o] = c as u8; b.buf[o + 1] = (c >> 8) as u8; b.buf[o + 2] = (c >> 16) as u8; b.buf[o + 3] = 0xFF; } }
}
#[no_mangle] pub unsafe extern "C" fn FPDF_RenderPageBitmap(b: *mut Bmp, _p: *mut c_void, _x: c_int, _y: c_int, _w: c_int, _h: c_int, _r: c_int, _f: c_int) {
    let b = &mut *b;
    b.buf[0] = 10; b.buf[1] = 20; b.buf[2] = 30;
    let o = (b.h - 1) * b.stride + (b.w - 1) * 4;
    b.buf[o] = 40; b.buf[o + 1] = 50; b.buf[o + 2] = 60;
}
#[no_mangle] pub unsafe extern "C" fn FPDFBitmap_GetBuffer(b: *mut Bmp) -> *const u8 { (*b).buf.as_ptr() }
#[no_mangle] pub unsafe extern "C" fn FPDFBitmap_GetStride(b: *mut Bmp) -> c_int { (*b).stride as c_int }
#[no_mangle] pub unsafe extern "C" fn FPDFBitmap_Destroy(b: *mut Bmp) { drop(Box::from_raw(b)); }
"#;

    #[test]
    fn renders_through_a_stand_in_library() {
        let dir = tempfile::tempdir().expect("tmp");
        let src = dir.path().join("stub.rs");
        std::fs::write(&src, STUB).expect("write");
        let lib = dir.path().join(LIB_NAME);
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let built = std::process::Command::new(rustc)
            .args([
                "--edition",
                "2015",
                "--crate-type",
                "cdylib",
                "-A",
                "warnings",
                "-o",
            ])
            .arg(&lib)
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        if !built || !lib.is_file() {
            eprintln!("rustc for the stub library missing – test skipped");
            return;
        }
        let page = render(&lib, b"%PDF-1.4 test", 64).expect("render");
        assert_eq!((page.width, page.height), (64, 32));
        assert_eq!(page.rgb.len(), 64 * 32 * 3);
        assert_eq!(&page.rgb[..3], &[30, 20, 10], "B,G,R → R,G,B");
        assert_eq!(&page.rgb[3..6], &[255, 255, 255], "white background");
        assert_eq!(&page.rgb[page.rgb.len() - 3..], &[60, 50, 40], "last row");
        let err = render(&lib, b"kein PDF", 64).expect_err("no PDF");
        assert!(err.contains("not a valid PDF"), "{err}");
    }

    /// Against the real pdfium, if `FLOWN6_PDFIUM` is set or it lies next to the test program
    /// (`python3 tools/fetch_pdfium.py`).
    #[test]
    fn real_pdfium_renders_first_page() {
        let Some(lib) = find_library() else {
            eprintln!("pdfium missing – test skipped (python3 tools/fetch_pdfium.py)");
            return;
        };
        let pdf = minimal_pdf();
        let a = render(&lib, &pdf, 256).expect("render");
        assert_eq!((a.width, a.height), (256, 128));
        // Left half filled black, right half empty (white).
        let px = |x: usize, y: usize| &a.rgb[(y * 256 + x) * 3..][..3];
        assert_eq!(px(40, 64), &[0, 0, 0]);
        assert_eq!(px(215, 64), &[255, 255, 255]);
        assert_eq!(a, render(&lib, &pdf, 256).expect("render"), "deterministic");
        assert!(render(&lib, b"%PDF-1.4 kaputt", 256).is_err());
        assert!(version(&lib).expect("version").starts_with("pdfium "));
    }

    /// Single-page PDF, 200 × 100 points, left half black; without text (independent of the
    /// machine's fonts).
    fn minimal_pdf() -> Vec<u8> {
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
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}
