#!/bin/bash
# Runs inside ubuntu:24.04 (hfsprogs is not packaged in Debian trixie). Creates empty
# HFS+ and HFSX volumes; they are populated by stage_main.sh via User-Mode-Linux.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq && apt-get install -y -qq hfsprogs >/dev/null
rm -f /out/hfsplus.img /out/hfsx.img
truncate -s 8M /out/hfsplus.img && mkfs.hfsplus -v Wombyte /out/hfsplus.img
truncate -s 8M /out/hfsx.img && mkfs.hfsplus -s -v WombyteX /out/hfsx.img
