#!/usr/bin/env bash
# Builds the Whisper helper flown6-whisper (ADR 0084) from the unmodified whisper.cpp source plus
# packaging/whisper/flown6-whisper.cpp. Usage:
#   packaging/whisper/build-whisper.sh <source> <out-dir> <platform>
# <source>:   whisper.cpp source tree or the pinned tarball from `python3 tools/fetch_whisper.py`
# <platform>: win-x64 (MinGW cross build, e.g. inside desktop/docker: `desktop/build.sh whisper`),
#             linux-x64, linux-arm64 (native), macos (native, Metal)
# Needs cmake, ninja, a C++17 compiler; for win-x64/linux also glslc and the Vulkan headers
# (Debian/Ubuntu: glslc libvulkan-dev).
#
# <out-dir> afterwards contains the folder FLOW ships as `whisper/`:
#   flown6-whisper(.exe)              the helper
#   ggml*.dll / libggml*.so / .dylib  ggml with its backends as separate libraries (GGML_BACKEND_DL):
#                                     CPU in several variants (best one chosen at run time),
#                                     Vulkan (win/linux) or Metal (macOS). Without a Vulkan driver the
#                                     Vulkan library is simply not loaded – computed on the CPU.
#   whisper.dll / libwhisper.*        whisper.cpp
#   LICENSE                           whisper.cpp (MIT, includes ggml)
#   VERSION, BUILD.txt                version, exact cmake line, compiler
set -euo pipefail

SRC=$1
OUT=$(realpath -m "$2")
PLATFORM=$3
HERE=$(cd "$(dirname "$0")" && pwd)
JOBS=$(nproc 2>/dev/null || sysctl -n hw.ncpu)
WORK=$(mktemp -d)
trap '[ -n "${KEEP_WORK:-}" ] || rm -rf "$WORK"' EXIT

if [ -f "$SRC" ]; then
  tar -xzf "$SRC" -C "$WORK"
  WSRC=$(find "$WORK" -mindepth 1 -maxdepth 1 -type d | head -1)
else
  # whisper.cpp writes into its source tree while configuring: work on a copy.
  cp -r "$(realpath "$SRC")" "$WORK/src"
  WSRC="$WORK/src"
fi
VERSION=$(sed -n 's/^project("whisper.cpp" VERSION \([0-9.]*\)).*/\1/p' "$WSRC/CMakeLists.txt")
[ -n "$VERSION" ] || { echo "not a whisper.cpp source tree: $WSRC" >&2; exit 1; }

COMMON=(
  -G Ninja -DCMAKE_BUILD_TYPE=Release
  -DBUILD_SHARED_LIBS=ON -DGGML_BACKEND_DL=ON -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_EXAMPLES=OFF -DWHISPER_BUILD_SERVER=OFF
  -DWHISPER_CURL=OFF -DWHISPER_SDL2=OFF -DGGML_CCACHE=OFF
)
EXE=flown6-whisper
case "$PLATFORM" in
  win-x64)
    HOST=x86_64-w64-mingw32
    # Vulkan headers in their own directory: /usr/include would pull the glibc headers into the
    # MinGW build.
    mkdir -p "$WORK/vkinc"
    cp -r /usr/include/vulkan /usr/include/vk_video "$WORK/vkinc/"
    "$HOST-dlltool" -d "$HERE/vulkan-1.def" -l "$WORK/libvulkan-1.a"
    cat >"$WORK/tc.cmake" <<T
set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
set(CMAKE_C_COMPILER $HOST-gcc-posix)
set(CMAKE_CXX_COMPILER $HOST-g++-posix)
set(CMAKE_RC_COMPILER $HOST-windres)
set(CMAKE_FIND_ROOT_PATH /usr/$HOST)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE BOTH)
T
    printf 'set(CMAKE_C_COMPILER gcc)\nset(CMAKE_CXX_COMPILER g++)\n' >"$WORK/host.cmake"
    # No MinGW runtime DLLs to ship: libgcc, libstdc++ and winpthread linked into every library.
    # (`-static` with MinGW only affects the runtime libraries: Windows and Vulkan are import
    # libraries anyway); `--exclude-libs` keeps the runtime symbols out of the DLL exports.
    STATIC="-static -Wl,--exclude-libs,ALL"
    PLAT=(
      -DCMAKE_TOOLCHAIN_FILE="$WORK/tc.cmake"
      -DGGML_VULKAN=ON -DGGML_CPU_ALL_VARIANTS=ON
      -DVulkan_INCLUDE_DIR="$WORK/vkinc" -DVulkan_LIBRARY="$WORK/libvulkan-1.a"
      -DVulkan_GLSLC_EXECUTABLE="$(command -v glslc)"
      -DGGML_VULKAN_SHADERS_GEN_TOOLCHAIN="$WORK/host.cmake"
      -DCMAKE_SHARED_LINKER_FLAGS="$STATIC" -DCMAKE_MODULE_LINKER_FLAGS="$STATIC"
      -DCMAKE_EXE_LINKER_FLAGS="$STATIC"
    )
    CXX="$HOST-g++-posix"
    EXE=flown6-whisper.exe
    LINK=(-static)
    ;;
  linux-x64|linux-arm64)
    PLAT=(-DGGML_VULKAN=ON -DCMAKE_INSTALL_RPATH='$ORIGIN' -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON)
    [ "$PLATFORM" = linux-x64 ] && PLAT+=(-DGGML_CPU_ALL_VARIANTS=ON)
    CXX=g++
    LINK=(-Wl,-rpath,'$ORIGIN' -static-libstdc++ -static-libgcc)
    ;;
  macos)
    PLAT=(-DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DGGML_BLAS=OFF
          -DCMAKE_INSTALL_RPATH=@loader_path -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON)
    CXX=clang++
    LINK=(-Wl,-rpath,@loader_path)
    ;;
  *) echo "unknown platform: $PLATFORM" >&2; exit 1 ;;
esac

cmake -S "$WSRC" -B "$WORK/build" "${COMMON[@]}" "${PLAT[@]}" >"$WORK/cmake.log" 2>&1 \
  || { tail -40 "$WORK/cmake.log"; exit 1; }
ninja -C "$WORK/build" -j"$JOBS" >"$WORK/ninja.log" 2>&1 || { tail -40 "$WORK/ninja.log"; exit 1; }

STAGE="$OUT.part"
rm -rf "$STAGE"
mkdir -p "$STAGE"
# Every shared library of the build (whisper, ggml, ggml-base, backends), each under the name the
# loader looks for (Linux: its SONAME, e.g. libwhisper.so.1; versioned files and links are not kept).
find "$WORK/build" \( -name '*.dll' -o -name '*.so' -o -name '*.so.*' -o -name '*.dylib' \) -type f |
  while read -r f; do
    name=$(basename "$f")
    case "$name" in
      *.so|*.so.*) so=$(readelf -d "$f" 2>/dev/null | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p'); name=${so:-$name} ;;
      *.dylib) so=$(otool -D "$f" 2>/dev/null | sed -n '2p'); [ -n "$so" ] && name=$(basename "$so") ;;
    esac
    cp "$f" "$STAGE/$name"
  done
case "$PLATFORM" in
  # Import libraries by path: with `-static` the linker would only look for lib*.a.
  win-x64) LIBS=("$WORK/build/src/libwhisper.dll.a" "$WORK/build/ggml/src/libggml.dll.a" "$WORK/build/ggml/src/libggml-base.dll.a") ;;
  *)       LIBS=(-L"$WORK/build/src" -L"$WORK/build/ggml/src" -lwhisper -lggml -lggml-base) ;;
esac
"$CXX" -O2 -std=c++17 -I"$WSRC/include" -I"$WSRC/ggml/include" "$HERE/flown6-whisper.cpp" \
  "${LIBS[@]}" "${LINK[@]}" -o "$STAGE/$EXE"
case "$PLATFORM" in
  win-x64) "$HOST-strip" "$STAGE"/*.exe "$STAGE"/*.dll ;;
  linux-*) strip "$STAGE/$EXE" "$STAGE"/*.so* ;;
esac

cp "$WSRC/LICENSE" "$STAGE/LICENSE"
echo "$VERSION" >"$STAGE/VERSION"
{
  echo "flown6-whisper with whisper.cpp $VERSION for $PLATFORM, built for FLOW (ADR 0084)"
  echo "cmake ${COMMON[*]} ${PLAT[*]}"
  echo "compiler: $("$CXX" --version | head -1)"
} >"$STAGE/BUILD.txt"

if [ "$PLATFORM" = win-x64 ]; then
  # Only Windows system DLLs, the libraries of this folder and the Vulkan loader of the driver.
  bad=$(for f in "$STAGE"/*.exe "$STAGE"/*.dll; do "$HOST-objdump" -p "$f" | awk '/DLL Name:/ {print $3}'; done \
        | sort -fu | grep -Eiv '^(kernel32|advapi32|msvcrt|user32|ole32|shell32|ws2_32|bcrypt|api-ms-win-.*|vulkan-1|libwhisper|ggml.*)\.dll$' || true)
  [ -z "$bad" ] || { echo "unexpected DLL imports: $bad" >&2; exit 1; }
fi

rm -rf "$OUT"
mv "$STAGE" "$OUT"
ls -la "$OUT"
