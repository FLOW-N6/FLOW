#!/usr/bin/env bash
# Builds ffmpeg.exe for Windows x64 from the unmodified official FFmpeg source (ADR 0074).
# Runs inside the desktop build image (desktop/docker/Dockerfile: MinGW-w64 + nasm), started by
# `desktop/build.sh ffmpeg`. Usage:
#   packaging/ffmpeg/build-ffmpeg.sh <sources-dir> <out-dir>
# <sources-dir>: from `python3 tools/fetch_ffmpeg.py` (pinned, hash-checked tarballs).
# <out-dir> afterwards contains:
#   ffmpeg.exe                       statically linked, imports only Windows system DLLs
#   ffmpeg/README.txt                what it is, licence, IJG credit, patents note
#   ffmpeg/BUILD.txt                 exact configure line, toolchain versions, ffmpeg -buildconf
#   ffmpeg/COPYING.LGPLv2.1, ffmpeg/LICENSE.md, ffmpeg/zlib-LICENSE.txt
#   ffmpeg/source/                   complete corresponding source: both tarballs, this script with
#                                    its inputs, the Dockerfile of the build environment; it rebuilds
#                                    with `source/build-ffmpeg.sh source <out>` inside that image
#
# Licence: the build MUST stay LGPL-2.1-or-later. Therefore: no --enable-gpl, no --enable-nonfree,
# no --enable-version3, --disable-autodetect (nothing from the build machine is picked up), the only
# external library is zlib (zlib licence). The script checks this after configure and aborts otherwise.
set -euo pipefail

SRC=$(realpath "$1")
OUT=$(realpath -m "$2")
HERE=$(cd "$(dirname "$0")" && pwd)
# In the repo the Dockerfile lives in desktop/docker/; in a shipped source/ folder next to this script.
DOCKERFILE="$HERE/Dockerfile"
[ -f "$DOCKERFILE" ] || DOCKERFILE="$HERE/../../desktop/docker/Dockerfile"
FFMPEG_VERSION=$(cat "$SRC/FFMPEG_VERSION")
ZLIB_VERSION=$(cat "$SRC/ZLIB_VERSION")
HOST=x86_64-w64-mingw32
JOBS=$(nproc)

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# --- zlib (static, only for the PNG encoder/decoder) ---
tar -xzf "$SRC/zlib-$ZLIB_VERSION.tar.gz" -C "$WORK"
ZDIR="$WORK/zlib-$ZLIB_VERSION"
make -s -C "$ZDIR" -f win32/Makefile.gcc PREFIX="$HOST-" libz.a >/dev/null

# --- FFmpeg ---
tar -xJf "$SRC/ffmpeg-$FFMPEG_VERSION.tar.xz" -C "$WORK"
FDIR="$WORK/ffmpeg-$FFMPEG_VERSION"
CONFIGURE=(
  ./configure
  --prefix=/ffmpeg
  --enable-cross-compile --target-os=mingw32 --arch=x86_64 --cross-prefix="$HOST-"
  --pkg-config=false
  --disable-autodetect
  --enable-w32threads
  # Video decoding on the graphics card (ADR 0084): only Windows system interfaces (headers from
  # MinGW-w64, d3d11.dll/dxva2.dll loaded at run time), no external library, works with AMD,
  # Intel and NVIDIA cards.
  --enable-d3d11va --enable-dxva2
  --enable-zlib
  --disable-shared --enable-static
  --disable-programs --enable-ffmpeg
  --disable-doc
  --disable-network
  --disable-devices
  --disable-debug
  --extra-cflags="-I$ZDIR"
  --extra-ldflags="-L$ZDIR -static"
)
(cd "$FDIR" && "${CONFIGURE[@]}" >"$WORK/configure.log") || { tail -30 "$FDIR/ffbuild/config.log"; exit 1; }

# Licence guard: exactly LGPL 2.1+, no GPL/nonfree/v3 parts, no unexpected external library.
cfg="$FDIR/config.h"
grep -q '^#define FFMPEG_LICENSE "LGPL version 2.1 or later"$' "$cfg" || { echo "Licence is not LGPL 2.1+" >&2; grep FFMPEG_LICENSE "$cfg" >&2; exit 1; }
for flag in GPL NONFREE VERSION3; do
  grep -q "^#define CONFIG_$flag 0$" "$cfg" || { echo "CONFIG_$flag is not 0" >&2; exit 1; }
done
grep -q '^#define CONFIG_ZLIB 1$' "$cfg" || { echo "zlib not found (PNG would be missing)" >&2; exit 1; }
for hw in D3D11VA DXVA2; do
  grep -q "^#define CONFIG_$hw 1$" "$cfg" || { echo "CONFIG_$hw is missing (no GPU decoding)" >&2; exit 1; }
done
# Codecs, formats and filters are in config_components.h (since FFmpeg 5.1).
comp="$FDIR/config_components.h"
[ -s "$comp" ] || { echo "config_components.h missing" >&2; exit 1; }
# GPL-only filters must not be there (LICENSE.md, list of GPL parts).
for gpl in mpdecimate boxblur hqdn3d delogo; do
  grep -q "^#define CONFIG_$(echo "$gpl" | tr a-z A-Z)_FILTER [01]$" "$comp" || { echo "CONFIG_${gpl}_FILTER not listed" >&2; exit 1; }
  if grep -q "^#define CONFIG_$(echo "$gpl" | tr a-z A-Z)_FILTER 1$" "$comp"; then
    echo "GPL filter $gpl is enabled" >&2; exit 1
  fi
done
# Encoders/muxers/filters FLOW calls (crates/flown6-engine/src/preview.rs, crates/flown6-ai/src/audio.rs,
# crates/flown6-contrib/src/truth_extract.rs).
for need in PNG_ENCODER MJPEG_ENCODER PCM_F32LE_ENCODER IMAGE2PIPE_MUXER IMAGE2_MUXER PCM_F32LE_MUXER \
            THUMBNAIL_FILTER SCALE_FILTER FPS_FILTER HEVC_DECODER H264_DECODER MOV_DEMUXER HEVC_DEMUXER; do
  grep -q "^#define CONFIG_$need 1$" "$comp" || { echo "CONFIG_$need is missing" >&2; exit 1; }
done

make -s -C "$FDIR" -j"$JOBS" ffmpeg.exe >/dev/null
"$HOST-strip" "$FDIR/ffmpeg.exe"

# Only Windows system DLLs: nothing that would have to be shipped (and licensed) separately.
imports=$("$HOST-objdump" -p "$FDIR/ffmpeg.exe" | awk '/DLL Name:/ {print $3}' | sort -fu)
if echo "$imports" | grep -Eiq '^(lib|zlib|.*gcc|.*pthread|.*stdc)'; then
  echo "ffmpeg.exe imports non-system DLLs:" >&2; echo "$imports" >&2; exit 1
fi

# --- Assemble ---
STAGE="$OUT.part"
rm -rf "$STAGE"
mkdir -p "$STAGE/ffmpeg/source"
cp "$FDIR/ffmpeg.exe" "$STAGE/ffmpeg.exe"
cp "$FDIR/COPYING.LGPLv2.1" "$FDIR/LICENSE.md" "$STAGE/ffmpeg/"
cp "$ZDIR/LICENSE" "$STAGE/ffmpeg/zlib-LICENSE.txt"
cp "$SRC/ffmpeg-$FFMPEG_VERSION.tar.xz" "$SRC/zlib-$ZLIB_VERSION.tar.gz" "$STAGE/ffmpeg/source/"
cp "$SRC/FFMPEG_VERSION" "$SRC/ZLIB_VERSION" "$HERE/build-ffmpeg.sh" "$HERE/README.txt.in" "$STAGE/ffmpeg/source/"
cp "$DOCKERFILE" "$STAGE/ffmpeg/source/Dockerfile"
sed -e "s/@FFMPEG_VERSION@/$FFMPEG_VERSION/g" -e "s/@ZLIB_VERSION@/$ZLIB_VERSION/g" \
  "$HERE/README.txt.in" >"$STAGE/ffmpeg/README.txt"
{
  echo "FFmpeg $FFMPEG_VERSION for Windows x64, built for FLOW"
  echo
  echo "Sources (unmodified, SHA-256 checked, in source/):"
  (cd "$SRC" && sha256sum "ffmpeg-$FFMPEG_VERSION.tar.xz" "zlib-$ZLIB_VERSION.tar.gz" | sed 's/^/  /')
  echo
  echo "Changes to the FFmpeg source: none."
  echo "Changes to the zlib source: none."
  echo
  echo "zlib: make -f win32/Makefile.gcc PREFIX=$HOST- libz.a"
  echo
  echo "FFmpeg configure line (run in ffmpeg-$FFMPEG_VERSION/, <zlib> = the unpacked zlib folder):"
  printf '  %s\n' "${CONFIGURE[@]}" | sed "s#$ZDIR#<zlib>#g"
  echo
  echo "Then: make ffmpeg.exe && $HOST-strip ffmpeg.exe"
  echo
  echo "Result of configure:"
  echo "  $(grep '^#define FFMPEG_LICENSE' "$cfg")"
  echo "  $(grep '^#define FFMPEG_CONFIGURATION' "$cfg" | sed "s#$ZDIR#<zlib>#g")"
  echo
  echo "Toolchain (Docker image from source/Dockerfile, Debian trixie):"
  echo "  $("$HOST-gcc" --version | head -1)"
  echo "  $(nasm -v)"
  echo "  $("$HOST-ld" --version | head -1)"
  echo
  echo "Windows DLLs imported by ffmpeg.exe (all part of Windows):"
  echo "$imports" | sed 's/^/  /'
  echo
  echo "The complete build is reproduced by source/build-ffmpeg.sh inside the image of source/Dockerfile:"
  echo "  source/build-ffmpeg.sh source <out folder>"
} >"$STAGE/ffmpeg/BUILD.txt"
rm -rf "$OUT"
mv "$STAGE" "$OUT"
echo "$OUT/ffmpeg.exe"
