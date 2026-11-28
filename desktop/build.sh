#!/usr/bin/env bash
# Builds the five desktop programs in Docker (desktop/docker/Dockerfile) with the host's Rust toolchain.
# Each program is built with exactly one feature (ADR 0009, 0014, 0021).
#   desktop/build.sh linux            → desktop/target/release/{flow-explore,flow-process,flow-identify,flow,flow-acquire}
#   desktop/build.sh windows          → desktop/target/x86_64-pc-windows-gnu/release/{flow-explore,flow-process,flow-identify,flow,flow-acquire}.exe
#   desktop/build.sh ffmpeg           → target/ffmpeg-cache/<version>/win-x64/ (ffmpeg.exe + licences + source, ADR 0074)
#   desktop/build.sh whisper [<platform>] → target/whisper-cache/<version>/<platform>/ (Whisper helper, ADR 0084;
#                                       win-x64 default, linux-x64)
#   desktop/build.sh portable         → dist/FLOW-portable-windows-x64.zip (programs + CLI + catalog + agent), without
#                                       ffmpeg (FLOW offers it on request, ADR 0074); FLOWN6_BUNDLE_FFMPEG=1 adds
#                                       the self-built LGPL ffmpeg.exe with its source
#   desktop/build.sh linux-portable   → dist/FLOW-portable-linux-x64.tar.gz (programs + CLI + catalog + agent + pdfium),
#                                       then unpacked and self-tested under Xvfb
#   desktop/build.sh selftest         → start the Linux build on a virtual display (Xvfb) and check it
# Prerequisite: web/dist is built (cd web && npm ci && npm run build).
# `portable` additionally builds the agent bundle (agent/dist, with the host's node/npm) and fetches the
# pinned Node.js runtime for Windows (tools/fetch_node.py, cache target/node-cache/) and pdfium
# for document thumbnails (tools/fetch_pdfium.py, cache target/pdfium-cache/). Only the
# Rust builds run in Docker; bundling, download and packaging run on the host.
# On Windows/macOS without Docker: `cargo build --release --manifest-path desktop/Cargo.toml`.
set -euo pipefail
cd "$(dirname "$0")/.."
REPO=$PWD
IMAGE=flown6-desktop-build:trixie
RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
[ -f web/dist/index.html ] || { echo "web/dist is missing – first run: (cd web && npm ci && npm run build)" >&2; exit 1; }
# Rebuild the image whenever the Dockerfile changes (label = its hash).
DOCKERFILE_HASH=$(sha256sum desktop/docker/Dockerfile | cut -c1-16)
if [ "$(docker image inspect --format '{{ index .Config.Labels "dockerfile" }}' "$IMAGE" 2>/dev/null)" != "$DOCKERFILE_HASH" ]; then
  docker build --label dockerfile="$DOCKERFILE_HASH" -t "$IMAGE" desktop/docker
fi

# Command to build all programs; $1: additional cargo arguments.
build_apps() {
  for app in viewer:flow-explore processing:flow-process analyse:flow-identify flow:flow imager:flow-acquire; do
    echo "cargo build --release --locked --manifest-path desktop/Cargo.toml --features ${app%%:*} --bin ${app##*:} ${1:-}"
  done
}

# Output folder of the Whisper helper for platform $1 (version from the pinned source).
whisper_out() {
  local src
  src=$(python3 tools/fetch_whisper.py)
  echo "target/whisper-cache/$(sed -n 's/^project("whisper.cpp" VERSION \([0-9.]*\)).*/\1/p' "$src/CMakeLists.txt")/$1"
}

run() {
  docker run --rm -u "$(id -u):$(id -g)" \
    -e HOME=/tmp -e RUSTUP_HOME=/rustup -e CARGO_HOME=/cargo -e PATH=/cargo/bin:/usr/local/bin:/usr/bin:/bin \
    -v "$RUSTUP_HOME:/rustup" -v "$CARGO_HOME:/cargo" -v "$REPO:$REPO" -w "$REPO" "$IMAGE" bash -euo pipefail -c "$1"
}

case "${1:-linux}" in
  linux)
    run "$(build_apps)"
    ls -la desktop/target/release/{flow-explore,flow-process,flow-identify,flow,flow-acquire} ;;
  windows)
    rustup target list --installed | grep -q x86_64-pc-windows-gnu || rustup target add x86_64-pc-windows-gnu
    run "$(build_apps "--target x86_64-pc-windows-gnu")
         cargo build --release --locked -p flown6-cli -p flown6-pdfthumb --target x86_64-pc-windows-gnu"
    ls -la desktop/target/x86_64-pc-windows-gnu/release/{flow-explore,flow-process,flow-identify,flow,flow-acquire}.exe target/x86_64-pc-windows-gnu/release/{flowN6,flown6-pdfthumb}.exe ;;
  ffmpeg)
    # Built once per version/script/image; the marker holds the hash of all inputs.
    src=$(python3 tools/fetch_ffmpeg.py)
    out=target/ffmpeg-cache/$(cat "$src/FFMPEG_VERSION" | tr -d '\n')/win-x64
    inputs=$(cat "$src"/*.tar.* packaging/ffmpeg/build-ffmpeg.sh packaging/ffmpeg/README.txt.in desktop/docker/Dockerfile | sha256sum | cut -c1-64)
    if [ -f "$out/ffmpeg.exe" ] && [ "$(cat "$out.inputs" 2>/dev/null)" = "$inputs" ]; then
      echo "$out (cached)"
    else
      run "packaging/ffmpeg/build-ffmpeg.sh '$src' '$out'"
      echo "$inputs" >"$out.inputs"
    fi ;;
  whisper)
    # Whisper helper (ADR 0084) for ${2:-win-x64}; built once per source/script/image.
    platform=${2:-win-x64}
    src=$(python3 tools/fetch_whisper.py)
    out=$(whisper_out "$platform")
    inputs=$( (cat "$src/CMakeLists.txt" packaging/whisper/* desktop/docker/Dockerfile; echo "$platform") | sha256sum | cut -c1-64)
    if [ -f "$out/VERSION" ] && [ "$(cat "$out.inputs" 2>/dev/null)" = "$inputs" ]; then
      echo "$out (cached)"
    else
      run "packaging/whisper/build-whisper.sh '$src' '$out' '$platform'"
      echo "$inputs" >"$out.inputs"
    fi ;;
  portable)
    "$0" windows
    "$0" whisper win-x64
    ffmpeg_args=(--no-ffmpeg)
    if [ "${FLOWN6_BUNDLE_FFMPEG:-0}" = 1 ]; then
      "$0" ffmpeg
      ffmpeg_args=(--ffmpeg "target/ffmpeg-cache/$(tr -d '\n' <"$(python3 tools/fetch_ffmpeg.py)/FFMPEG_VERSION")/win-x64")
    fi
    (cd agent && npm ci --no-audit --no-fund && npm run bundle)
    node_exe=$(python3 tools/fetch_node.py)
    pdfium_dir=$(python3 tools/fetch_pdfium.py --platform win-x64)
    python3 tools/third_party_licenses.py --desktop
    python3 tools/package_portable.py \
      --apps desktop/target/x86_64-pc-windows-gnu/release \
      --cli target/x86_64-pc-windows-gnu/release/flowN6.exe \
      --agent-dist agent/dist --node "$node_exe" \
      --pdfthumb target/x86_64-pc-windows-gnu/release/flown6-pdfthumb.exe --pdfium "$pdfium_dir" \
      "${ffmpeg_args[@]}" \
      --whisper "$(whisper_out win-x64)" \
      --out dist/FLOW-portable-windows-x64.zip ;;
  linux-portable)
    # glibc of the build image (Debian trixie) is the minimum on the target; releases build on an
    # older Ubuntu (.github/workflows/release.yml).
    run "$(build_apps)
         cargo build --release --locked -p flown6-cli -p flown6-pdfthumb"
    "$0" whisper linux-x64
    (cd agent && npm ci --no-audit --no-fund && npm run bundle)
    node_bin=$(python3 tools/fetch_node.py --platform linux-x64)
    pdfium_dir=$(python3 tools/fetch_pdfium.py --platform linux-x64)
    python3 tools/third_party_licenses.py --desktop
    python3 tools/package_portable.py \
      --apps desktop/target/release --cli target/release/flowN6 \
      --agent-dist agent/dist --node "$node_bin" \
      --pdfthumb target/release/flown6-pdfthumb --pdfium "$pdfium_dir" \
      --whisper "$(whisper_out linux-x64)" \
      --no-ffmpeg --out dist/FLOW-portable-linux-x64.tar.gz
    # Self-test of the unpacked package: the programs as shipped, with the catalog found next to them.
    # Run from the unpacked folder so that ./catalog of the repo is not picked up instead.
    run "repo=\$PWD; out=\$(mktemp -d); tar -xzf dist/FLOW-portable-linux-x64.tar.gz -C \$out; F=\$out/FLOW; cd \$out
         \$F/flowN6 --version
         \$F/flown6-pdfthumb --version
         \$F/whisper/flown6-whisper --version
         \$F/agent/node --version
         xvfb-run -a -s '-screen 0 1360x860x24' \$F/FLOW-Process --self-test \$out/p --self-test-image \$repo/catalog/fixtures/com.example.chat/14.3.2 || true
         cat \$out/p; grep -q '^ok' \$out/p
         xvfb-run -a -s '-screen 0 1360x860x24' \$F/FLOW-Explore \$out/p.case/case.db --self-test \$out/v || true
         cat \$out/v; grep -q '^ok' \$out/v
         xvfb-run -a -s '-screen 0 1360x860x24' \$F/FLOW-Identify --self-test \$out/a || true
         cat \$out/a; grep -q '^ok' \$out/a
         xvfb-run -a -s '-screen 0 1360x860x24' \$F/FLOW --self-test \$out/h || true
         cat \$out/h; grep -q '^ok' \$out/h
         rm -rf \$out" ;;
  selftest)
    run "$(build_apps)
         out=\$(mktemp -d)
         r=desktop/target/release
         xvfb-run -a -s '-screen 0 1360x860x24' \$r/flow-process --catalog catalog --self-test \"\$out/p\" --self-test-image catalog/fixtures/com.example.chat/14.3.2 || true
         cat \"\$out/p\"; grep -q '^ok' \"\$out/p\"
         xvfb-run -a -s '-screen 0 1360x860x24' \$r/flow-explore \"\$out/p.case/case.db\" --catalog catalog --self-test \"\$out/v\" || true
         cat \"\$out/v\"; grep -q '^ok' \"\$out/v\"
         xvfb-run -a -s '-screen 0 1360x860x24' \$r/flow-identify --catalog catalog --self-test \"\$out/a\" || true
         cat \"\$out/a\"; grep -q '^ok' \"\$out/a\"
         xvfb-run -a -s '-screen 0 1360x860x24' \$r/flow --catalog catalog --self-test \"\$out/h\" || true
         cat \"\$out/h\"; grep -q '^ok' \"\$out/h\"
         if grep -qs 'Chat messages' \"\$out/v.downloads\"/*.csv; then echo 'Download: ok'
         else echo 'Note: download not triggered under WebKitGTK (known limitation, Windows ok)'; fi" ;;
  *) echo "Usage: desktop/build.sh linux|windows|ffmpeg|whisper [win-x64|linux-x64]|portable|linux-portable|selftest" >&2; exit 1 ;;
esac
