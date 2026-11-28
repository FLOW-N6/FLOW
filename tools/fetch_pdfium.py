#!/usr/bin/env python3
"""Fetches the pdfium library for document thumbnails (ADR 0029) and stores it as a folder.

Run from the repo root:
  python3 tools/fetch_pdfium.py [--platform <p>]            # downloads if needed, verifies, prints the folder
  python3 tools/fetch_pdfium.py [--platform <p>] --dest <folder>   # also copy it there
  python3 tools/fetch_pdfium.py --pins                      # show hashes of all archives (for pinning)

Platforms: win-x64, win-arm64, linux-x64, linux-arm64, mac-x64, mac-arm64 (default: the host's).

Source: prebuilt archives `pdfium-<platform>.tgz` of the pdfium-binaries project
(https://github.com/bblanchon/pdfium-binaries, release `chromium/<PDFIUM_BUILD>`), specifically the
variant WITHOUT V8/XFA: it contains no JavaScript engine. Every archive is checked against the
SHA-256 pinned here; without a pin nothing is used.

Result (cache target/pdfium-cache/<build>/<platform>/, same layout in --dest):
  pdfium.dll | libpdfium.so | libpdfium.dylib   the library, unchanged
  VERSION                                       version from the archive (read by flown6-pdfthumb for meta.preview_tools)
  LICENSE, licenses/…                           licence texts from the archive (pdfium and bundled libraries)
On a cache hit the library is checked against the hash noted when unpacking
(no network needed).

FLOW looks for the library in the folder `pdfium/` next to `flown6-pdfthumb` (or via FLOWN6_PDFIUM):
  python3 tools/fetch_pdfium.py --dest target/debug/pdfium      # development
  python3 tools/package_portable.py … --pdfthumb <flown6-pdfthumb(.exe)> --pdfium "$(python3 tools/fetch_pdfium.py --platform win-x64)"

Version change: change PDFIUM_BUILD, run `--pins`, copy the hashes.
"""
import argparse
import hashlib
import io
import os
import platform
import shutil
import sys
import tarfile
import urllib.request

# pdfium build number (Chromium branch); release tag `chromium/<number>`.
PDFIUM_BUILD = "7543"
# SHA-256 of pdfium-<platform>.tgz (determined with `--pins` on 2026-11-11). Empty = not pinned.
PINS = {
    "win-x64": "0b08b606792a6cc593426efdefc6622611bce446d9e0270743846956ea1554ca",
    "win-arm64": "bb4a00113494e25bbee52d3d63b7f4ecf0de2d277b7de75ba9a1d5b987a74509",
    "linux-x64": "9329a3c4b19b3c8d0a93af5440f44be84e4bd879a204e47b1a7a160e96809da4",
    "linux-arm64": "4965a4c0b64c45b5edefa1072e2b483bf90b4d25d7deec44f104dcbdecf05c3e",
    "mac-x64": "2510460ac106f14b884598a0da3f53a99e23d79512acf027c5e101c2bb2f26cb",
    "mac-arm64": "41c269723b4711793de70ff34e65c00fa79907d6c023741837579e906b846faa",
}

BASE = f"https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F{PDFIUM_BUILD}"
CACHE = os.path.join("target", "pdfium-cache", PDFIUM_BUILD)
# Largest file taken from an archive.
MAX_MEMBER = 64 << 20


def lib_name(plat):
    return {"win": "pdfium.dll", "mac": "libpdfium.dylib"}.get(plat.split("-")[0], "libpdfium.so")


def host_platform():
    system = {"Windows": "win", "Darwin": "mac", "Linux": "linux"}.get(platform.system())
    arch = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64"}.get(platform.machine().lower())
    if not system or not arch:
        sys.exit(f"Platform not recognised ({platform.system()} {platform.machine()}): pass --platform")
    return f"{system}-{arch}"


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def get(url):
    with urllib.request.urlopen(url, timeout=300) as r:
        return r.read()


def url(plat):
    return f"{BASE}/pdfium-{plat}.tgz"


def members(archive, plat):
    """Library, VERSION and licence texts from the archive: {target name: bytes}. Nothing is written
    to paths from the archive; the target names are fixed or plain file names."""
    lib = lib_name(plat)
    out = {}
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        for m in tar:
            if not m.isfile() or m.size > MAX_MEMBER:
                continue
            parts = [p for p in m.name.split("/") if p not in ("", ".")]
            if not parts or ".." in parts:
                continue
            base = parts[-1]
            if base == lib and len(parts) <= 2:
                target = lib
            elif parts in (["VERSION"], ["LICENSE"]):
                target = base
            elif len(parts) == 2 and parts[0] == "licenses":
                target = "licenses/" + base
            else:
                continue
            out[target] = tar.extractfile(m).read()
    for need in (lib, "LICENSE", "VERSION"):
        if need not in out:
            sys.exit(f"{url(plat)}: {need} missing in the archive")
    return out


def fetch(plat):
    """Folder with library, VERSION and licences; from the cache or from the network."""
    pinned = PINS.get(plat)
    if pinned is None:
        sys.exit(f"Unknown platform: {plat} (known: {', '.join(sorted(PINS))})")
    if not pinned:
        sys.exit(f"pdfium {PDFIUM_BUILD} for {plat} is not pinned: run `python3 tools/fetch_pdfium.py --pins` "
                 "and enter the hash in PINS (tools/fetch_pdfium.py)")
    out = os.path.join(CACHE, plat)
    lib = os.path.join(out, lib_name(plat))
    mark = os.path.join(out, "SOURCE")
    if os.path.isfile(lib) and os.path.isfile(mark):
        want = dict(line.split("=", 1) for line in open(mark, encoding="utf-8").read().splitlines() if "=" in line)
        if want.get("archive_sha256") == pinned and want.get("library_sha256") == sha256(open(lib, "rb").read()):
            return out
        print(f"{out}: does not match the pin, downloading again", file=sys.stderr)
    data = get(url(plat))
    h = sha256(data)
    if h != pinned:
        sys.exit(f"{url(plat)}: hash {h} ≠ pin in tools/fetch_pdfium.py ({pinned})")
    files = members(data, plat)
    tmp = out + ".part"
    shutil.rmtree(tmp, ignore_errors=True)
    os.makedirs(os.path.join(tmp, "licenses"))
    for name, content in sorted(files.items()):
        with open(os.path.join(tmp, *name.split("/")), "wb") as f:
            f.write(content)
    with open(os.path.join(tmp, "SOURCE"), "w", encoding="utf-8") as f:
        f.write(f"url={url(plat)}\narchive_sha256={h}\nlibrary_sha256={sha256(files[lib_name(plat)])}\n")
    shutil.rmtree(out, ignore_errors=True)
    os.replace(tmp, out)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--platform", help="win-x64, win-arm64, linux-x64, linux-arm64, mac-x64, mac-arm64")
    ap.add_argument("--dest", help="folder into which library, VERSION and licences are copied (e.g. target/debug/pdfium)")
    ap.add_argument("--pins", action="store_true", help="print the hashes of the archives (without saving)")
    a = ap.parse_args()
    if a.pins:
        print(f'PDFIUM_BUILD = "{PDFIUM_BUILD}"')
        print("PINS = {")
        for plat in PINS:
            print(f'    "{plat}": "{sha256(get(url(plat)))}",')
        print("}")
        return
    out = fetch(a.platform or host_platform())
    if a.dest:
        # Only copy in, never delete: --dest can be a folder with other contents.
        shutil.copytree(out, a.dest, ignore=shutil.ignore_patterns("SOURCE"), dirs_exist_ok=True)
        out = a.dest
    print(out)


if __name__ == "__main__":
    main()
