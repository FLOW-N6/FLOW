#!/bin/bash
# Runs inside debian:trixie-slim (no privileges needed). Builds the SquashFS test images
# (one per compressor plus an uncompressed one with small blocks) into /out.
#   docker run --rm -v "$PWD/scripts:/s:ro" -v "$OUT:/out" debian:trixie-slim bash /s/stage_squashfs.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq squashfs-tools python3 attr >/dev/null
python3 /s/make_tree.py /tree
# xattrs turn dir1 into an extended directory inode and hello.txt into an extended file inode
setfattr -n user.comment -v test /tree/dir1 /tree/hello.txt
O=/out
mk() { # name, options...
    local name=$1; shift
    rm -f $O/$name.img
    mksquashfs /tree $O/$name.img -quiet -no-progress -noappend -all-root -mkfs-time 1600000000 "$@"
    gzip -9nf $O/$name.img
}
mk squashfs-gzip -comp gzip -always-use-fragments
mk squashfs-lzma -comp lzma
mk squashfs-lzo -comp lzo
mk squashfs-xz -comp xz
mk squashfs-lz4 -comp lz4 -Xhc
mk squashfs-zstd -comp zstd
# uncompressed inodes/data/fragments/xattrs, 4 KiB blocks -> many fragments and tail ends
mk squashfs-plain -noI -noId -noD -noF -noX -b 4096 -always-use-fragments
mksquashfs -version | head -1
