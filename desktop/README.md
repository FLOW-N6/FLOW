# FLOW Desktop (portable)

Five programs with the same UI as `flowN6 view --app …`, each in its own window instead of the
browser. **No web server, no open port, no installation.** Network only in the agent of
`FLOW Identify`, at the chosen level. Why separate programs:
[ADR 0009](../docs/decisions/0009-three-programs.md), FLOW: [ADR 0014](../docs/decisions/0014-flow.md),
FLOW Acquire: [ADR 0021](../docs/decisions/0021-creating-disk-images.md).

| Program | Task | Cargo |
|---|---|---|
| `FLOW-Process` | Image → catalog → new case, then "Open in FLOW Explore" | `--features processing --bin flow-process` |
| `FLOW-Explore` | The viewer: open and view cases, reports | `--features viewer --bin flow-explore` |
| `FLOW Identify` (`FLOW-Identify.exe`) | Agentic search for unsupported artifacts, starts `flowN6 contribute` | `--features analyse --bin flow-identify` |
| `FLOW` | Dashboard: cases (read-only), running and finished runs, launches the other programs | `--features flow --bin flow` |
| `FLOW-Acquire` | Create a disk image of a storage medium (also as a section in FLOW); on Windows with administrator rights | `--features imager --bin flow-acquire` |

Each program is built with exactly one feature and contains only its part of `flown6-view`.
All of them can run at the same time: each has its own webview folder; language and theme live in
`settings.json` and apply to the others on their next start.

## How it works

Each program is a Tauri 2 program. The window uses the operating system's web engine
(Windows: WebView2/Edge, macOS: WebKit, Linux: WebKitGTK). The window loads
`flown6://localhost/` (on Windows `http://flown6.localhost/`). These requests never leave the
process: a handler passes them directly to the router from `flown6-view`
(`flown6_view::inproc::call`). This is the same router that runs behind the server on
127.0.0.1 in browser mode. Frontend, API and case logic are identical; only the transport is new.

## Linux and macOS packages

- **Linux:** `desktop/build.sh linux-portable` → `dist/FLOW-portable-linux-x64.tar.gz`, the same
  folder as the Windows ZIP without `.exe` and without ffmpeg (from the distribution), then unpacked
  and self-tested under Xvfb. Built in the Debian trixie image, so the target needs glibc ≥ 2.41;
  releases build on Ubuntu 22.04 (glibc 2.35).
- **macOS:** `tools/package_macos.py` → `FLOW.app` with all programs in `Contents/MacOS`, catalog and
  agent in `Contents/Resources`, `libpdfium.dylib` in `Contents/Frameworks`. No `portable.txt` (a
  signed bundle is never written to). Signing and notarization: `.github/workflows/release.yml`.

## Portable mode

The ZIP from `tools/package_portable.py` contains:

```
FLOW/
  FLOW-Explore.exe            open and view cases
  FLOW-Process.exe  new case from an image
  FLOW-Identify.exe        agentic artifact search
  FLOW.exe            overview: cases and runs, launches the other programs
  FLOW-Acquire.exe      create a disk image of a storage medium
  WebView2Loader.dll      only for MinGW builds (MSVC builds link the loader statically)
  flowN6.exe             command line, required for FLOW Identify
  flown6-pdfthumb.exe     renders the first page of PDFs for thumbnails (separate process, ADR 0029)
  pdfium/                 the matching pdfium library (pdfium.dll, VERSION, LICENSE, licenses/; version pinned)
  ffmpeg.exe, ffmpeg/     only with FLOWN6_BUNDLE_FFMPEG=1 (ADR 0074): self-built LGPL FFmpeg with licence texts
                          and complete source; by default FLOW offers ffmpeg on request instead
  catalog.zip             packed catalog (ADR 0093): descriptions, formats, schema; found automatically next
                          to the program and read without unpacking. No fixtures (their device paths are
                          too long for Windows); a folder catalog/ next to it takes precedence
  portable.txt            enables portable mode
  flown6-defaults.json    optional: default settings (language, theme …), ADR 0062
  agent/                  agent for FLOW Identify (`flowN6.exe contribute`), no installation
    node.exe              portable Node.js runtime (Windows x64, version pinned)
    runner/run-step.mjs   agent bundle from agent/dist (`npm run bundle`)
    package.json, prompts/, LICENSES.json
  README.txt, LICENSE, THIRD_PARTY_LICENSES
```

**Agent:** `agent/` contains the bundled agent program (`agent/dist`) and the official
Node.js runtime from nodejs.org. `tools/fetch_node.py` downloads `node.exe` of the version pinned
in that file, checks the SHA-256 against `SHASUMS256.txt` and against the pin in the repo and stores it in
`target/node-cache/`. The `THIRD_PARTY_LICENSES` in the ZIP extends those of the desktop app with the
npm packages of the bundle (`LICENSES.json`, same allow list) and the Node.js license (covering
V8, libuv, OpenSSL, ICU …). The agent has network access only at the chosen level ("Local only"
or "Model only"). With `--no-agent` the ZIP is built without `agent/`; FLOW Identify then shows
as unavailable. `node.exe` makes the ZIP about 35 MB larger
(about 94 MB unpacked).

As long as `portable.txt` sits next to the programs, settings, "recently opened" and the
webview data (`webview/<program>`) go to `flown6-data/` next to them, nothing into the user profile. This also applies
to `flowN6.exe view`. Cases always live in the chosen case folder.

**Shipping default settings** ([ADR 0062](../docs/decisions/0062-default-settings-next-to-the-program.md)):
If `flown6-defaults.json` sits next to the programs, its values apply to everyone who has not chosen
otherwise, e.g. `{ "lang": "de", "theme": "dark", "design": "carbon" }`. The easiest way is to
set everything once and choose "Overwrite default settings" in the settings menu. Without the
file FLOW starts in English.

**Portable case:** "Share …" in FLOW (or `flowN6 portable`) puts FLOW Explore, `portable.txt`
and a case with all media into a folder for sharing
([ADR 0032](../docs/decisions/0032-portable-case.md)). If `start-case.txt` sits next to FLOW Explore,
it opens the case named in it (path relative to the program) when started without a case file.

**WebView2:** On Windows 10 (current) and Windows 11 the runtime is preinstalled. For machines
without the runtime, Microsoft's "Fixed Version" can be unpacked into a folder `WebView2/` next to the
program (or passed with `--webview2 <folder>` when packaging). The app then
uses it without installing anything.

**Downloads** (CSV export, reports) go to the user's download folder; Explorer then shows the
file. On Linux (WebKitGTK) downloads are currently not triggered. Please use browser mode
(`flowN6 view`) there.

**Closing while something is running:** If a disk imaging, a processing run, a
live acquisition, a FLOW Identify session or a writing request (e.g. export) is still running, the
program asks before closing the window (system message box, text in the UI
language). Without a running job it closes immediately.

**One window per program:** FLOW, FLOW Acquire and FLOW Process each run only once. A second
start brings the running window to the front and exits; if it carries a case file or `--image`,
the running window passes that to the UI (event `flown6-handover`, FLOW Process
takes over the image). FLOW Explore and FLOW Identify may run several times (one window per case).

## Building

Prerequisite: `web/dist` is built (`cd web && npm ci && npm run build`).

| Target | Command |
|---|---|
| Windows, on Windows (MSVC, recommended for releases) | per program `cargo build --release --manifest-path desktop/Cargo.toml --features viewer --bin flow-explore` |
| Windows, from Linux/WSL (MinGW in Docker) | `desktop/build.sh windows` |
| Portable ZIP (Windows, from Linux/WSL) | `desktop/build.sh portable` → `dist/FLOW-portable-windows-x64.zip` (also builds `agent/dist` with the host's node/npm and fetches `node.exe`) |
| Linux | `desktop/build.sh linux` (Docker) or locally with `libwebkit2gtk-4.1-dev` |
| Self-test on Linux (Xvfb) | `desktop/build.sh selftest` |

`desktop/` is deliberately a separate Cargo workspace with its own `Cargo.lock`. That way
`cargo test --workspace` and the other CI jobs need no GUI libraries.

## Self-test

```
flow-process --catalog catalog --self-test p.txt --self-test-image <image>
flow-explore p.txt.case/case.db --catalog catalog --self-test v.txt
flow-identify --catalog catalog --self-test a.txt
flow --catalog catalog --self-test h.txt
```

`flow --node` (or `FLOW.exe --node`) starts FLOW as a node in network mode without
a window (ADR 0034; settings from `net.json`, pairing code with `flowN6 node code`).

The window stays invisible. A script checks in the webview: the UI is rendered, the API
responds, and the routes of the other programs are absent. With `--self-test-image`, FLOW Process does
a complete run including the media copy (case folder in `p.txt.case/`). With a case, FLOW Explore reads
artifacts and a thumbnail and downloads a CSV (`v.txt.downloads/`). The result is in the
result file (exit 0 only on `ok`); `theme=` shows the shared setting, which the test sets to `dark` on
the first run. FLOW reads programs, cases and runs. CI runs these four on
Linux and Windows (job `desktop`); `flow-acquire` is built and checked there (Clippy, tests)
but not started in the self-test.

Checked on 2026-10-30 on Windows 11 with WebView2 156 (portable ZIP, MinGW build): all three
self-tests, six rounds with three programs started simultaneously, "Open in FLOW Explore" with
a visible window.
