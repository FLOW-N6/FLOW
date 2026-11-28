#!/usr/bin/env bash
# Creates e01/ex01_deflate.Ex01 (EWF2). The ewfacquire from Debian (libewf 20140816) cannot
# write EWF2; therefore libewf-experimental is built from the official release
# (only as a tool in the container, nothing of it is linked or checked in).
set -eo pipefail
export DEBIAN_FRONTEND=noninteractive
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ "${WOMBYTE_IN_DOCKER:-}" != 1 ]; then
  exec docker run --rm -e WOMBYTE_IN_DOCKER=1 -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
    -v "$HERE":/w -w /w debian:trixie-slim bash /w/gen_ex01.sh
fi
V=20260924
apt-get update -qq && apt-get install -y -qq curl ca-certificates build-essential pkg-config zlib1g-dev >/dev/null
cd /tmp && curl -sL -o l.tgz https://github.com/libyal/libewf/releases/download/$V/libewf-experimental-$V.tar.gz
tar xzf l.tgz && cd libewf-$V && ./configure -q --disable-shared --enable-static >/dev/null && make -s -j8 >/dev/null
gunzip -c /w/raw/disk_gpt.img.gz > /tmp/disk.img
./ewftools/ewfacquire -h 2>&1 | grep -A6 -- "-f:" || true
./ewftools/ewfacquire -u -q -C case -D desc -E ev -e examiner -N notes -t /tmp/ex01_deflate -f encase7-v2 -c deflate:best -b 64 /tmp/disk.img
ls -la /tmp/ex01_deflate*
cp /tmp/ex01_deflate.Ex01 /w/e01/
chown "$HOST_UID:$HOST_GID" /w/e01/ex01_deflate.Ex01
