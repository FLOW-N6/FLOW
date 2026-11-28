#!/bin/bash
# Runs inside debian:trixie-slim (privileged, host /lib/modules mounted read-only so the btrfs
# module can be loaded). Builds /out/btrfs.img: standard tree, compressed files (zlib, lzo,
# zstd), prealloc extent, subvolume @home with read-only snapshot .snapshots/1/snapshot and a
# file that is deleted at the end (still present in a superblock backup root).
# Usage: docker run --rm --privileged -v /lib/modules:/lib/modules:ro -v scripts:/s:ro \
#            -v out:/out debian:trixie-slim bash /s/stage_btrfs.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq btrfs-progs python3 kmod util-linux >/dev/null
modprobe btrfs || true
python3 /s/make_tree.py /tree
O=/out/btrfs.img
rm -f $O && truncate -s 128M $O
mkfs.btrfs -q -f -L wombyte -U 01234567-89ab-cdef-0123-456789abcdef -m dup -d single $O
LOOP=$(losetup -f --show $O)
M=/mnt/b
mkdir -p $M
mount -o max_inline=2048 $LOOP $M
cp -a --sparse=always /tree/. $M/
# preallocated extent: 4 KiB data, then 12 KiB unwritten (reads as zeros)
python3 - <<'PY'
import os
fd = os.open("/mnt/b/prealloc.bin", os.O_CREAT | os.O_WRONLY, 0o644)
os.posix_fallocate(fd, 0, 16384)
os.pwrite(fd, b"P" * 4096, 0)
os.close(fd)
os.utime("/mnt/b/prealloc.bin", (1600000000, 1600000000))
PY
sync
# compressed files (regular extents and compressed inline extents), one algorithm per remount
mkdir -p $M/cmp
for alg in zlib lzo zstd; do
    mount -o remount,compress-force=$alg $M
    python3 - "$alg" <<'PY'
import os, sys
alg = sys.argv[1]
data = b"".join(b"%s line %06d: the quick brown fox jumps over the lazy dog\n" % (alg.encode(), i)
                for i in range(6000))
p = f"/mnt/b/cmp/{alg}.txt"
with open(p, "wb") as f:
    f.write(data)
    f.flush(); os.fsync(f.fileno())
# overwrite 4 KiB in the middle: the first compressed extent is then referenced twice,
# with an offset into its decompressed data
with open(p, "r+b") as f:
    f.seek(65536 + 100)
    f.write(b"#" * 4096)
    f.flush(); os.fsync(f.fileno())
os.utime(p, (1600000000, 1600000000))
# small file: compressed inline extent in the leaf
q = f"/mnt/b/cmp/{alg}-inline.txt"
with open(q, "wb") as f:
    f.write(f"{alg} inline ".encode() * 100)
os.utime(q, (1600000000, 1600000000))
PY
    sync
done
mount -o remount,compress=no $M
# subvolume + read-only snapshot; the live file changes after the snapshot
btrfs subvolume create $M/@home
mkdir -p $M/@home/user
printf 'notes v1\n' > $M/@home/user/notes.txt
touch -d @1600000000 $M/@home/user/notes.txt
sync
mkdir -p $M/.snapshots/1
btrfs subvolume snapshot -r $M/@home $M/.snapshots/1/snapshot
printf 'notes v2 (after snapshot)\n' > $M/@home/user/notes.txt
touch -d @1614834366 $M/@home/user/notes.txt
sync
# file that is deleted in the last transactions
mkdir -p $M/trash
python3 -c "
open('/mnt/b/trash/gone.txt','wb').write(b'deleted but still in an old tree root\n')
open('/mnt/b/trash/gone.bin','wb').write(bytes((i*7)&0xff for i in range(20000)))
"
sync
btrfs filesystem sync $M
rm $M/trash/gone.txt $M/trash/gone.bin
sync
btrfs filesystem sync $M
umount $M
losetup -d $LOOP
btrfs check --readonly $O
btrfs inspect-internal dump-super -f $O | grep -E 'generation|backup_tree_root|backup_fs_root' | head -30
btrfs --version
