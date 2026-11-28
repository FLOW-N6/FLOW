# Build environment for the desktop app: Linux build (WebKitGTK) plus Windows cross build (MinGW),
# Xvfb for the self-test, nasm for the ffmpeg.exe build (packaging/ffmpeg/build-ffmpeg.sh), cmake/
# ninja/glslc/Vulkan headers for the whisper.cpp helper (packaging/whisper/build-whisper.sh). The Rust
# toolchain comes from the host (rust-toolchain.toml applies), see desktop/build.sh.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config file ca-certificates \
      libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev libgtk-3-dev librsvg2-dev \
      mingw-w64 nasm \
      cmake ninja-build glslc libvulkan-dev \
      xvfb xauth x11-apps imagemagick dbus-x11 \
    && rm -rf /var/lib/apt/lists/*
