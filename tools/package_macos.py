#!/usr/bin/env python3
"""Assembles the macOS version as an app bundle FLOW.app (no installer); signing follows separately.

Run from the repo root on a Mac, after the build (cargo build --release for flowN6, flown6-pdfthumb
and the five desktop programs, npm run bundle in agent/):
  python3 tools/package_macos.py --apps desktop/target/release --cli target/release/flowN6 \\
      --pdfthumb target/release/flown6-pdfthumb --pdfium "$(python3 tools/fetch_pdfium.py --platform mac-arm64)" \\
      --node "$(python3 tools/fetch_node.py --platform darwin-arm64)" --out dist/FLOW-macos-arm64
  Without agent: --no-agent instead of --node/--agent-dist. Without pdfium: --no-pdfium.

Result (--out folder, zipped by the caller with `ditto -c -k --keepParent` after signing):
  FLOW.app/Contents/
    Info.plist
    MacOS/FLOW                      dashboard, the program the Finder starts; starts the others
    MacOS/FLOW-Explore, FLOW-Process, FLOW-Identify, FLOW-Acquire, flowN6, flown6-pdfthumb
    MacOS/whisper/                  Whisper helper with whisper.cpp/ggml (Metal), ADR 0084 (missing with --no-whisper)
    Frameworks/libpdfium.dylib      (missing with --no-pdfium)
    Resources/FLOW.icns
    Resources/catalog/              found via Contents/Resources (flown6-view: program_dirs)
    Resources/agent/                node (official, keeps its own signature) + agent bundle
    Resources/pdfium/               VERSION, LICENSE, licenses/ of the library
  README.txt, LICENSE, THIRD_PARTY_LICENSES

No portable.txt: a signed bundle must not be written to, so settings go to
~/Library/Application Support/flown6. No ffmpeg: from Homebrew (brew install ffmpeg); FLOW adds
/opt/homebrew/bin and /usr/local/bin to its PATH on macOS.

Signing (release.yml): Frameworks/libpdfium.dylib and every program in MacOS/ with
`codesign --options runtime --timestamp`, then the bundle; without a certificate the bundle is
signed ad hoc (`codesign -s -`), which Apple Silicon needs to run it at all.
"""
import argparse
import json
import os
import plistlib
import shutil
import struct
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from package_portable import (  # noqa: E402
    APPS, CATALOG_SKIP, check_agent, node_license, node_version, pdfium_text, tree, check_whisper, whisper_text)
from third_party_licenses import portable_text  # noqa: E402

BUNDLE_ID = "io.github.flow-n6.flow"

README = """FLOW for macOS
==============

FLOW.app contains five programs, no installation and no administrator rights (exception: FLOW
Acquire for access to storage media), no web server and no open port. Drag FLOW.app to
Applications (or anywhere) and open it.

  FLOW            Opens with FLOW.app: cases with key figures, running and finished processing
                  runs; starts the other programs (FLOW Process, FLOW Explore, FLOW Identify).
  FLOW Process    Run the catalog over an image, new case. No network.
  FLOW Explore    Open and view cases, reports. No network.
  FLOW Identify   An agent searches for artifacts the catalog does not know yet.
                  Network only at the chosen level.
  FLOW Acquire    Create a disk image of a storage medium. Needs root rights:
                  sudo /Applications/FLOW.app/Contents/MacOS/FLOW-Acquire

Requirements: macOS 11 or later, Apple Silicon or Intel (the matching download).
ffmpeg is not included (it decodes formats such as H.264, HEVC and AAC that are covered by patents
in some countries). FLOW uses it for thumbnails of videos and HEIC pictures, filmstrips and the
transcription of voice messages; everything else works without it. Install it with Homebrew
(brew install ffmpeg; FLOW finds it in /opt/homebrew/bin, /usr/local/bin or the PATH) or choose an
ffmpeg file in FLOW (settings menu → "ffmpeg …").

Settings and the list of recently opened cases: ~/Library/Application Support/flown6.
Cases (case.db, media, notes) always live in the case folder chosen when creating the case.

Command line: FLOW.app/Contents/MacOS/flowN6 --help
  e.g. ln -s /Applications/FLOW.app/Contents/MacOS/flowN6 /usr/local/bin/flowN6
  flowN6 run --image <image> --catalog /Applications/FLOW.app/Contents/Resources/catalog --out <case>/case.db

{agent}{unsigned}Licence: AGPL-3.0-or-later for code and catalog (LICENSE),
third-party components see THIRD_PARTY_LICENSES.
"""

README_AGENT = """FLOW Identify (like flowN6 contribute):
  Needs an API key for a language model or a local model. The agent lives in
  FLOW.app/Contents/Resources/agent (with its own Node.js runtime, no installation). Its network
  access is limited to the chosen level ("Local only" or "Model only"); everything else stays offline.

"""

README_UNSIGNED = """This build is not signed by a developer certificate. macOS then refuses the first start
("cannot be opened"). Either right-click FLOW.app → Open → Open, or remove the download mark:
  xattr -dr com.apple.quarantine FLOW.app

"""


def icns(png_paths):
    """Apple icon file from PNGs (types by edge length: 128 → ic07, 256 → ic08, 512 → ic09, 1024 → ic10)."""
    kinds = {128: b"ic07", 256: b"ic08", 512: b"ic09", 1024: b"ic10"}
    entries = []
    for p in png_paths:
        data = open(p, "rb").read()
        if data[:8] != b"\x89PNG\r\n\x1a\n":
            sys.exit(f"{p}: not a PNG")
        w, h = struct.unpack(">II", data[16:24])
        if w != h or w not in kinds:
            continue
        entries.append(kinds[w] + struct.pack(">I", len(data) + 8) + data)
    if not entries:
        sys.exit("no icon PNG with edge 128/256/512/1024")
    body = b"".join(sorted(entries))
    return b"icns" + struct.pack(">I", len(body) + 8) + body


def info_plist(version):
    return plistlib.dumps({
        "CFBundleName": "FLOW",
        "CFBundleDisplayName": "FLOW",
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleExecutable": "FLOW",
        "CFBundleIconFile": "FLOW",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "CFBundleInfoDictionaryVersion": "6.0",
        "LSMinimumSystemVersion": "11.0",
        "LSApplicationCategoryType": "public.app-category.utilities",
        "NSHighResolutionCapable": True,
        "NSHumanReadableCopyright": "AGPL-3.0-or-later",
        # Shown by macOS when FLOW opens images or cases in protected places.
        "NSDesktopFolderUsageDescription": "FLOW opens images and cases you choose on the desktop.",
        "NSDocumentsFolderUsageDescription": "FLOW opens images and cases you choose in Documents.",
        "NSDownloadsFolderUsageDescription": "FLOW opens images and cases you choose in Downloads.",
        "NSRemovableVolumesUsageDescription": "FLOW reads images and cases on removable drives.",
        "NSNetworkVolumesUsageDescription": "FLOW reads images and cases on network drives.",
    }, sort_keys=True)


def copy(src, dst, executable=False):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copyfile(src, dst)
    os.chmod(dst, 0o755 if executable else 0o644)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--apps", required=True, help="folder with flow-explore, flow-process, flow-identify, flow, flow-acquire")
    ap.add_argument("--cli", required=True, help="flowN6")
    ap.add_argument("--catalog", default="catalog")
    ap.add_argument("--agent-dist", default="agent/dist")
    ap.add_argument("--node", help="node from python3 tools/fetch_node.py --platform darwin-<arch>")
    ap.add_argument("--node-license")
    ap.add_argument("--node-version")
    ap.add_argument("--no-agent", action="store_true")
    ap.add_argument("--pdfthumb")
    ap.add_argument("--pdfium", help="folder from python3 tools/fetch_pdfium.py --platform mac-<arch>")
    ap.add_argument("--no-pdfium", action="store_true")
    ap.add_argument("--whisper", help="folder from packaging/whisper/build-whisper.sh … macos")
    ap.add_argument("--no-whisper", action="store_true")
    ap.add_argument("--icons", default="desktop/icons", help="folder with 128x128.png, 256x256.png, icon.png (512)")
    ap.add_argument("--version", help="default: version from desktop/tauri.conf.json")
    ap.add_argument("--unsigned", action="store_true", help="add the note on opening an unsigned app to README.txt")
    ap.add_argument("--out", required=True, help="folder for FLOW.app, README.txt, LICENSE, THIRD_PARTY_LICENSES")
    a = ap.parse_args()
    a.windows = False

    apps = {name: os.path.join(a.apps, cargo) for name, cargo in APPS.items()}
    for p in [*apps.values(), a.cli, "LICENSE", "desktop/THIRD_PARTY_LICENSES"]:
        if not os.path.isfile(p):
            sys.exit(f"File missing: {p}")
    if not os.path.isdir(os.path.join(a.catalog, "descriptions")):
        sys.exit(f"No catalog: {a.catalog}")
    if not a.no_agent:
        check_agent(a)
    if not a.no_pdfium:
        for p in (a.pdfthumb, a.pdfium and os.path.join(a.pdfium, "libpdfium.dylib"),
                  a.pdfium and os.path.join(a.pdfium, "LICENSE")):
            if not p or not os.path.isfile(p):
                sys.exit(f"pdfium missing: {p or '--pdfthumb/--pdfium not given'} (or --no-pdfium)")
    if not a.no_whisper:
        check_whisper(a)
    version = a.version or json.load(open("desktop/tauri.conf.json"))["version"]

    out = os.path.abspath(a.out)
    shutil.rmtree(out, ignore_errors=True)
    contents = os.path.join(out, "FLOW.app", "Contents")
    macos, res = os.path.join(contents, "MacOS"), os.path.join(contents, "Resources")
    os.makedirs(macos)
    os.makedirs(res)
    with open(os.path.join(contents, "Info.plist"), "wb") as f:
        f.write(info_plist(version))
    for name, exe in apps.items():
        copy(exe, os.path.join(macos, name), executable=True)
    copy(a.cli, os.path.join(macos, "flowN6"), executable=True)
    icons = [os.path.join(a.icons, n) for n in ("128x128.png", "256x256.png", "icon.png")]
    with open(os.path.join(res, "FLOW.icns"), "wb") as f:
        f.write(icns([p for p in icons if os.path.isfile(p)]))
    for src in tree(a.catalog, CATALOG_SKIP):
        copy(src, os.path.join(res, "catalog", os.path.relpath(src, a.catalog)))

    licenses = open("desktop/THIRD_PARTY_LICENSES", encoding="utf-8").read()
    if not a.no_pdfium:
        copy(a.pdfthumb, os.path.join(macos, "flown6-pdfthumb"), executable=True)
        copy(os.path.join(a.pdfium, "libpdfium.dylib"), os.path.join(contents, "Frameworks", "libpdfium.dylib"))
        for src in tree(a.pdfium):
            rel = os.path.relpath(src, a.pdfium)
            if rel not in ("libpdfium.dylib", "SOURCE"):
                copy(src, os.path.join(res, "pdfium", rel))
        licenses = pdfium_text(licenses, a.pdfium)
    if not a.no_whisper:
        # Next to the programs: flowN6 and FLOW-Process look for whisper/ next to themselves.
        for src in tree(a.whisper):
            rel = os.path.relpath(src, a.whisper)
            copy(src, os.path.join(macos, "whisper", rel),
                 executable=rel == "flown6-whisper" or rel.endswith(".dylib"))
        licenses = whisper_text(licenses, a.whisper)
    if not a.no_agent:
        copy(a.node, os.path.join(res, "agent", "node"), executable=True)
        for src in tree(a.agent_dist):
            copy(src, os.path.join(res, "agent", os.path.relpath(src, a.agent_dist)))
        licenses = portable_text(licenses, a.agent_dist, node_license(a), node_version(a))

    agent = "" if a.no_agent else README_AGENT
    with open(os.path.join(out, "README.txt"), "w", encoding="utf-8") as f:
        f.write(README.format(agent=agent, unsigned=README_UNSIGNED if a.unsigned else ""))
    shutil.copyfile("LICENSE", os.path.join(out, "LICENSE"))
    with open(os.path.join(out, "THIRD_PARTY_LICENSES"), "w", encoding="utf-8") as f:
        f.write(licenses)
    print(out)


if __name__ == "__main__":
    main()
