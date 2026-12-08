#!/usr/bin/env python3
"""Assembles the portable desktop version as a ZIP (no installer, no admin rights).

Run from the repo root, after the build (desktop/build.sh windows or cargo build):
  python3 tools/package_portable.py --apps desktop/target/x86_64-pc-windows-gnu/release \\
      [--cli target/x86_64-pc-windows-gnu/release/flowN6.exe] [--webview2 <fixed-version-runtime-folder>] \\
      --node "$(python3 tools/fetch_node.py)" [--agent-dist agent/dist] \\
      --pdfthumb target/x86_64-pc-windows-gnu/release/flown6-pdfthumb.exe \\
      --pdfium "$(python3 tools/fetch_pdfium.py --platform win-x64)" \\
      --ffmpeg target/ffmpeg-cache/<version>/win-x64 \\
      --out dist/FLOW-portable-windows-x64.zip
  Without agent (FLOW Identify then unavailable): --no-agent instead of --node/--agent-dist.
  Without pdfium (then no thumbnails for PDF): --no-pdfium instead of --pdfthumb/--pdfium.
  Without ffmpeg (then no thumbnails for videos/HEIC, no filmstrips, transcription only of WAV):
  --no-ffmpeg instead of --ffmpeg. The ffmpeg folder comes from `desktop/build.sh ffmpeg` (ADR 0074).

Contents (folder `FLOW/` in the ZIP):
  FLOW-Explore(.exe)       open and view cases (Tauri)
  FLOW-Process(.exe)    run the catalog over an image, new case (Tauri)
  FLOW-Identify(.exe)        agentic artifact search (Tauri, starts flowN6(.exe) contribute)
  FLOW(.exe)              dashboard: cases, runs, starts the other programs (Tauri)
  FLOW-Acquire(.exe)       create a disk image of a storage medium (Tauri)
  WebView2Loader.dll      only for MinGW builds (linked statically with MSVC)
  flowN6(.exe)            command line, optional (--cli), required for FLOW Identify
  WebView2/               optional: fixed WebView2 runtime for machines without an installed runtime
  flown6-pdfthumb(.exe)   renders the first page of PDFs for thumbnails (ADR 0029; missing with --no-pdfium)
  pdfium/                 the matching pdfium library (tools/fetch_pdfium.py, pinned): library, VERSION,
                          LICENSE, licenses/
  whisper/                Whisper helper flown6-whisper(.exe) with whisper.cpp/ggml and their backends
                          (ADR 0084; transcription on the graphics card via Vulkan/Metal; missing with
                          --no-whisper): from `desktop/build.sh whisper` / packaging/whisper/build-whisper.sh
  ffmpeg(.exe)            FFmpeg, LGPL 2.1+, built from source (ADR 0074; missing with --no-ffmpeg; Windows only)
  ffmpeg/                 its README.txt, BUILD.txt, licence texts and source/ (complete corresponding source)
  catalog.zip             packed catalog (ADR 0093): descriptions, formats and schema in one file, read
                          without unpacking; no fixtures, ground truth or verification packages (their
                          device paths are too long for Windows and a run does not need them)
  portable.txt            turns on portable mode (data in flown6-data/ next to it)
  agent/                  agent for `flowN6 contribute` (missing with --no-agent):
    node.exe              portable Node.js runtime (tools/fetch_node.py, pinned)
    runner/run-step.mjs, package.json, prompts/, LICENSES.json   from agent/dist (npm run bundle)
  README.txt, LICENSE, THIRD_PARTY_LICENSES
THIRD_PARTY_LICENSES = desktop/THIRD_PARTY_LICENSES, with the agent also the npm packages of the
bundle and the Node.js licence (tools/third_party_licenses.py: portable_text), with pdfium
also its licence text (complete with the bundled libraries: pdfium/LICENSE, pdfium/licenses/), with
ffmpeg the LGPL notice, IJG credit, the zlib licence and the full LGPL 2.1 text.
Entries are sorted and written with a fixed timestamp (reproducible ZIP).

Linux (and macOS without app bundles): the same folder `FLOW/` without `.exe`; with `--out …tar.gz`
a tar archive is written instead of a ZIP (keeps the executable bits for every unpacker).
  python3 tools/package_portable.py --apps desktop/target/release --cli target/release/flowN6 \\
      --node "$(python3 tools/fetch_node.py --platform linux-x64)" \\
      --pdfthumb target/release/flown6-pdfthumb --pdfium "$(python3 tools/fetch_pdfium.py --platform linux-x64)" \\
      --no-ffmpeg --out dist/FLOW-portable-linux-x64.tar.gz
"""
import argparse
import glob
import gzip
import os
import io
import sys
import tarfile
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from third_party_licenses import portable_text  # noqa: E402

FIXED_TIME = (2000, 1, 1, 0, 0, 0)
# name in the ZIP → name of the Cargo binary
APPS = {"FLOW-Explore": "flow-explore", "FLOW-Process": "flow-process", "FLOW-Identify": "flow-identify", "FLOW": "flow", "FLOW-Acquire": "flow-acquire"}
# Not shipped: only `validate` and the contribution flow need them, from a catalog folder.
CATALOG_SKIP = {"verification", "fixtures", "truth"}

PORTABLE_TXT = """This file turns on the portable mode of FLOW.

As long as it sits next to the programs, FLOW stores settings, the list of recently
opened cases and the data of the display window in the folder flown6-data/ next to the program –
nothing in the user profile. Delete it to use the user profile instead.

Cases (case.db, media, notes) always live in the case folder chosen when creating the case.
"""

README_TEXT = """FLOW – portable version
=======================

Five programs, no installation, no administrator rights (exception: FLOW-Acquire for
access to storage media), no web server and no open port. Each runs in its own window,
also at the same time; language and theme apply to all:

  FLOW{exe}                Overview for admin and lab workstations: cases with key figures, running and
                           finished processing runs; starts the other programs. No network.
                           Only reads cases, never writes into a case folder.

  FLOW-Process{exe}      Run the catalog over an image, new case. No network.
  FLOW-Explore{exe}         Open and view cases, reports. No network. Can start neither a run
                           nor the agent.
  FLOW-Identify{exe}          An agent searches for artifacts the catalog does not know yet.
                           Network only at the chosen level, see below.
  FLOW-Acquire{exe}         Create a disk image of a storage medium (also as a section in FLOW).
                           No network. {admin}

{requirement}
Getting started
  1. FLOW-Process: choose an image (E01, FFS as tar/zip, raw/dd, AFF4, VMDK/VHD(X)/QCOW2,
     iTunes or adb backup, folder), choose a case folder, "Start processing".
  2. Then "Open in FLOW Explore". Pictures are blurred at first (Settings → show).
  3. "Close case" in the settings menu of FLOW Explore returns to the case selection.
  4. Hand over a case: in FLOW under "Open case" click "Hand over …". This puts the case
     with all media and FLOW Explore into a new folder that runs without the image and without
     installation.

Command line (if included): flowN6{exe} --help
  flowN6{exe} run --image <image> --catalog catalog.zip --out <case>/case.db

{agent}Portable mode: see portable.txt. The catalog is the file catalog.zip and is found automatically;
it is read as it is, do not unpack it. A folder catalog/ next to the programs takes precedence
(e.g. a full catalog from the repository, needed for flowN6 validate).

Thumbnails for PDF (first page) are rendered by flown6-pdfthumb{exe} with the library in pdfium/,
separate from processing in a process of its own. If either is missing, processing runs
normally, just without thumbnails for PDF.
{ffmpeg}{whisper}
Licence: AGPL-3.0-or-later for code and catalog (LICENSE),
third-party components see THIRD_PARTY_LICENSES.
"""


README_FFMPEG = """
Thumbnails of videos and HEIC/HEIF pictures, video filmstrips and audio for transcription come from
ffmpeg{exe}, a separate program. This software uses code of FFmpeg licensed under the LGPLv2.1 (or
later); its complete source code is in ffmpeg/source/, licence, build details and notes in ffmpeg/.
FFmpeg is a trademark of Fabrice Bellard, originator of the FFmpeg project.
"""

REQUIREMENT_WINDOWS = """Requirement on Windows: Microsoft Edge WebView2 Runtime. It is preinstalled on Windows 10
(current) and Windows 11. If it is missing, either install the runtime or unpack Microsoft's
"Fixed Version" into the folder WebView2/ next to the program – FLOW then uses that one.
"""

REQUIREMENT_LINUX = """Requirements on Linux (x86-64 or ARM64, glibc): WebKitGTK 4.1 and GTK 3 for the windows, e.g.
  Debian/Ubuntu:  sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0
  Fedora:         sudo dnf install webkit2gtk4.1 gtk3
  Arch:           sudo pacman -S webkit2gtk-4.1 gtk3
Start a program from the unpacked folder, e.g. ./FLOW. The command line flowN6 needs neither.
"""

README_WHISPER = """
Transcription of voice messages on this machine (AI settings) runs in whisper/flown6-whisper{exe}
(whisper.cpp, MIT). It uses the graphics card by itself where there is one (Vulkan on Windows and
Linux: AMD, Intel, NVIDIA; Metal on macOS) and the CPU otherwise. Nothing to install.
"""

README_NO_FFMPEG = """
ffmpeg is not included. FLOW uses it for thumbnails of videos and HEIC pictures (e.g. iPhone photos),
video filmstrips and the transcription of voice messages; everything else works without it. It is
left out because it decodes formats such as H.264, HEVC and AAC that are covered by patents in some
countries. At the first start FLOW offers to set it up (settings menu → "ffmpeg …"): {how}
"""
README_NO_FFMPEG_WINDOWS = """download a
pinned build (checked against a fixed SHA-256) or choose an ffmpeg.exe or build ZIP you got elsewhere."""
README_NO_FFMPEG_LINUX = """choose an
ffmpeg file, or install it from the distribution (sudo apt install ffmpeg) – FLOW finds it in the PATH."""

README_AGENT = """FLOW Identify (FLOW-Identify{exe}, like flowN6{exe} contribute):
  Needs an API key for a language model or a local model. The agent lives in
  agent/ (with its own Node.js runtime, no installation). Its network access is limited to the
  chosen level ("Local only" or "Model only"); everything else stays offline.

"""

# required contents of agent/dist (npm run bundle in agent/)
AGENT_FILES = ["runner/run-step.mjs", "package.json", "LICENSES.json"]
AGENT_DIRS = ["prompts"]


def check_agent(a):
    """Check the agent bundle and node.exe; if something is missing, abort with a hint (unless --no-agent)."""
    hint = ("\n  Bundle: (cd agent && npm ci && npm run bundle)"
            "\n  Node:   --node \"$(python3 tools/fetch_node.py)\""
            "\n  Or package without the agent: --no-agent")
    missing = [os.path.join(a.agent_dist, f) for f in AGENT_FILES if not os.path.isfile(os.path.join(a.agent_dist, f))]
    missing += [os.path.join(a.agent_dist, d) + "/" for d in AGENT_DIRS if not os.path.isdir(os.path.join(a.agent_dist, d))]
    if not a.node:
        missing.append("--node <node.exe> not given")
    elif not os.path.isfile(a.node):
        missing.append(a.node)
    elif a.node.lower().endswith(".exe") != a.windows:
        missing.append(f"{a.node}: does not match the platform of the programs in {a.apps}")
    if a.node and not os.path.isfile(node_license(a)):
        missing.append(f"{node_license(a)} (Node.js licence, --node-license)")
    if missing:
        sys.exit("Agent missing:\n  " + "\n  ".join(missing) + hint)


PDFIUM_LIBS = ("pdfium.dll", "libpdfium.so", "libpdfium.dylib")


def check_pdfium(a):
    """Check the helper program and pdfium folder; if something is missing, abort with a hint (unless --no-pdfium)."""
    hint = ("\n  Helper:        cargo build --release -p flown6-pdfthumb [--target …]"
            "\n  pdfium:        --pdfium \"$(python3 tools/fetch_pdfium.py --platform win-x64)\""
            "\n  Or package without PDF thumbnails: --no-pdfium")
    missing = []
    if not a.pdfthumb:
        missing.append("--pdfthumb <flown6-pdfthumb(.exe)> not given")
    elif not os.path.isfile(a.pdfthumb):
        missing.append(a.pdfthumb)
    elif a.pdfthumb.lower().endswith(".exe") != a.windows:
        missing.append(f"{a.pdfthumb}: does not match the platform of the programs in {a.apps}")
    if not a.pdfium:
        missing.append("--pdfium <folder> not given")
    else:
        want = "pdfium.dll" if a.windows else None
        libs = [n for n in PDFIUM_LIBS if os.path.isfile(os.path.join(a.pdfium, n))]
        if not libs or (want and want not in libs):
            missing.append(f"{a.pdfium}: {want or 'pdfium library'} missing")
        for need in ("LICENSE", "VERSION"):
            if not os.path.isfile(os.path.join(a.pdfium, need)):
                missing.append(os.path.join(a.pdfium, need))
    if missing:
        sys.exit("pdfium missing:\n  " + "\n  ".join(missing) + hint)


def pdfium_text(base, pdfium_dir):
    """Licence file extended by pdfium (text from the archive, unchanged)."""
    version = open(os.path.join(pdfium_dir, "VERSION"), encoding="utf-8").read().split()
    doc = [base.rstrip(), "", "== pdfium (pdfium/, loaded by flown6-pdfthumb) ==", "",
           "Prebuilt library without V8/XFA from https://github.com/bblanchon/pdfium-binaries (unchanged),",
           "Source: https://pdfium.googlesource.com/pdfium/. Version: " + " ".join(version) + ".",
           "pdfium itself: BSD-3-Clause and Apache-2.0 (text below, pdfium/licenses/pdfium.txt).",
           "The prebuilt package: MIT (pdfium/LICENSE). The licence texts of the other bundled",
           "libraries (FreeType, ICU, libjpeg-turbo, OpenJPEG, libpng, libtiff, Little CMS, zlib, Abseil,",
           "AGG, fast_float, LLVM libc) are in pdfium/licenses/.", "",
           "-- Package (pdfium/LICENSE) --", "",
           open(os.path.join(pdfium_dir, "LICENSE"), encoding="utf-8", errors="replace").read().rstrip(), ""]
    own = os.path.join(pdfium_dir, "licenses", "pdfium.txt")
    if os.path.isfile(own):
        doc += ["-- pdfium (pdfium/licenses/pdfium.txt) --", "",
                open(own, encoding="utf-8", errors="replace").read().rstrip(), ""]
    return "\n".join(doc) + "\n"


FFMPEG_FILES = ("ffmpeg/README.txt", "ffmpeg/BUILD.txt", "ffmpeg/COPYING.LGPLv2.1", "ffmpeg/LICENSE.md",
                "ffmpeg/zlib-LICENSE.txt", "ffmpeg/source/build-ffmpeg.sh", "ffmpeg/source/Dockerfile")


def check_ffmpeg(a):
    """ffmpeg.exe only together with its licence texts and complete source; otherwise abort (unless --no-ffmpeg)."""
    hint = ("\n  Build:          desktop/build.sh ffmpeg   (→ target/ffmpeg-cache/<version>/win-x64)"
            "\n  Or package without ffmpeg: --no-ffmpeg")
    if not a.windows:
        sys.exit("--ffmpeg is only built for Windows; pass --no-ffmpeg (on Linux/macOS use the system ffmpeg)")
    if not a.ffmpeg:
        sys.exit("ffmpeg missing: --ffmpeg <folder> not given" + hint)
    missing = [p for p in ("ffmpeg.exe", *FFMPEG_FILES) if not os.path.isfile(os.path.join(a.ffmpeg, p))]
    src = os.path.join(a.ffmpeg, "ffmpeg", "source")
    tarballs = glob.glob(os.path.join(src, "ffmpeg-*.tar.xz")) + glob.glob(os.path.join(src, "zlib-*.tar.gz"))
    if len(tarballs) != 2:
        missing.append(f"{src}: ffmpeg-*.tar.xz and zlib-*.tar.gz (source code must ship with the binary)")
    if missing:
        sys.exit("ffmpeg incomplete:\n  " + "\n  ".join(missing) + hint)


def ffmpeg_text(base, ffmpeg_dir):
    """Licence file extended by FFmpeg: notice, IJG credit, zlib licence, LGPL 2.1 text."""
    d = os.path.join(ffmpeg_dir, "ffmpeg")
    read = lambda name: open(os.path.join(d, name), encoding="utf-8", errors="replace").read().rstrip()
    version = next((line.split()[1] for line in read("BUILD.txt").splitlines() if line.startswith("FFmpeg ")), "?")
    doc = [base.rstrip(), "", "== FFmpeg (ffmpeg.exe, ffmpeg/) ==", "",
           f"FFmpeg {version} (https://ffmpeg.org), built without changes from the official source release,",
           "without --enable-gpl, --enable-nonfree and --enable-version3. Run as a separate program.",
           "This software uses code of FFmpeg licensed under the LGPLv2.1 (or later); its complete source",
           "code is in ffmpeg/source/, how it was built in ffmpeg/BUILD.txt.",
           "This software is based in part on the work of the Independent JPEG Group.",
           "FFmpeg is a trademark of Fabrice Bellard, originator of the FFmpeg project.",
           "Statically linked into ffmpeg.exe: zlib (zlib licence, below).", "",
           "-- FFmpeg licence overview (ffmpeg/LICENSE.md) --", "", read("LICENSE.md"), "",
           "-- zlib (ffmpeg/zlib-LICENSE.txt) --", "", read("zlib-LICENSE.txt"), "",
           "-- GNU Lesser General Public License version 2.1 (ffmpeg/COPYING.LGPLv2.1) --", "",
           read("COPYING.LGPLv2.1"), ""]
    return "\n".join(doc) + "\n"


WHISPER_FILES = ("LICENSE", "VERSION", "BUILD.txt")


def check_whisper(a):
    """The Whisper helper folder with its libraries and licence; otherwise abort (unless --no-whisper)."""
    hint = ("\n  Build:          desktop/build.sh whisper   (→ target/whisper-cache/<version>/<platform>)"
            "\n  Or package without it (local transcription only with candle models): --no-whisper")
    if not a.whisper:
        sys.exit("Whisper helper missing: --whisper <folder> not given" + hint)
    exe = "flown6-whisper.exe" if a.windows else "flown6-whisper"
    missing = [p for p in (exe, *WHISPER_FILES) if not os.path.isfile(os.path.join(a.whisper, p))]
    libs = [n for n in os.listdir(a.whisper) if "ggml" in n] if os.path.isdir(a.whisper) else []
    if not any("ggml-cpu" in n for n in libs):
        missing.append(f"{a.whisper}: ggml CPU backend library")
    if missing:
        sys.exit("Whisper helper incomplete:\n  " + "\n  ".join(missing) + hint)


def whisper_text(base, whisper_dir):
    """Licence file extended by whisper.cpp/ggml (MIT)."""
    version = open(os.path.join(whisper_dir, "VERSION"), encoding="utf-8").read().strip()
    return "\n".join([base.rstrip(), "", "== whisper.cpp and ggml (whisper/) ==", "",
                      f"whisper.cpp {version} with ggml (https://github.com/ggml-org/whisper.cpp), built without",
                      "changes from the source vendored in the crate whisper-rs-sys (tools/fetch_whisper.py),",
                      "plus the helper packaging/whisper/flown6-whisper.cpp of FLOW. MIT licence:", "",
                      open(os.path.join(whisper_dir, "LICENSE"), encoding="utf-8", errors="replace").read().rstrip(), ""])


def node_license(a):
    return a.node_license or os.path.join(os.path.dirname(a.node), "LICENSE")


def node_version(a):
    """Version from VERSION next to node.exe (tools/fetch_node.py), otherwise --node-version."""
    if a.node_version:
        return a.node_version
    path = os.path.join(os.path.dirname(a.node), "VERSION")
    return open(path).read().strip() if os.path.isfile(path) else "(version unknown)"


class Archive:
    """ZIP or tar.gz (by the file name), entries with a fixed timestamp and fixed modes."""

    def __init__(self, path, crlf):
        self.tar = path.endswith((".tar.gz", ".tgz"))
        # Text files with CRLF only for Windows readers.
        self.crlf = crlf
        if self.tar:
            # gzip header with mtime 0: `tarfile.open(path, "w:gz")` would stamp the current time
            # into it, and the archive would differ on every build.
            self.gz = gzip.GzipFile(path, "wb", mtime=0)
            self.z = tarfile.open(fileobj=self.gz, mode="w", format=tarfile.PAX_FORMAT)
        else:
            self.z = zipfile.ZipFile(path, "w")

    def write(self, arc, data, executable=False):
        mode = 0o755 if executable else 0o644
        if self.tar:
            info = tarfile.TarInfo(arc)
            info.size, info.mode, info.mtime = len(data), mode, 946684800  # 2000-01-01
            info.uname = info.gname = ""
            self.z.addfile(info, io.BytesIO(data))
        else:
            info = zipfile.ZipInfo(arc, FIXED_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = mode << 16
            self.z.writestr(info, data)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.z.close()
        if self.tar:
            self.gz.close()


def add_file(z, src, arc, executable=False):
    with open(src, "rb") as f:
        z.write(arc, f.read(), executable)


def add_text(z, text, arc):
    if z.crlf and arc.endswith(".txt"):
        text = text.replace("\n", "\r\n")
    z.write(arc, text.encode("utf-8"))


def packed_catalog(root):
    """The catalog as one ZIP (ADR 0093), byte-identical for the same content: sorted, fixed time."""
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for f in tree(root, CATALOG_SKIP):
            info = zipfile.ZipInfo(os.path.relpath(f, root).replace(os.sep, "/"), FIXED_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            with open(f, "rb") as src:
                z.writestr(info, src.read())
    return buf.getvalue()


# Hidden files are partly part of the fixtures (e.g. `home/<user>/.config/…`); only
# tooling clutter is skipped.
JUNK = {".git", ".DS_Store", "Thumbs.db", "__pycache__"}


def tree(root, skip=()):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in skip and d not in JUNK)
        for f in sorted(filenames):
            if f not in JUNK:
                yield os.path.join(dirpath, f)


def find_loader():
    """WebView2Loader.dll from webview2-com-sys (only needed for MinGW builds)."""
    home = os.environ.get("CARGO_HOME", os.path.expanduser("~/.cargo"))
    hits = sorted(glob.glob(os.path.join(home, "registry/src/*/webview2-com-sys-*/x64/WebView2Loader.dll")))
    return hits[-1] if hits else None


def imports_loader(exe):
    with open(exe, "rb") as f:
        return b"WebView2Loader.dll" in f.read()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--apps", required=True, help="folder with flow-explore, flow-process, flow-identify, flow, flow-acquire")
    ap.add_argument("--cli")
    ap.add_argument("--webview2", help="folder with the WebView2 Fixed Version Runtime (optional)")
    ap.add_argument("--loader", help="WebView2Loader.dll (default: from webview2-com-sys, only if needed)")
    ap.add_argument("--catalog", default="catalog")
    ap.add_argument("--agent-dist", default="agent/dist", help="agent bundle (default: agent/dist)")
    ap.add_argument("--node", help="node.exe of the portable runtime (python3 tools/fetch_node.py)")
    ap.add_argument("--node-license", help="Node.js licence text (default: LICENSE next to --node)")
    ap.add_argument("--node-version", help="version for THIRD_PARTY_LICENSES (default: VERSION next to --node)")
    ap.add_argument("--no-agent", action="store_true", help="package without agent/ (FLOW Identify unavailable)")
    ap.add_argument("--pdfthumb", help="flown6-pdfthumb(.exe) (cargo build --release -p flown6-pdfthumb)")
    ap.add_argument("--pdfium", help="folder with pdfium library, VERSION, LICENSE (python3 tools/fetch_pdfium.py)")
    ap.add_argument("--no-pdfium", action="store_true", help="package without pdfium (no thumbnails for PDF)")
    ap.add_argument("--ffmpeg", help="folder from `desktop/build.sh ffmpeg`: ffmpeg.exe and ffmpeg/ (licences, source)")
    ap.add_argument("--no-ffmpeg", action="store_true", help="package without ffmpeg (no video/HEIC thumbnails)")
    ap.add_argument("--whisper", help="folder from `desktop/build.sh whisper`: flown6-whisper(.exe), libraries, LICENSE")
    ap.add_argument("--no-whisper", action="store_true", help="package without the whisper.cpp helper")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()

    a.windows = os.path.isfile(os.path.join(a.apps, "flow-explore.exe"))
    windows = a.windows
    exe_suffix = ".exe" if windows else ""
    apps = {name: os.path.join(a.apps, f"{cargo}{exe_suffix}") for name, cargo in APPS.items()}
    for p in [*apps.values(), a.cli, "LICENSE", "desktop/THIRD_PARTY_LICENSES"]:
        if p and not os.path.isfile(p):
            sys.exit(f"File missing: {p}")
    if not os.path.isdir(os.path.join(a.catalog, "descriptions")):
        sys.exit(f"No catalog: {a.catalog}")
    if not a.no_agent:
        check_agent(a)
    if not a.no_pdfium:
        check_pdfium(a)
    if not a.no_ffmpeg:
        check_ffmpeg(a)
    if not a.no_whisper:
        check_whisper(a)
    licenses = open("desktop/THIRD_PARTY_LICENSES", encoding="utf-8").read()
    if not a.no_agent:
        licenses = portable_text(licenses, a.agent_dist, node_license(a), node_version(a))
    if not a.no_pdfium:
        licenses = pdfium_text(licenses, a.pdfium)
    if not a.no_ffmpeg:
        licenses = ffmpeg_text(licenses, a.ffmpeg)
    if not a.no_whisper:
        licenses = whisper_text(licenses, a.whisper)

    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    top = "FLOW/"
    with Archive(a.out, crlf=windows) as z:
        for name, exe in apps.items():
            add_file(z, exe, f"{top}{name}{exe_suffix}", executable=True)
        if windows and any(imports_loader(exe) for exe in apps.values()):
            loader = a.loader or find_loader()
            if not loader:
                sys.exit("WebView2Loader.dll not found (pass --loader)")
            add_file(z, loader, top + "WebView2Loader.dll")
        if a.cli:
            add_file(z, a.cli, top + "flowN6" + exe_suffix, executable=True)
        if not a.no_pdfium:
            add_file(z, a.pdfthumb, top + "flown6-pdfthumb" + exe_suffix, executable=True)
            for f in tree(a.pdfium):
                rel = os.path.relpath(f, a.pdfium).replace(os.sep, "/")
                if rel != "SOURCE":
                    add_file(z, f, top + "pdfium/" + rel)
        if not a.no_ffmpeg:
            add_file(z, os.path.join(a.ffmpeg, "ffmpeg.exe"), top + "ffmpeg.exe", executable=True)
            for f in tree(os.path.join(a.ffmpeg, "ffmpeg")):
                rel = os.path.relpath(f, a.ffmpeg).replace(os.sep, "/")
                add_file(z, f, top + rel, executable=rel.endswith(".sh"))
        if not a.no_whisper:
            for f in tree(a.whisper):
                rel = os.path.relpath(f, a.whisper).replace(os.sep, "/")
                executable = rel.startswith("flown6-whisper") or ".so" in rel or rel.endswith(".dylib")
                add_file(z, f, top + "whisper/" + rel, executable=executable)
        if a.webview2:
            for f in tree(a.webview2):
                add_file(z, f, top + "WebView2/" + os.path.relpath(f, a.webview2).replace(os.sep, "/"))
        z.write(top + "catalog.zip", packed_catalog(a.catalog))
        if not a.no_agent:
            add_file(z, a.node, top + "agent/node" + exe_suffix, executable=True)
            for f in tree(a.agent_dist):
                add_file(z, f, top + "agent/" + os.path.relpath(f, a.agent_dist).replace(os.sep, "/"))
        add_text(z, PORTABLE_TXT, top + "portable.txt")
        agent = "" if a.no_agent else README_AGENT.format(exe=exe_suffix)
        ffmpeg = (README_NO_FFMPEG.format(how=README_NO_FFMPEG_WINDOWS if windows else README_NO_FFMPEG_LINUX)
                  if a.no_ffmpeg else README_FFMPEG.format(exe=exe_suffix))
        whisper = "" if a.no_whisper else README_WHISPER.format(exe=exe_suffix)
        readme = README_TEXT.format(
            exe=exe_suffix, agent=agent, ffmpeg=ffmpeg, whisper=whisper,
            admin="On Windows with administrator rights." if windows else "Needs root rights (sudo ./FLOW-Acquire).",
            requirement=REQUIREMENT_WINDOWS if windows else REQUIREMENT_LINUX)
        add_text(z, readme, top + "README.txt")
        add_file(z, "LICENSE", top + "LICENSE")
        add_text(z, licenses, top + "THIRD_PARTY_LICENSES")
    size = os.path.getsize(a.out)
    print(f"{a.out}: {size / 1e6:.1f} MB")


if __name__ == "__main__":
    main()
