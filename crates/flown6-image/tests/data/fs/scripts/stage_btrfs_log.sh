#!/bin/bash
# Stage (debian:trixie-slim, privileged, host /lib/modules read-only): btrfs with
# block group tree and an open log tree (ADR 0028, `unallocated()`). After the last commit
# a file is written with fsync and the image is copied while the file system is still
# mounted – the state after a power failure: `log_root` set in the superblock, the
# file's extents exist only in the log tree. Result: /out/btrfs-log.img
#   docker run --rm --privileged -v /lib/modules:/lib/modules:ro -v scripts:/s:ro \
#       -v out:/out debian:trixie-slim bash /s/stage_btrfs_log.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq btrfs-progs python3 kmod util-linux >/dev/null
modprobe btrfs || true
O=/out/btrfs-log.img
W=/out/btrfs-log.work
rm -f $O $W && truncate -s 128M $W
mkfs.btrfs -q -f -L wombyte -U 01234567-89ab-cdef-0123-456789abcdef -m single -d single \
    -O block-group-tree $W
LOOP=$(losetup -f --show $W)
M=/mnt/b
mkdir -p $M
mount -o max_inline=0 $LOOP $M
python3 - <<'PY'
import os, shutil
def blocks(tag, count):
    # Block k = (k as u32 LE + 4-byte tag) × 512: unique per block, compresses well.
    return b"".join((k.to_bytes(4, "little") + tag) * 512 for k in range(count))
with open("/mnt/b/keep.bin", "wb") as f:
    f.write(blocks(b"KEEP", 40))
with open("/mnt/b/gone.bin", "wb") as f:
    f.write(blocks(b"GONE", 30))
os.sync()
os.unlink("/mnt/b/gone.bin")
os.sync()
# After the commit: new file with fsync → log tree.
with open("/mnt/b/synced.bin", "wb") as f:
    f.write(blocks(b"SYNC", 50))
    f.flush(); os.fsync(f.fileno())
shutil.copyfile("/out/btrfs-log.work", "/out/btrfs-log.img")
PY
umount $M
losetup -d $LOOP
rm -f $W
btrfs inspect-internal dump-super $O | grep -E '^(generation|log_root|compat_ro_flags|incompat_flags)' -A3 | head -30
# The log tree contains the file (check with btrfs-progs).
btrfs inspect-internal dump-tree $O 2>/dev/null | grep -E 'log root tree|TREE_LOG|synced' | head
