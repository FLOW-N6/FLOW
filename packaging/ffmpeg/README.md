# Shipping ffmpeg (optional)

FLOW calls ffmpeg as a separate program for thumbnails of videos and HEIC/HEIF pictures, video
filmstrips, audio decoding for transcription and video frames for `truth extract`. By default the
packages do **not** contain it; FLOW offers it on request (download or choose a file), because
H.264/HEVC/AAC are covered by patents in some countries
([ADR 0074](../../docs/decisions/0074-bundled-ffmpeg.md)). A publisher who decides to ship it anyway
uses this own LGPL build, `FLOWN6_BUNDLE_FFMPEG=1 desktop/build.sh portable`:

```
ffmpeg.exe                 next to the FLOW programs (Windows finds it there first)
ffmpeg/
  README.txt               what it is, LGPL notice, IJG credit, trademark and patents note
  BUILD.txt                configure line, toolchain versions, imported DLLs
  COPYING.LGPLv2.1, LICENSE.md, zlib-LICENSE.txt
  source/                  ffmpeg-<v>.tar.xz, zlib-<v>.tar.gz, build-ffmpeg.sh (+ inputs), Dockerfile
```

```
python3 tools/fetch_ffmpeg.py --pins     # version change: check signatures, print hashes for PINS
desktop/build.sh ffmpeg                  # → target/ffmpeg-cache/<version>/win-x64 (cached)
python3 tools/package_portable.py … --ffmpeg target/ffmpeg-cache/<version>/win-x64
FLOWN6_BUNDLE_FFMPEG=1 desktop/build.sh portable   # does all of the above
```

Licence rules, enforced by `build-ffmpeg.sh` and `package_portable.py`:

- LGPL 2.1 or later only: never `--enable-gpl`, `--enable-nonfree` or `--enable-version3`, never an
  external library other than zlib. The script checks `config.h` and aborts otherwise.
- `ffmpeg.exe` is only ever shipped together with `ffmpeg/` (licence texts and the source tarballs
  it was built from). `package_portable.py` refuses to package it otherwise.
- Do not rename `ffmpeg.exe` and do not change the sources; if a patch ever becomes necessary,
  ship it in `source/` and list it in `BUILD.txt`.

`FLOWN6_FFMPEG` overrides which ffmpeg is used. Without ffmpeg, processing runs normally, just
without the functions above.
