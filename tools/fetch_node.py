#!/usr/bin/env python3
"""Fetches the portable Node.js runtime for the portable packages (folder agent/).

Run from the repo root:
  python3 tools/fetch_node.py [--platform <p>]   # downloads if needed, verifies, prints the path to node(.exe)
  python3 tools/fetch_node.py --pins             # only show the hashes of the official files (for pinning)

Platforms: win-x64 (default), linux-x64, linux-arm64, darwin-arm64, darwin-x64. For win-x64 the
single node.exe is fetched; for the others the official tarball node-v<ver>-<p>.tar.xz, from which
only bin/node is taken (the agent bundle needs nothing else).

Source: https://nodejs.org/dist/v<ver>/win-x64/node.exe and the licence of that version
(https://raw.githubusercontent.com/nodejs/node/v<ver>/LICENSE; covers OpenSSL, ICU, V8, libuv …).
node.exe is checked against SHASUMS256.txt of the release page AND against the hash pinned here,
the licence against its pinned hash. Cache: target/node-cache/v<ver>/ (node.exe, LICENSE, VERSION),
other platforms in target/node-cache/v<ver>/<p>/ (node, LICENSE, VERSION).
On a cache hit only the pins are checked (no network needed).
Version change: change NODE_VERSION, run `--pins`, copy both hashes.
"""
import argparse
import hashlib
import io
import os
import shutil
import sys
import tarfile
import urllib.request

# Node 24 LTS ("Krypton")
NODE_VERSION = "24.22.2"
NODE_EXE_SHA256 = "1c331340fa6cac5e4294725959070a143fa0507195a78ad77eed7943f719aac9"
NODE_LICENSE_SHA256 = "5888dbb9a1d2b18f2c3e6c5f6af1b39de658372b402a0577b002777f14c62ace"
# SHA-256 of node-v<ver>-<platform>.tar.xz (from SHASUMS256.txt, 2026-11-18).
TARBALL_PINS = {
    "linux-x64": "48cc0e21e048790e54c0cf5749c2725005313d652651c40b7a21feb9697aaf75",
    "linux-arm64": "eb187837a2230d4047161ac0be008584e16b46f726e9c9490ee35dc6b17d9ba8",
    "darwin-arm64": "1f5ac075be50bed4780ea3be19a007fda95ea4d527d28d76d0b91de47d915115",
    "darwin-x64": "6965578fd823e72c1b5387f5ab84cb25368f886e02eb8779e6f0fce6b91c27b7",
}

DIST = f"https://nodejs.org/dist/v{NODE_VERSION}"
EXE_URL = f"{DIST}/win-x64/node.exe"
SHASUMS_URL = f"{DIST}/SHASUMS256.txt"
LICENSE_URL = f"https://raw.githubusercontent.com/nodejs/node/v{NODE_VERSION}/LICENSE"
CACHE = os.path.join("target", "node-cache", f"v{NODE_VERSION}")


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def get(url):
    with urllib.request.urlopen(url, timeout=120) as r:
        return r.read()


def official_hash(name="win-x64/node.exe"):
    """Hash of a release file according to SHASUMS256.txt of the release page."""
    for line in get(SHASUMS_URL).decode().splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1] == name:
            return parts[0]
    sys.exit(f"{name} missing in {SHASUMS_URL}")


def official_exe_hash():
    return official_hash()


def tarball_name(plat):
    return f"node-v{NODE_VERSION}-{plat}.tar.xz"


def fetch_unix(plat):
    """bin/node from the official tarball (checked against SHASUMS256.txt and the pin), plus LICENSE."""
    out = os.path.join(CACHE, plat)
    node = os.path.join(out, "node")
    mark = os.path.join(out, "SOURCE")
    pinned = TARBALL_PINS[plat]
    if os.path.isfile(node) and os.path.isfile(mark):
        want = dict(l.split("=", 1) for l in open(mark, encoding="utf-8").read().splitlines() if "=" in l)
        if want.get("tarball_sha256") == pinned and want.get("node_sha256") == sha256(open(node, "rb").read()):
            return node
    name = tarball_name(plat)
    data = get(f"{DIST}/{name}")
    h = sha256(data)
    official = official_hash(name)
    if h != official:
        sys.exit(f"{DIST}/{name}: hash {h} ≠ SHASUMS256.txt ({official})")
    if h != pinned:
        sys.exit(f"{DIST}/{name}: hash {h} ≠ pin in tools/fetch_node.py ({pinned})")
    want = f"node-v{NODE_VERSION}-{plat}/bin/node"
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:xz") as tar:
        member = tar.getmember(want)
        if not member.isfile():
            sys.exit(f"{name}: {want} is not a regular file")
        binary = tar.extractfile(member).read()
    tmp = out + ".part"
    shutil.rmtree(tmp, ignore_errors=True)
    os.makedirs(tmp)
    with open(os.path.join(tmp, "node"), "wb") as f:
        f.write(binary)
    os.chmod(os.path.join(tmp, "node"), 0o755)
    shutil.copy(fetch("LICENSE", LICENSE_URL, NODE_LICENSE_SHA256), os.path.join(tmp, "LICENSE"))
    with open(os.path.join(tmp, "VERSION"), "w") as f:
        f.write(NODE_VERSION + "\n")
    with open(os.path.join(tmp, "SOURCE"), "w", encoding="utf-8") as f:
        f.write(f"url={DIST}/{name}\ntarball_sha256={h}\nnode_sha256={sha256(binary)}\n")
    shutil.rmtree(out, ignore_errors=True)
    os.replace(tmp, out)
    return node


def fetch(name, url, pinned, official=None):
    """File from the cache or from the network; mismatch with the pin → abort."""
    path = os.path.join(CACHE, name)
    if os.path.isfile(path):
        h = sha256(open(path, "rb").read())
        if h == pinned:
            return path
        print(f"{path}: hash {h} does not match the pin, downloading again", file=sys.stderr)
    data = get(url)
    h = sha256(data)
    if official is not None and h != official:
        sys.exit(f"{url}: hash {h} ≠ SHASUMS256.txt ({official})")
    if h != pinned:
        sys.exit(f"{url}: hash {h} ≠ pin in tools/fetch_node.py ({pinned})")
    os.makedirs(CACHE, exist_ok=True)
    tmp = path + ".part"
    with open(tmp, "wb") as f:
        f.write(data)
    os.replace(tmp, path)
    return path


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--pins", action="store_true", help="print the hashes of the official files (without saving)")
    ap.add_argument("--platform", default="win-x64", choices=["win-x64", *TARBALL_PINS])
    a = ap.parse_args()
    if not a.pins and a.platform != "win-x64":
        print(fetch_unix(a.platform))
        return
    if a.pins:
        official = official_exe_hash()
        exe = sha256(get(EXE_URL))
        if exe != official:
            sys.exit(f"{EXE_URL}: hash {exe} ≠ SHASUMS256.txt ({official})")
        print(f'NODE_VERSION = "{NODE_VERSION}"')
        print(f'NODE_EXE_SHA256 = "{exe}"')
        print(f'NODE_LICENSE_SHA256 = "{sha256(get(LICENSE_URL))}"')
        print("TARBALL_PINS = {")
        for plat in TARBALL_PINS:
            print(f'    "{plat}": "{official_hash(tarball_name(plat))}",')
        print("}")
        return
    exe_path = os.path.join(CACHE, "node.exe")
    cached = os.path.isfile(exe_path) and sha256(open(exe_path, "rb").read()) == NODE_EXE_SHA256
    exe = fetch("node.exe", EXE_URL, NODE_EXE_SHA256, None if cached else official_exe_hash())
    fetch("LICENSE", LICENSE_URL, NODE_LICENSE_SHA256)
    with open(os.path.join(CACHE, "VERSION"), "w") as f:
        f.write(NODE_VERSION + "\n")
    print(exe)


if __name__ == "__main__":
    main()
