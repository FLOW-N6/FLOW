# ADR 0084: Graphics card – where it helps; video decoding and transcription use it automatically

Status: accepted, implemented (2026-11-25/26) · extends: 0041 (filmstrip), 0071 (AI), 0074
(ffmpeg), 0080 (embeddings)

## Context

Question: which work of FLOW would become faster on a graphics card (GPU), and can FLOW use one
automatically, with cards of all vendors (AMD, Intel, NVIDIA, Apple)?

A GPU pays off for work that is massively parallel arithmetic on data that is already in memory.
It does not pay off where reading the data (disk, SQLite) or a sequential chain dominates, or where
the CPU already has special instructions. Survey of the code:

| Work | Where | GPU? | Why |
|---|---|---|---|
| Video thumbnails and filmstrips (decoding H.264/HEVC/VP9/AV1) | `flown6-engine/src/preview.rs` | **yes** | every card has a fixed-function video decoder; 4K HEVC from phones costs the CPU 0.5–2 s per frame chain with one thread |
| Transcription (Whisper), translation (MADLAD) locally | `flown6-ai/src/local` (candle) | **yes, large** (15–60×) | matrix arithmetic; see "Not done yet" |
| Embeddings of texts/images | `flown6-ai/src/embed.rs` | already | computed by the service (LM Studio, vLLM, AI node), which uses its own GPU |
| Agent search / LLM | external service | already | same |
| Similarity search over `case.vectors` | `flown6-case/src/vectors.rs` | no | int8 dot products of 1 M × 512 are ~0.1 s on the CPU; reading the vectors out of SQLite dominates. If it ever matters: parallel scan or a vector file next to it, not a GPU |
| Hashes (MD5/SHA-1/SHA-256) of files and images | engine, acquire | no | streaming per file, bound by the disk; SHA extensions/AVX on the CPU exceed 1 GB/s per core |
| BitLocker/LUKS decryption (AES-XTS) | `flown6-image/src/crypt` | no | AES-NI is faster than the copy to the card and back |
| Carving, signatures, parsing, SQLite, full-text index | engine, case | no | branching code and I/O |
| Image thumbnails (JPEG/PNG), perceptual hash | `flown6-case/src/thumb.rs` | no | small images, decode+resize below a millisecond each; transfer would cost more |
| PDF first page | pdfium | no | pdfium renders on the CPU, one page |
| Map, gallery, video in the viewer | browser | already | the browser (WebGL in MapLibre, image/video decoding) uses the card itself |

Password recovery (dictionary/brute force, the classic GPU task) is not a function of FLOW;
known passwords and keys are used as given.

## Decision

### 1. Video decoding on the graphics card, automatic (implemented)

`preview/gpu.rs`: ffmpeg decodes large videos on the card when there is a usable one.

- **Detection once per process:** the methods of this system in a fixed order – Windows `d3d11va`,
  `cuda`, `dxva2`; Linux `cuda`, `vaapi`, `vulkan`; macOS `videotoolbox` – must be listed by
  `ffmpeg -hwaccels` and a device must be creatable (`-init_hw_device`). Software renderers
  (llvmpipe/lavapipe, Microsoft Basic Render Driver) do not count. `d3d11va`, `vaapi`, `vulkan` and
  `videotoolbox` are vendor-neutral, so AMD, Intel and NVIDIA are covered without a vendor SDK.
- **Only where it is faster:** videos of at least 1920 × 1080 (`ffmpeg -i` already runs for the
  duration of the filmstrip; it now also gives the size, before the first frame). Opening the
  device costs about 200 ms per call; small messenger clips are faster on the CPU (see the
  measurement below).
- **Card and CPU in parallel:** at most 4 calls at a time on the card (`FLOWN6_GPU_SLOTS`), all
  others decode on the CPU at once instead of waiting. A card has one decoder unit; on many-core
  machines the CPU workers would otherwise be idle.
- **Fallback:** a call on the card that gives no image is repeated on the CPU. If the CPU then
  gives an image, that counts as a failure of the card; after 5 failures in a row the card is no
  longer used in this process (unsupported profile such as 4:2:2 10 bit, driver problem).
- **Frames back to the CPU:** decoded frames come back to main memory (no `-hwaccel_output_format`),
  the filters (`thumbnail`, `scale`) and the JPEG of FLOW stay as they are. Hardware decoders
  follow the codec standard; measured on AMD the PNG and JPEG are byte-identical to the CPU.
  Other drivers may deviate in single pixels. Thumbnails are display aids – file, hash and evidence are untouched.
- **Recorded:** `meta.preview_tools` says e.g. `ffmpeg 7.1 (GPU d3d11va: AMD Radeon …)`, so the
  report shows that the card was used.
- **Switch off / force:** `FLOWN6_GPU=off` (also `0`, `cpu`), or a method name (`FLOWN6_GPU=vaapi`).
  `FLOWN6_GPU_MIN_PIXELS` changes the size limit (measurements). No setting in the UI: there is
  nothing the user has to decide.
- HEIC photos stay on the CPU: they are decoded as single small tiles or thumbnail items, where
  opening the device costs more than it saves.
- **Own LGPL ffmpeg build** (ADR 0074, `packaging/ffmpeg/build-ffmpeg.sh`): now with
  `--enable-d3d11va --enable-dxva2` – only Windows system interfaces, no external library, the
  licence stays LGPL 2.1+. The Gyan build offered for download already contains them.

### 2. Transcription with whisper.cpp on the graphics card (implemented 2026-11-26, option b)

candle (ADR 0071) supports only CUDA (NVIDIA) and Metal (Apple); the released packages are built
without either, so `device: auto` always computes on the CPU. Options:

- **a) CUDA package for NVIDIA** – candle as it is, `auto` already picks the card. Needs the CUDA
  toolkit in the release job and the CUDA runtime (cuBLAS, NVRTC) on the target machine
  (several hundred MB); NVIDIA only.
- **b) whisper.cpp (ggml) for transcription** – Vulkan (AMD, Intel, NVIDIA on Windows/Linux),
  Metal, CUDA from one code base, also faster on the CPU. Costs: a C/C++ dependency in the cross
  build, GGML instead of safetensors models, translation (MADLAD/T5) stays on candle.
- **c) as now:** a machine with a card serves as AI node (ADR 0071) or a service is used.

**Spike for b) (2026-11-26):** whisper.cpp 1.8.3 (the copy in the `whisper-rs-sys` 0.15 crate)
cross-compiles for Windows in the existing build image with Vulkan. Only `cmake`, `glslc` and the
Vulkan headers are needed in addition (headers in their own directory, otherwise glibc headers leak
into the MinGW build), plus an import library for `vulkan-1.dll` made with `dlltool` from its
exports. The test program is 61 MB, static, and imports only Windows DLLs and `vulkan-1.dll`.
Measured on the machine of the measurement above, model `ggml-large-v3-turbo` (f16), 228 s of
German speech, greedy:

| | Time | Speed |
|---|---|---|
| Vulkan (Radeon 8060S, found automatically) | 21.1 s (+3.5 s loading) | 10.8× real time |
| CPU, 16 threads | 194.9 s | 1.2× |
| CPU, 8 threads | 268.7 s | 0.8× |

The text with and without card is the same except for two words in a hard passage. Open
for the integration: `vulkan-1.dll` must not be a hard import (a machine without a Vulkan driver
would not start the program) – ggml can load its backends as DLLs (`GGML_BACKEND_DL`); models in
GGML format instead of safetensors (catalog in `flown6-ai/src/catalog.rs`); Linux build (Vulkan via
Mesa) and macOS (Metal) not yet tried.


**Implementation:**

- **Helper process `flown6-whisper`** (`packaging/whisper/flown6-whisper.cpp`, ~300 lines C++): loads
  one model once and answers two requests on stdin/stdout – "detect language" and "decode at
  temperature t" (JSON line + f32 samples). A crash of a graphics driver ends only the helper;
  FLOW starts a new one for the next recording. FLOW's Rust build needs no C++ toolchain.
- **Backends loaded at run time** (`GGML_BACKEND_DL`): ggml's CPU backend in all x86 variants (the
  best for the CPU is chosen, AVX-512 on Zen 4/5) and Vulkan (Windows/Linux) or Metal (macOS) as
  separate libraries in `whisper/`. Without a Vulkan driver `ggml-vulkan` is not loaded – computed
  on the CPU; a software Vulkan device (llvmpipe) is not counted as a graphics card.
- **Same decisions for both engines:** pieces, language gate, temperature fallback (0 / 0.4 / 0.8),
  thresholds and flags moved out of the candle code into `local/pipeline.rs`; candle and
  whisper.cpp only compute (`Recognizer`). Sampling with t > 0 runs on a fresh whisper.cpp state,
  so the same input gives the same text.
- **Threads:** half the logical processors, at most 16 – ggml slows down sharply with more threads
  than physical cores (measured: 32 threads 134 s, 16 threads 22 s for the same 20 s piece).
- **Models:** the catalog entries of Whisper now download the GGML files of the whisper.cpp project
  (`ggerganov/whisper.cpp`, MIT, same ids). Models installed before (safetensors, engine
  `whisper`) keep running with candle; translation (MADLAD/T5) stays with candle.
- **Device setting:** `cpu` keeps the graphics card out; every other value lets the helper choose.
  The provenance of every transcript names engine and device
  (`"engine": "whisper.cpp 1.8.3", "device": "Vulkan0: AMD Radeon …"`).
- **Build:** `packaging/whisper/build-whisper.sh <source> <out> win-x64|linux-x64|linux-arm64|macos`;
  locally `desktop/build.sh whisper [platform]` in the build image (now with cmake, ninja, glslc,
  Vulkan headers). Source: the whisper.cpp tree vendored unchanged in the crate `whisper-rs-sys`
  0.15.0, pinned by its crates.io checksum (`tools/fetch_whisper.py`, also taken from the local
  Cargo cache). Windows: MinGW cross build with an import library for `vulkan-1.dll` made from
  `packaging/whisper/vulkan-1.def`; runtime linked statically, only Windows DLLs, the own libraries
  and the Vulkan loader of the driver are imported (checked by the script).
- **Packages:** folder `whisper/` next to the programs (`tools/package_portable.py --whisper`,
  `tools/package_macos.py --whisper` in `Contents/MacOS/whisper`), licence text in
  THIRD_PARTY_LICENSES. Release: Windows helper in a separate Ubuntu job (MinGW), Linux on the
  runner, macOS with Metal. The Linux job falls back to a package without the helper (warning) if
  the old Ubuntu of that job cannot build it – not proven in CI yet.
- `FLOWN6_WHISPER` = path of the helper (tests, own builds).

**Measured through FLOW** (`flowN6 ai transcribe`, Windows, same machine and recording, 228 s,
model large-v3 turbo, `--language de`): graphics card **26.9 s** including loading the model,
CPU 151 s – **5.6×**; the text of both runs is word for word the same.

## Consequences

- Processing cases with many large phone videos gets faster and leaves CPU time for parsing; on
  machines without a usable card nothing changes (one detection call per run, < 1 s).
- Thumbnails of the same video may differ in single pixels between a run with and without card.
- Detection works without an input (`ffmpeg -init_hw_device <m>=g` stops at the usage note after
  creating the device): the own LGPL build has no `lavfi`. In WSL only a software Vulkan device
  exists, which is correctly rejected. Not tested yet: `cuda` on NVIDIA, `vaapi` on Linux, macOS.
- whisper.cpp tested on Windows with an AMD card (Vulkan) and on Linux without a card (CPU,
  WSL). Not tested: NVIDIA/Intel cards, Linux with a real Vulkan driver, macOS/Metal, the CI
  builds of the release workflow.
- If FLOW is killed while the helper decodes, the helper finishes the current piece, then sees the
  closed input and ends (at most one piece of CPU time).

## Measurement (2026-11-26)

Windows 11, AMD Ryzen AI Max+ PRO 395 with Radeon 8060S, own LGPL ffmpeg 9.0.2 with
`--enable-d3d11va`, exactly the calls of FLOW (`-threads 1`; "thumb" = `thumbnail=50` → PNG,
"still" = one filmstrip frame with `-ss 13.7` → JPEG), median of 3, synthetic `testsrc2` videos of
20 s, keyframe every 2 s:

| Video | thumb CPU | thumb GPU | still CPU | still GPU |
|---|---|---|---|---|
| 4K HEVC | 1.76 s | 0.88 s | 1.50 s | 0.80 s |
| 4K H.264 High (40 Mbit/s) | 2.68 s | 0.88 s | 1.83 s | 1.01 s |
| 4K H.264 ultrafast (no CABAC) | 1.07 s | 1.05 s | 0.72 s | 1.08 s |
| 1080p H.264 High | 0.67 s | 0.50 s | 0.68 s | 0.50 s |
| 1080p HEVC | 0.60 s | 0.51 s | 0.50 s | 0.47 s |
| 640×360 H.264 | 0.10 s | 0.29 s | 0.07 s | 0.32 s |

Hence the limit of 1080p. Output CPU vs. GPU byte-identical in every case.
