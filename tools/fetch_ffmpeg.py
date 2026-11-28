#!/usr/bin/env python3
"""Fetches the source tarballs for the bundled ffmpeg.exe (ADR 0074) and prints their folder.

Run from the repo root:
  python3 tools/fetch_ffmpeg.py            # downloads if needed, verifies, prints the folder
  python3 tools/fetch_ffmpeg.py --pins     # version change: download, check GPG signatures, print hashes

FLOW ships ffmpeg.exe built by ourselves from the official, unmodified FFmpeg release (LGPL 2.1+,
without GPL/nonfree parts) plus zlib. Built from source rather than taken from a third-party binary
so that it is exactly known what is inside, and so that the complete corresponding source can be
shipped next to the binary. The build itself: `desktop/build.sh ffmpeg` (packaging/ffmpeg/build-ffmpeg.sh).

Every tarball is checked against the SHA-256 pinned here; without a pin nothing is used. The pins were
taken after verifying the release signatures of the authors (`--pins` does this again):
  FFmpeg: release signing key FCF9 86EA 15E6 E293 A564  4F10 B432 2F04 D676 58D8 (https://ffmpeg.org/ffmpeg-devel.asc)
  zlib:   Mark Adler 5ED4 6A67 21D3 6558 7791  E2AA 783F CD8E 58BC AFBA (keys.openpgp.org)

Result (cache target/ffmpeg-cache/sources/<ffmpeg version>/):
  ffmpeg-<v>.tar.xz, zlib-<v>.tar.gz, FFMPEG_VERSION, ZLIB_VERSION

Version change: change FFMPEG_VERSION/ZLIB_VERSION, run `--pins` (needs gpg), copy the hashes.
"""
import argparse
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import urllib.request

FFMPEG_VERSION = "9.0.2"
ZLIB_VERSION = "1.4"
# SHA-256 of the tarballs (signatures verified on 2026-11-18).
PINS = {
    f"ffmpeg-{FFMPEG_VERSION}.tar.xz": "8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e",
    f"zlib-{ZLIB_VERSION}.tar.gz": "02dd159783677a749c04adbdd02b55b8a2bcc7e054f51b76b549199a916ad584",
}
URLS = {
    f"ffmpeg-{FFMPEG_VERSION}.tar.xz": f"https://ffmpeg.org/releases/ffmpeg-{FFMPEG_VERSION}.tar.xz",
    f"zlib-{ZLIB_VERSION}.tar.gz": f"https://zlib.net/zlib-{ZLIB_VERSION}.tar.gz",
}
# Signing keys: (where the key is fetched, expected fingerprint).
KEYS = {
    f"ffmpeg-{FFMPEG_VERSION}.tar.xz": ("https://ffmpeg.org/ffmpeg-devel.asc",
                                        "FCF986EA15E6E293A5644F10B4322F04D67658D8"),
    f"zlib-{ZLIB_VERSION}.tar.gz": ("https://keys.openpgp.org/vks/v1/by-fingerprint/5ED46A6721D365587791E2AA783FCD8E58BCAFBA",
                                    "5ED46A6721D365587791E2AA783FCD8E58BCAFBA"),
}
CACHE = os.path.join("target", "ffmpeg-cache", "sources", FFMPEG_VERSION)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def get(url):
    with urllib.request.urlopen(url, timeout=300) as r:
        return r.read()


def fetch():
    os.makedirs(CACHE, exist_ok=True)
    for name, pin in PINS.items():
        path = os.path.join(CACHE, name)
        if os.path.isfile(path) and sha256_file(path) == pin:
            continue
        tmp = path + ".part"
        with open(tmp, "wb") as f:
            f.write(get(URLS[name]))
        h = sha256_file(tmp)
        if h != pin:
            os.remove(tmp)
            sys.exit(f"{URLS[name]}: hash {h} ≠ pin in tools/fetch_ffmpeg.py ({pin})")
        os.replace(tmp, path)
    for fname, value in (("FFMPEG_VERSION", FFMPEG_VERSION), ("ZLIB_VERSION", ZLIB_VERSION)):
        with open(os.path.join(CACHE, fname), "w", encoding="utf-8") as f:
            f.write(value + "\n")
    return CACHE


def pins():
    """Download, verify each signature against the expected fingerprint, print the hashes."""
    if not shutil.which("gpg"):
        sys.exit("--pins needs gpg (the signatures are checked before a hash is printed)")
    with tempfile.TemporaryDirectory() as home:
        os.chmod(home, 0o700)
        env = dict(os.environ, GNUPGHOME=home)
        out = []
        for name, url in URLS.items():
            key_url, fpr = KEYS[name]
            data, sig, key = get(url), get(url + ".asc"), get(key_url)
            paths = {}
            for suffix, content in (("", data), (".asc", sig), (".key", key)):
                paths[suffix] = os.path.join(home, name + suffix)
                with open(paths[suffix], "wb") as f:
                    f.write(content)
            subprocess.run(["gpg", "--batch", "--quiet", "--import", paths[".key"]], env=env, check=True,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            status = subprocess.run(["gpg", "--batch", "--status-fd", "1", "--verify", paths[".asc"], paths[""]],
                                    env=env, capture_output=True, text=True).stdout
            # VALIDSIG <fingerprint of the signing key> … <primary key fingerprint>
            valid = [line.split() for line in status.splitlines() if line.startswith("[GNUPG:] VALIDSIG ")]
            if not valid or fpr not in (valid[0][2], valid[0][-1]):
                sys.exit(f"{url}: signature not valid for key {fpr}\n{status}")
            out.append(f'    f"{name.replace(FFMPEG_VERSION, "{FFMPEG_VERSION}").replace(ZLIB_VERSION, "{ZLIB_VERSION}")}": '
                       f'"{hashlib.sha256(data).hexdigest()}",  # signature OK ({fpr})')
    print("PINS = {")
    print("\n".join(out))
    print("}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--pins", action="store_true", help="download, check signatures, print hashes")
    a = ap.parse_args()
    if a.pins:
        pins()
        return
    print(fetch())


if __name__ == "__main__":
    main()
