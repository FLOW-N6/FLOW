# Whisper helper (ADR 0084)

`flown6-whisper` runs Whisper with [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (MIT) for
FLOW's local transcription, on the graphics card where there is one (Vulkan on Windows and Linux,
Metal on macOS) and on the CPU otherwise. FLOW starts it as a separate process and talks to it on
stdin/stdout (protocol at the top of `flown6-whisper.cpp`); the decisions (pieces, language gate,
fallback) stay in `crates/flown6-ai/src/local/pipeline.rs`.

| File | Purpose |
|---|---|
| `flown6-whisper.cpp` | the helper (C++17, uses only the public API of whisper.cpp and ggml) |
| `build-whisper.sh` | builds helper, whisper.cpp and the ggml backends for `win-x64`, `linux-x64`, `linux-arm64`, `macos` |
| `vulkan-1.def` | exports of the Vulkan loader, for the MinGW import library (Windows cross build) |

```sh
desktop/build.sh whisper win-x64      # in the build image → target/whisper-cache/<version>/win-x64
desktop/build.sh whisper linux-x64
packaging/whisper/build-whisper.sh "$(python3 tools/fetch_whisper.py)" out macos   # on a Mac
```

The result is the folder FLOW ships as `whisper/` next to its programs. Source: the unmodified
whisper.cpp tree in the crate `whisper-rs-sys` (pinned in `tools/fetch_whisper.py`).
