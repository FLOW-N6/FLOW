#!/bin/bash
# Deleted files on ext2 and ext4 (ADR 0028), created with the kernel driver via loop mount
# (needs --privileged). Result: /out/ext2del.img, /out/ext3del.img, /out/ext4del.img.
#
# Contents of all images:
#   keep.txt                 "keep\n"                         kept
#   gone/deleted.txt         "deleted ext file\n"             deleted
#   gone/big.bin             300 000 Bytes, Byte i = i*7+3    deleted
#   gone/pad.txt             "pad\n"                          deleted; its inode goes to reuse.bin
#   gone/over.bin            50 000 Bytes 0x55                deleted, then overwritten
#   gone/reuse.bin           50 000 Bytes 0xAA                occupies the blocks of over.bin
#   sub/a.txt, sub/deep/b.txt                                 deleted with `rm -r sub`
# mtime of the deleted files: 2021-03-04 05:06:06 UTC.
set -euo pipefail
export PATH=$PATH:/sbin:/usr/sbin
command -v mkfs.ext4 >/dev/null || { apt-get update -qq && apt-get install -y -qq e2fsprogs perl-base >/dev/null; }
O=/out
pattern() { perl -e 'my $n=shift; print pack("C*", map { ($_*7+3) & 255 } 0..$n-1)' "$1"; }
fill() { perl -e 'print chr(hex(shift)) x shift' "$1" "$2"; }

build() { # name fstype mkfs-args...
    local name=$1 type=$2; shift 2
    local img=$O/$name.img mnt=/mnt/$name
    rm -f "$img"; truncate -s "$SIZE" "$img"
    "mkfs.$type" -q -F "$@" "$img"
    mkdir -p "$mnt"; mount -o loop -t "$type" "$img" "$mnt"
    mkdir -p "$mnt/gone" "$mnt/sub/deep"
    echo keep > "$mnt/keep.txt"
    printf 'deleted ext file\n' > "$mnt/gone/deleted.txt"
    pattern 300000 > "$mnt/gone/big.bin"
    echo pad > "$mnt/gone/pad.txt"
    fill 55 50000 > "$mnt/gone/over.bin"
    printf 'a in sub\n' > "$mnt/sub/a.txt"
    pattern 20000 > "$mnt/sub/deep/b.txt"
    touch -d @1614834366 "$mnt/gone/deleted.txt" "$mnt/gone/big.bin" "$mnt/gone/over.bin" \
        "$mnt/sub/a.txt" "$mnt/sub/deep/b.txt"
    sync; sleep 6; sync            # inodes with block mapping reach disk or journal
    rm "$mnt/gone/pad.txt" "$mnt/gone/over.bin"; sync
    fill aa 50000 > "$mnt/gone/reuse.bin"; sync
    rm "$mnt/gone/deleted.txt" "$mnt/gone/big.bin"
    rm -r "$mnt/sub"
    sync
    umount "$mnt"
}

SIZE=4M  build ext2del ext2 -b 1024 -I 128 -L wombyte2del
SIZE=8M  build ext3del ext3 -b 1024 -I 256 -L wombyte3del
SIZE=16M build ext4del ext4 -b 4096 -I 256 -O 64bit,metadata_csum,has_journal -J size=4 -L wombytedel
ls -l $O/ext2del.img $O/ext3del.img $O/ext4del.img
