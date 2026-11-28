#!/bin/bash
# ext4 with fast commit and ext4 with an external journal (ADR 0028), created with the kernel
# driver via loop mount (needs --privileged, kernel 5.10+). Result:
#   /out/ext4fc.img          cleanly unmounted
#   /out/ext4fc-crash.img    copy of the mounted image right after the last fsync
#   /out/ext4xj.img, /out/ext4xj-journal.img   file system and its external journal
#   /out/ext4rev.img         directory block reallocated after the deletion (revoke)
#
# ext4fc (16 MiB, 4-KiB blocks, journal 4 MiB + 16 fast-commit blocks):
#   keep.txt                 "keep\n"                         kept
#   log.txt                  grows; its fsync triggers the fast commits after the deletion
#   gone/pad.txt             "pad\n"                          fsync, deleted; inode goes to reuse.bin
#   gone/over.bin            30 000 Bytes 0x55                fsync, deleted; blocks reallocated afterwards
#   gone/reuse.bin           30 000 Bytes 0xAA                occupies the blocks of over.bin
#   gone/fc1.txt             "fast commit one\n"              fsync, deleted
#   gone/fcbig.bin           100 000 Bytes, Byte i = i*7+3    fsync, deleted
#   sub/inner.txt            "inner fast\n"                   fsync; `rm -r sub`
# An fsync of the directory after `rm` triggers (kernel 6.6) a full transaction and
# leaves no UNLINK tag; the tag appears when another file gets an fsync afterwards.
#
# ext4xj (4 MiB, 1-KiB blocks; journal device 2 MiB): keep.txt kept, gone/deleted.txt
# ("deleted ext file\n") and gone/big.bin (100 000 bytes pattern) deleted.
#
# ext4rev (16 MiB, 4-KiB blocks): old/a1.txt ("in old dir\n") deleted with `rm -r old`, then
# new/n1.txt created; new/ occupies the directory block of old/.
# mtime of the deleted files: 2021-03-04 05:06:06 UTC. `sync FILE` is fsync(2).
set -euo pipefail
export PATH=$PATH:/sbin:/usr/sbin
command -v mkfs.ext4 >/dev/null || { apt-get update -qq && apt-get install -y -qq e2fsprogs perl-base >/dev/null; }
O=/out
pattern() { perl -e 'my $n=shift; print pack("C*", map { ($_*7+3) & 255 } 0..$n-1)' "$1"; }
fill() { perl -e 'print chr(hex(shift)) x shift' "$1" "$2"; }

img=$O/ext4fc.img mnt=/mnt/ext4fc
rm -f "$img" "$O/ext4fc-crash.img"; truncate -s 16M "$img"
mkfs.ext4 -q -F -b 4096 -I 256 -O 64bit,metadata_csum,has_journal,fast_commit -J size=4 \
    -L wombytefc "$img"
mkdir -p "$mnt"; mount -o loop -t ext4 "$img" "$mnt"
dev=$(basename "$(findmnt -no SOURCE "$mnt")")
log() { echo "$1" >> "$mnt/log.txt"; sync "$mnt/log.txt"; }
mkdir -p "$mnt/gone" "$mnt/sub"
echo keep > "$mnt/keep.txt"
sync                               # full transaction: directories are on the device
# Phase 1: six fast commits as spacing, then over.bin further back in the area – there
# the sequence survives the fast commits of phase 2.
for i in 1 2 3 4 5 6; do log "step $i"; done
echo pad > "$mnt/gone/pad.txt"
fill 55 30000 > "$mnt/gone/over.bin"
touch -d @1614834366 "$mnt/gone/over.bin"
sync "$mnt/gone/pad.txt"; sync "$mnt/gone/over.bin"
rm "$mnt/gone/pad.txt" "$mnt/gone/over.bin"; log "over.bin removed"
sync                               # full transaction: the area starts at the front again
fill aa 30000 > "$mnt/gone/reuse.bin"; sync
# Phase 2: fast commits only (all within one transaction, < 5 s).
printf 'fast commit one\n' > "$mnt/gone/fc1.txt"
pattern 100000 > "$mnt/gone/fcbig.bin"
printf 'inner fast\n' > "$mnt/sub/inner.txt"
touch -d @1614834366 "$mnt/gone/fc1.txt" "$mnt/gone/fcbig.bin" "$mnt/sub/inner.txt"
sync "$mnt/gone/fc1.txt"; sync "$mnt/gone/fcbig.bin"; sync "$mnt/sub/inner.txt"
rm "$mnt/gone/fc1.txt" "$mnt/gone/fcbig.bin"; log "fc files removed"
rm -r "$mnt/sub"; log "sub removed"
cp --sparse=always "$img" "$O/ext4fc-crash.img"     # state as after a power failure
cat "/proc/fs/ext4/$dev/fc_info" | head -4 || true
umount "$mnt"

# External journal: two loop devices.
fsimg=$O/ext4xj.img jimg=$O/ext4xj-journal.img mnt=/mnt/ext4xj
rm -f "$fsimg" "$jimg"; truncate -s 4M "$fsimg"; truncate -s 2M "$jimg"
jl=$(losetup -f --show "$jimg"); fl=$(losetup -f --show "$fsimg")
mke2fs -q -F -b 1024 -O journal_dev -L wombytexjj "$jl"
mkfs.ext4 -q -F -b 1024 -I 256 -J device="$jl" -L wombytexj "$fl"
mkdir -p "$mnt"; mount -t ext4 "$fl" "$mnt"
mkdir -p "$mnt/gone"
echo keep > "$mnt/keep.txt"
printf 'deleted ext file\n' > "$mnt/gone/deleted.txt"
pattern 100000 > "$mnt/gone/big.bin"
touch -d @1614834366 "$mnt/gone/deleted.txt" "$mnt/gone/big.bin"
sync; sleep 6; sync
rm "$mnt/gone/deleted.txt" "$mnt/gone/big.bin"
sync
umount "$mnt"; losetup -d "$fl" "$jl"

# Revoke: after `rm -r old` the directory block of old/ is reallocated to new/; the journal
# holds copies of the block from both times, separated by the revoke record.
img=$O/ext4rev.img mnt=/mnt/ext4rev
rm -f "$img"; truncate -s 16M "$img"
mkfs.ext4 -q -F -b 4096 -I 256 -O 64bit,metadata_csum,has_journal -J size=4 -L wombyterev "$img"
mkdir -p "$mnt"; mount -o loop -t ext4 "$img" "$mnt"
: > "$mnt/low.txt"                 # empty file: its inode number later goes to new/
mkdir "$mnt/old"
printf 'in old dir\n' > "$mnt/old/a1.txt"
touch -d @1614834366 "$mnt/old/a1.txt"
sync; sleep 6; sync
rm -r "$mnt/old" "$mnt/low.txt"; sync
mkdir "$mnt/new"; echo new > "$mnt/new/n1.txt"; sync
umount "$mnt"
debugfs -R "stat /new" "$img" 2>/dev/null | grep -A1 -E "^Inode:|EXTENTS" || true
ls -l "$O"/ext4fc*.img "$O"/ext4xj*.img "$O"/ext4rev.img
