#!/bin/bash
# Runs inside debian:trixie-slim. Builds /out/ufs1.img, /out/ufs2.img and /out/ufs2-be.img with
# makefs (NetBSD makefs, Debian package `makefs`) from a directory, without mounting. Contents:
# standard tree (make_tree.py, makefs stores sparse.bin fully allocated), far.bin (sparse
# source, 4 KiB of data after 2.2 MB: double indirect block with bsize 4096 on UFS2) and gone/
# with keep.txt plus two files that ufs_delete.py removes afterwards (no kernel driver writes
# UFS here): gone/deleted_ufs_file.txt (entry left in the slack of the preceding directory
# entry → named) and gone/wiped.bin (entry zeroed → inode-<n>). Both inodes are marked free in
# the cg inode bitmap and their fragments free in the cg fragment bitmap; block pointers stay.
# On UFS2 ufs_delete.py also sets the birth time of hello.txt (makefs on Linux writes 0).
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq makefs python3 >/dev/null
dpkg-query -W makefs
rm -rf /tree && python3 /s/make_tree.py /tree
python3 - <<'PEOF'
import os
T = 1600000000
def w(p, data):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(data)
    os.utime(p, (T, T))
w("/tree/gone/keep.txt", b"kept\n")
w("/tree/gone/deleted_ufs_file.txt", b"deleted ufs file\n" * 300)
w("/tree/gone/wiped.bin", bytes(range(256)) * 20)
with open("/tree/far.bin", "wb") as f:
    f.seek(2_200_000)
    f.write(b"far away\n" * 455)
os.utime("/tree/far.bin", (T, T))
os.utime("/tree/gone", (T, T))
os.utime("/tree", (T, T))
PEOF
cd /out
rm -f ufs1.img ufs2.img ufs2-be.img
makefs -t ffs -B le -o version=1,bsize=4096,fsize=512 ufs1.img /tree
makefs -t ffs -B le -o version=2,bsize=4096,fsize=512 ufs2.img /tree
makefs -t ffs -B be -o version=2,bsize=8192,fsize=1024 ufs2-be.img /tree
for f in ufs1.img ufs2.img ufs2-be.img; do
    python3 /s/ufs_delete.py "$f" $([ "$f" = ufs1.img ] || echo --btime hello.txt 1500000000) gone deleted_ufs_file.txt gone wiped.bin --wipe-name
done
chmod 666 /out/ufs*.img
ls -l /out/ufs*.img
