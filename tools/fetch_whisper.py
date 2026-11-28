#!/usr/bin/env python3
"""Fetches the whisper.cpp source for the Whisper helper (ADR 0084) and prints its folder.

Run from the repo root:
  python3 tools/fetch_whisper.py        # downloads if needed, verifies, extracts, prints the folder

The source is the unmodified whisper.cpp tree as vendored in the crate `whisper-rs-sys` on
crates.io (MIT; whisper.cpp with ggml, without examples and models). The crate file is checked
against the SHA-256 pinned here – the same checksum the crates.io index records for it, so a copy
in the local Cargo cache is used without downloading. The build itself:
`desktop/build.sh whisper` (packaging/whisper/build-whisper.sh), in CI directly on the runner.

Result: target/whisper-cache/sources/<crate>/whisper.cpp (VERSION in its CMakeLists.txt).

Version change: change CRATE/VERSION, take the checksum from the crates.io index
(https://index.crates.io/wh/is/whisper-rs-sys, field "cksum") and pin it.
"""
import glob
import hashlib
import os
import shutil
import sys
import tarfile
import tempfile
import urllib.request

CRATE = "whisper-rs-sys-0.15.0"
WHISPER_VERSION = "1.8.3"
SHA256 = "6986c0fe081241d391f09b9a071fbcbb59720c3563628c3c829057cf69f2a56f"
URL = f"https://static.crates.io/crates/whisper-rs-sys/{CRATE}.crate"
CACHE = os.path.join("target", "whisper-cache", "sources")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def crate_file():
    os.makedirs(CACHE, exist_ok=True)
    path = os.path.join(CACHE, f"{CRATE}.crate")
    if os.path.isfile(path) and sha256_file(path) == SHA256:
        return path
    # The local Cargo cache has the same file (Cargo checked the same checksum).
    cargo_home = os.environ.get("CARGO_HOME", os.path.join(os.path.expanduser("~"), ".cargo"))
    for cached in glob.glob(os.path.join(cargo_home, "registry", "cache", "*", f"{CRATE}.crate")):
        if sha256_file(cached) == SHA256:
            shutil.copyfile(cached, path)
            return path
    tmp = path + ".part"
    with urllib.request.urlopen(URL, timeout=120) as r, open(tmp, "wb") as out:
        shutil.copyfileobj(r, out)
    got = sha256_file(tmp)
    if got != SHA256:
        os.remove(tmp)
        sys.exit(f"{URL}: SHA-256 {got}, expected {SHA256}")
    os.replace(tmp, path)
    return path


def main():
    folder = os.path.join(CACHE, CRATE, "whisper.cpp")
    marker = os.path.join(CACHE, CRATE, ".verified")
    if not (os.path.isfile(marker) and open(marker).read().strip() == SHA256):
        crate = crate_file()
        shutil.rmtree(os.path.join(CACHE, CRATE), ignore_errors=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
            with tarfile.open(crate, "r:gz") as t:
                t.extractall(tmp, filter="data")
            shutil.move(os.path.join(tmp, CRATE), os.path.join(CACHE, CRATE))
        with open(os.path.join(folder, "CMakeLists.txt"), encoding="utf-8") as f:
            if f'project("whisper.cpp" VERSION {WHISPER_VERSION})' not in f.read():
                sys.exit(f"{CRATE} does not contain whisper.cpp {WHISPER_VERSION}")
        with open(marker, "w") as f:
            f.write(SHA256 + "\n")
    print(os.path.abspath(folder))


if __name__ == "__main__":
    main()
