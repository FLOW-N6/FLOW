# Shipping pdfium

For thumbnails of the first page of PDFs ([ADR 0029](../../docs/decisions/0029-document-thumbnails.md))
FLOW needs two things next to the programs:

```
flown6-pdfthumb(.exe)      helper program (cargo build --release -p flown6-pdfthumb)
pdfium/
  pdfium.dll | libpdfium.so | libpdfium.dylib
  VERSION                  library version (recorded in meta.preview_tools)
  LICENSE, licenses/       license texts of pdfium and the bundled libraries
```

The `pdfium/` folder is created by `tools/fetch_pdfium.py` from the pinned prebuilt archive (variant
without V8/XFA, i.e. without a JavaScript engine):

| Platform | `--platform` | Library |
| --- | --- | --- |
| Windows x64 / ARM64 | `win-x64`, `win-arm64` | `pdfium.dll` |
| Linux x64 / ARM64 (glibc) | `linux-x64`, `linux-arm64` | `libpdfium.so` |
| macOS Intel / Apple Silicon | `mac-x64`, `mac-arm64` | `libpdfium.dylib` |

```
python3 tools/fetch_pdfium.py --pins                           # once per version: determine hashes, add them to PINS
python3 tools/fetch_pdfium.py --dest target/debug/pdfium       # development
python3 tools/package_portable.py … --pdfthumb <flown6-pdfthumb(.exe)> \
    --pdfium "$(python3 tools/fetch_pdfium.py --platform win-x64)"   # portable ZIP
```

In an installation with `bin/` and `lib/`, the library may also live in `lib/` or `lib/flowN6/`.
`FLOWN6_PDFIUM` (file or folder) and `FLOWN6_PDFTHUMB` override the search. If something is missing,
processing runs normally, just without PDF thumbnails.

A statically linked `flown6-pdfthumb` (Linux with musl) cannot load a library; on Linux
the helper must be built against glibc. On macOS the library must be signed as well.
