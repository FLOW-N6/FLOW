#!/bin/bash
# Runs inside debian:trixie-slim. Builds /out/yaffs2.img (2048+64, OOB dump) and
# /out/yaffs2-inband.img (4096, in-band tags) with gen_yaffs2.py (synthetic, see there).
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq python3 >/dev/null
rm -rf /tree && python3 /s/make_tree.py /tree
python3 /s/gen_yaffs2.py /tree /out/yaffs2.img oob
python3 /s/gen_yaffs2.py /tree /out/yaffs2-inband.img inband
