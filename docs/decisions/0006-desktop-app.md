# 0006 – Desktop app with Tauri (portable, no port)

Date: 2026-10-29 · Status: accepted, extended by [ADR 0009](0009-three-programs.md)

## Context

The Viewer is a web UI behind an axum server on `127.0.0.1` (section 7). This lets
FLOW later move seamlessly into a server environment with a web UI. In corporate environments,
however, a local web server for a single-user application is frowned upon: open port,
firewall prompts, security scans. What is wanted is a self-contained, portable application without
a browser and without installation that uses the same UI.

## Decision

- **Tauri 2** (`desktop/`, crate `flown6-desktop`) with the system's web engine:
  WebView2 on Windows, WebKit on macOS, WebKitGTK on Linux.
- **No port:** the webview speaks the `flown6://` scheme. Its requests are answered
  in-process by `flown6_view::inproc::call` with the same router (`hub_router`) as server mode.
  Frontend, API and start page remain unchanged and run in three modes: desktop,
  locally in the browser and, in future, as a server.
- **Portable:** `portable.txt` next to the program redirects all user data to `flown6-data/`
  (`flown6_view::launcher::portable_dir`). An optionally bundled fixed-version WebView2 runtime in
  `WebView2/` is used via `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER`. Delivery is a ZIP
  (`tools/package_portable.py`), not an installer.
- **Separate Cargo workspace** with its own lockfile and its own `desktop/THIRD_PARTY_LICENSES`. The
  main workspace and its CI need no GUI libraries.
- **No Tauri plugins, no IPC, no `withGlobalTauri`:** the frontend does not know about Tauri.
  File selection, downloads and everything else go through the HTTP API, as in the browser.
- **Builds:** releases are built by a Windows runner with MSVC (WebView2 loader statically linked). From
  Linux, builds use MinGW in Docker (`desktop/build.sh`). In that case `WebView2Loader.dll`
  from `webview2-com-sys` sits next to the program. We do not use the MSVC cross build via `xwin`,
  because it requires accepting the Microsoft license for Visual Studio/Windows SDK.

## Trade-offs

| | Tauri | Electron |
|---|---|---|
| Backend | Rust in the same process (our crates directly) | Node; Rust only as a side process, again with a port or stdio bridge |
| Size | approx. 18 MB (Windows exe) | approx. 150–250 MB (own Chromium) |
| Engine | system (WebView2 preinstalled, controllable via GPO) | bundled Chromium |
| Port | none | needed, or rework |

Wails (Go) does not fit the Rust codebase. Neutralino is not widely used. Native toolkits
(egui, Slint) would give up the web UI and with it the path to a server.

## Dependencies

`tauri` 2.x and `tauri-build` 2.x (MIT OR Apache-2.0) with their tree (tao, wry, webview2-com,
webkit2gtk-rs, objc2 …). All licenses are on the allow list
(`tools/third_party_licenses.py --desktop`). `reqwest` appears in the Cargo metadata but is
not compiled on any desktop platform (`cargo tree -i reqwest` empty). Rule 2 therefore remains
satisfied: network code exists only in `flown6-contrib`, and the desktop app does not depend on it.
The WebView2 loader comes from the Microsoft WebView2 SDK and is under its license (note in
`desktop/THIRD_PARTY_LICENSES`; part of the legal review).

## Consequences

- CI job `desktop` (Linux with Xvfb, Windows with WebView2): fmt, clippy, tests, release build and
  self-test with a complete analysis in a hidden window.
- Release job `desktop-windows`: signed portable ZIP with app, CLI and catalog.
- Known limitations:
  - Under WebKitGTK (Linux), downloads do not trigger.
  - Responses are loaded fully into memory (limit 1 GB); large videos are delivered in chunks via
    range requests.
  - There is no `.app` bundle for macOS yet; that would need the Tauri bundler and
    notarization.
