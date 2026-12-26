# 0029 – Thumbnails for documents: first page of PDFs via pdfium

Date: 2026-11-11 · Status: accepted · extends: 0004 (additional crates), 0008 (parallel run),
0019 (perceptual hash)

## Context

Thumbnails are created during the run and stored in the case file (`media.thumb`, JPEG, encoded by
FLOW itself): for images, EXIF previews, previews embedded in Office/OpenDocument files and – via an
external, hardened ffmpeg – HEIC and videos. There was nothing for PDFs; the viewer showed a tile
with the file type.

Scope decisions (2026-11-11):

- The first page of PDFs is rendered during processing via **pdfium**, which ships with FLOW.
- Office files without an embedded preview get no image (type tile in the viewer); no office suite
  as a converter.
- Generating document thumbnails can be switched off in the processing options, default on.

## Decision

### Separate process: `flown6-pdfthumb`

pdfium never runs inside processing itself. A small helper program (`crates/flown6-pdfthumb`) loads
the library at runtime, renders the first page and writes the pixels to stdout:

```
flown6-pdfthumb --version            → pdfium <version> sha256:<16 Hex>     (exit 3 without pdfium)
flown6-pdfthumb <file.pdf> [edge]    → "FLOWPIX1", width, height (u32 LE), RGB pixels
```

The engine (`flown6-engine/src/preview/pdf.rs`) calls it once per PDF and produces the JPEG from the
pixels with `flown6_case::thumb::thumb_from_rgb` – the same encoding and the same size steps as for
every other thumbnail. No perceptual hash (ADR 0019) is created: it is meant for pictures, not for
typeset pages.

Reason for the separate process: PDFs from evidence are not trustworthy, and pdfium is a large C++
library. A memory error there must hit neither the case file nor the run. In a separate process a
crash only means: this PDF stays without a thumbnail. The same pattern already protects the ffmpeg
call; pdfium gets equivalent hardening:

| Measure | ffmpeg (existing) | pdfium (new) |
| --- | --- | --- |
| separate process per file, no input (stdin closed) | yes | yes |
| hard time limit, killed afterwards | 120 s per file (all calls together; until December 2026: 60 s per call) | 30 s |
| time limit in the run report (`error_samples` of the file) | `ffmpeg time limit` | `pdfium time limit` |
| bounded input | temp copy; over 4 GiB only with room in the temp folder (see addendum 2026-12-26) | PDF up to 256 MiB |
| bounded output | PNG up to 32 MiB | at most 512 × 512 pixels RGB; header, dimensions and length are checked |
| bounded work | one video stream, 50 frames | page 1 only, fixed pixel limit independent of page size |
| no active content / no network | protocol `file` only | library without a JavaScript engine (build without V8/XFA); the form environment is never set up, so no scripts and no form actions; pdfium opens no connections on its own |
| process limits (Unix only) | – | address space 4 GiB, CPU time 120 s, no writing of files, no core dump (`setrlimit`) |

On Windows both tools start without a console window. An operating-system sandbox mechanism
(seccomp, AppContainer, App Sandbox) is not part of this decision, see open points.

### Binding to pdfium

The helper loads pdfium with `libloading` (ISC, pure Rust, no further dependencies) and uses 16
functions from `fpdfview.h` that have been unchanged for years (`FPDF_InitLibrary`,
`FPDF_LoadMemDocument`, `FPDF_LoadPage`, `FPDF_RenderPageBitmap`, `FPDFBitmap_*` …). A crate with a
complete binding was evaluated and not adopted: it binds hundreds of functions and is tied to
specific pdfium versions; that is unnecessary for rendering one page as a bitmap, and the library
should stay replaceable without rebuilding FLOW. The build works without pdfium (no C++ toolchain,
no headers).

The library is looked up only in fixed locations, never via the system search path – it must be
certain which library did the rendering:

1. `FLOWN6_PDFIUM` (file or folder),
2. next to `flown6-pdfthumb`,
3. `pdfium/` next to `flown6-pdfthumb` (this is where it sits in the portable ZIP),
4. `../lib/` or `../lib/flowN6/` (installation with `bin/` and `lib/`).

The engine finds the helper itself via `FLOWN6_PDFTHUMB`, otherwise next to the running program,
otherwise in `PATH`.

### Reproducibility

- Besides ffmpeg, `meta.preview_tools` names the identifier of pdfium, separated by `; `, e.g.
  `ffmpeg 6.1.1; pdfium 144.0.7543.0 sha256:0123456789abcdef`. pdfium does not reveal its version;
  the number comes from the file `VERSION` next to the library, the hash is the start of the
  SHA-256 of the library file and also applies without `VERSION`.
- The same library and the same PDF yield the same pixels and thus the same JPEG.
  **Limitation:** if a PDF does not embed its fonts, pdfium uses fonts of the machine; the thumbnail
  of such a PDF can differ between machines. This only affects `media.thumb` of those files, no
  artifacts and no hashes.
- If the helper or the library is missing, processing continues normally: PDFs stay without a
  thumbnail, `meta.preview_tools` names no pdfium, and the run reports
  `Note: pdfium not found … – no thumbnails for PDF`.

### Option "Thumbnails for documents (first page)"

Default on. It applies to all document thumbnails: the rendered first page of PDFs and the embedded
previews from Office, OpenDocument and iWork files (`preview::is_document`). Images, HEIC and videos
are not affected.

- Engine: `RunOptions::skip_doc_previews` (default `false`).
- FLOW Process: Options › "Thumbnails for documents (first page)"; request `docPreviews`
  (missing = on).
- CLI: `flowN6 run --no-doc-previews` (also `FLOWN6_NO_DOC_PREVIEWS`).
- Run metadata: `meta.doc_previews` = `on` | `off` in the case file, `meta.doc_previews` (bool) and
  `meta.preview_tools` in `run.json`. When switched off, pdfium is neither looked up nor named.

PDFs present as a blob (e.g. decrypted attachments) also get a thumbnail; there a time limit is not
entered in the report (a blob has no path).

### Distribution

- `tools/fetch_pdfium.py` fetches the prebuilt archive (build without V8/XFA) for `win-x64`,
  `win-arm64`, `linux-x64`, `linux-arm64`, `mac-x64`, `mac-arm64`, checks it against a SHA-256
  pinned in the script and puts library, `VERSION`, `LICENSE` and `licenses/` into a folder. Without
  a pin nothing is used.
- `tools/package_portable.py --pdfthumb … --pdfium …` adds `flown6-pdfthumb(.exe)` and the folder
  `pdfium/` to the portable ZIP and appends the license text from the archive to
  `THIRD_PARTY_LICENSES` (checked against the archive, build 7543: pdfium itself BSD-3-Clause and
  Apache-2.0, `licenses/pdfium.txt`; the prebuilt package MIT, `LICENSE`; the bundled libraries –
  FreeType, ICU, libjpeg-turbo, OpenJPEG, libpng, libtiff, Little CMS, zlib, Abseil, AGG, fast_float,
  LLVM libc – all permissively licensed, texts in `pdfium/licenses/`).
  `--no-pdfium` explicitly packages without it. `desktop/build.sh portable` and the release workflow
  call both.
- Development: `cargo build -p flown6-pdfthumb` and
  `python3 tools/fetch_pdfium.py --dest target/debug/pdfium`.

## Rejected

- **Loading pdfium in the processing process:** faster (no process start per PDF), but an error in
  pdfium would hit the run and the case file.
- **One permanently running render process for all PDFs:** saves process starts, but one PDF could
  change the state for the following ones; a fresh process per file is easier to justify.
- **PDF renderer in pure Rust:** no bundled binary package needed, but rendering of real PDFs (fonts,
  transparency, color spaces) is clearly weaker.
- **Office suite as a converter for Office files without a preview:** out of scope (see Context).

## Consequences

- New crate `flown6-pdfthumb` (one program), new dependency `libloading` only there.
- The portable ZIP grows by the pdfium library (a few MB).
- One process start per PDF: noticeable with very many PDFs, hence the option.
- `run.json`: `meta` has two new fields (`doc_previews`, `preview_tools`); case file: new `meta` key
  `doc_previews`, `preview_tools` can name several tools. No new schema.

## Open points

- As of 2026-11-11: the archives of build 7543 are pinned for all six platforms. Tested with the
  real library is Linux x64 (test `real_pdfium_renders_first_page`, run with `preview_tools` =
  `pdfium 144.0.7543.0 sha256:…` and a thumbnail on the PDF). Windows and macOS are only pinned;
  nothing has been loaded or rendered there.
- The command-line archives (a single program per platform, Linux static with musl) and Homebrew do
  not ship pdfium yet. A static musl program cannot load a library; that needs `flown6-pdfthumb` as a
  glibc build or an archive with `lib/`.
- macOS: the library must be signed along (hardened runtime).
- Operating-system sandbox for `flown6-pdfthumb` (seccomp/Landlock, AppContainer, App Sandbox) and a
  memory limit on Windows (job object).
- Ship fonts so that PDFs without embedded fonts look the same on every machine.

## Addendum 2026-12-26: large videos inside an image

ffmpeg needs a file on disk. A video inside a container image (E01, raw, archive) is therefore copied
to the temp folder. The fixed limit of 4 GiB, over which a video silently got no thumbnail and no
filmstrip, is gone:

- Up to 4 GiB every worker copies as before (only the free-space reserve applies).
- Over 4 GiB the copy needs room to spare: free space minus the reserve (`FLOWN6_TEMP_RESERVE`) minus
  what the temp budget of the run (`FLOWN6_TEMP_LIMIT`) may still claim. A thumbnail must never cost
  the run an artifact. These copies go one at a time, each deleted before the next.
- Without room the run records it like the time limit, in `error_samples` of the file: `thumbnail
  missing: too little temp space to copy the file from the image (… MiB needed, … MiB available)`. It
  does not count as a damaged file; the media item, its hash and its metadata are unaffected.

The price is time: the whole video is read once more, and other workers with a large video wait.
Videos in a folder used as an image are read directly, without a copy.
