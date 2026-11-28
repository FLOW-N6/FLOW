#!/bin/sh
# Cross-check of the containers generated in tests/cdimage.rs with Debian tools.
#   CDIMAGE_EXPORT=/path cargo test -p flown6-image --test cdimage export_for_cross_check
#   docker run --rm -v /path:/w debian:trixie-slim sh /w/cross_check.sh   (copy the script to /path first)
# iat only searches for sync patterns (checks sectors, not the description).
# Expectation: every tool returns exactly s1.iso (or its start) from the first data track.
set -u
apt-get update -qq >/dev/null
for p in bchunk nrg2iso mdf2iso iat; do apt-get install -y -qq "$p" >/dev/null 2>&1 || echo "no $p"; done
cd /w && mkdir -p out && rm -f out/*
same() { # $1 = name, $2 = file; compares the first |s1.iso| bytes
  n=$(stat -c %s s1.iso)
  if [ -f "$2" ] && cmp -n "$n" s1.iso "$2" >/dev/null 2>&1; then echo "OK   $1"; else echo "FAIL $1"; fi
}
bchunk single.bin single.cue out/bchunk >/dev/null 2>&1; same "bchunk cue/bin MODE1/2352" out/bchunk01.iso
nrg2iso v1.nrg out/nrg2iso.iso >/dev/null 2>&1; same "nrg2iso v1 (2048)" out/nrg2iso.iso
# mdf2iso 0.3.1 only recognises 2352-byte MDF (2448 reports "Unknown format")
cp single.bin out/a.mdf; mdf2iso out/a.mdf out/mdf2iso.iso >/dev/null 2>&1; same "mdf2iso 2352" out/mdf2iso.iso
iat --iso -i bare.img -o out/iat_bare.iso >/dev/null 2>&1; same "iat bin 2448" out/iat_bare.iso
iat --iso -i single.bin -o out/iat_bin.iso >/dev/null 2>&1; same "iat bin 2352" out/iat_bin.iso
iat --iso -i with.img -o out/iat_ccd.iso >/dev/null 2>&1; same "iat CloneCD-img" out/iat_ccd.iso
iat --iso -i v2.nrg -o out/iat_nrg.iso >/dev/null 2>&1; same "iat nrg v2" out/iat_nrg.iso
iat --iso -i dj35.cdi -o out/iat_cdi.iso >/dev/null 2>&1; same "iat cdi 3.5 (Pregap vorn)" out/iat_cdi.iso
chown -R "$(stat -c %u:%g /w)" /w/out
