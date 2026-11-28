# ADR 0074: ffmpeg on request instead of in the package; optional own LGPL build

Status: accepted, implemented (2026-11-18) · extends: 0029 (document thumbnails), 0041 (filmstrip),
0059 (HEIC without HEIF-capable ffmpeg), 0071 (transcription)

## Context

FLOW has used ffmpeg as an external program from the start: thumbnails of videos and HEIC/HEIF
pictures, the filmstrip (ADR 0041), the HEIC fallback (ADR 0059), audio decoding for the local
transcription engine (ADR 0071) and video frames for `flowN6 truth extract`. ffmpeg was never
shipped; it was used if it happened to be in the `PATH`. On a typical Windows workstation it is
not, so a case processed there has no thumbnails for most iPhone photos and for every video, no
filmstrips, and only WAV can be transcribed. Nothing said so before the case was opened.

Shipping ffmpeg raises two separate questions:

- **Copyright** (the LGPL/GPL of the FFmpeg code) – solvable: build without GPL parts, ship the
  licence texts and the complete source.
- **Patents** on H.264, HEVC and AAC. Pools and individual holders license them, typically per
  product or device; the LGPL grants no patent rights. HEVC patents are still in force for years
  and are enforced, also before German courts. Whoever *distributes* a decoder may be addressed;
  open-source distributors handle this differently (VLC and Debian ship, Fedora strips). That is a
  decision for the publisher of FLOW, not for the build.

## Decision

**The standard packages do not contain ffmpeg. FLOW offers it on request.**

- At the first start of FLOW, FLOW Process and FLOW Acquire a dialog explains what ffmpeg is used
  for, that it is not included because of patents in some countries, and that the note is not legal
  advice. It stays reachable in the settings menu ("ffmpeg …"); before processing, FLOW Process
  shows a note with a button if ffmpeg is missing. "Later" asks again at the next start, "Don't ask
  again" only in the menu.
- **Windows x64: download.** A pinned release build by Gyan Doshi (gyan.dev, one of the two builders
  linked from ffmpeg.org; GitHub releases of `GyanD/codexffmpeg`, versioned and kept), checked
  against a SHA-256 in the code (`tools::WINDOWS_OFFER`). Only `bin/ffmpeg.exe`, `LICENSE` and
  `README.txt` of the archive are kept, plus `SOURCE.txt` (URL, hash). FLOW connects only after the
  click; nothing happens on its own.
- **Choose file** (all platforms): an `ffmpeg(.exe)` or a build ZIP (`<root>/bin/ffmpeg(.exe)`), for
  workstations without internet. It must answer `-version` like ffmpeg.
- **Linux/macOS:** the dialog shows the package manager command (`apt`, `dnf`, `pacman`, `brew`).
  On macOS FLOW appends the Homebrew folders to its `PATH`, because programs started from the Finder
  do not get them.
- Stored in `<configuration folder>/tools/ffmpeg/` (portable mode: `flown6-data/tools/ffmpeg/`), never
  in the program folder. At start, `tools::apply_env` sets `FLOWN6_FFMPEG`; processing children and
  `flowN6 contribute` get it at spawn (`tools::child_env`), so a download applies to the next run
  without restarting.

**Optional: our own LGPL build for publishers who decide to ship it** (`FLOWN6_BUNDLE_FFMPEG=1
desktop/build.sh portable`, or `package_portable.py --ffmpeg`).

- `tools/fetch_ffmpeg.py` downloads the FFmpeg release tarball and zlib against pinned SHA-256
  values; the pins were taken after verifying the release signatures (FFmpeg release signing key
  `FCF9 86EA … D676 58D8`, zlib: Mark Adler `5ED4 6A67 … 58BC AFBA`), `--pins` repeats that.
  `desktop/build.sh ffmpeg` runs `packaging/ffmpeg/build-ffmpeg.sh` in the desktop build image.
- configure without `--enable-gpl`, `--enable-nonfree`, `--enable-version3`, with
  `--disable-autodetect`; zlib is the only external library. The script aborts unless `config.h`
  says `LGPL version 2.1 or later`, GPL-only filters are absent (`config_components.h`), the codecs
  and filters FLOW calls are present, and `ffmpeg.exe` imports only Windows system DLLs.
- Shipped next to it in `ffmpeg/`: both unmodified tarballs, the build script with its inputs, the
  Dockerfile, `BUILD.txt` (configure line, toolchain versions), `COPYING.LGPLv2.1`, FFmpeg's
  `LICENSE.md`, the zlib licence, and a README with the LGPL notice, the IJG credit FFmpeg's
  `LICENSE.md` asks for, the trademark note and the patents note. `package_portable.py` refuses
  `--ffmpeg` without them.

**`mpdecimate` (GPL filter).** `truth extract` used it to drop near-identical video frames. It now
checks `ffmpeg -filters` once and leaves it out if missing (LGPL builds); exactly identical frames
are still dropped by byte comparison. It also honours `FLOWN6_FFMPEG` now.

## Rejected

- **Shipping ffmpeg by default** – the patent risk lies with the publisher; possible later with the
  optional build once the publisher has decided.
- **Building ffmpeg on the user's machine** from the original source – Windows has no compiler; FLOW
  would have to ship a toolchain of several hundred MB, a build takes minutes and can fail, and
  patents cover making and using as well as distributing, so it gains nothing legally.
- **Download from ffmpeg.org itself** – ffmpeg.org publishes only source code; for Windows it links
  to builders (gyan.dev, BtbN). BtbN's automatic builds are replaced after a while, so a pinned URL
  would break; Gyan's release builds stay.

## Consequences

- The Windows ZIP stays without patented decoders. On an offline workstation without ffmpeg, video
  and HEIC thumbnails are missing until ffmpeg is chosen; the note before processing makes that
  visible.
- Version change of the download: `WINDOWS_OFFER` in `crates/flown6-view/src/tools.rs` (version, URL,
  SHA-256, size, top folder). Of the own build: `FFMPEG_VERSION`/`ZLIB_VERSION` in
  `tools/fetch_ffmpeg.py`, `--pins`, `desktop/build.sh ffmpeg`.
- Cases record the ffmpeg version used in `meta.preview_tools`, whichever source it came from.
