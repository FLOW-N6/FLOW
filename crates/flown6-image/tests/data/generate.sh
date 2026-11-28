#!/usr/bin/env bash
# Creates all test images under tests/data/ reproducibly in a Debian container.
# Usage (from this directory):   ./generate.sh
# All content is synthetic (fixed texts, deterministic pseudo-random data).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ "${WOMBYTE_IN_DOCKER:-}" != 1 ]; then
  exec docker run --rm -e WOMBYTE_IN_DOCKER=1 -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
    -v "$HERE":/w -w /w debian:trixie-slim bash /w/generate.sh
fi
export DEBIAN_FRONTEND=noninteractive SOURCE_DATE_EPOCH=1790000000 TZ=UTC
apt-get update -qq
apt-get install -y -qq dosfstools mtools gdisk fdisk qemu-utils ewf-tools python3 python3-snappy python3-lz4 >/dev/null
export MTOOLS_SKIP_CHECK=1
T=$(mktemp -d)
cd "$T"

# --- File system content (synthetic) ---
mkdir -p content/data/com.example.app/databases content/media
printf 'hallo wombyte\n' > content/data/com.example.app/databases/notes.txt
python3 -c "
import random; r=random.Random(42)
open('content/media/noise.bin','wb').write(bytes(r.getrandbits(8) for _ in range(65536)))
open('content/media/zeros.bin','wb').write(bytes(40000))
open('content/readme.txt','w').write('synthetische Testdaten\n'*500)
"
mkfat() { # $1=file $2=KiB $3=label
  rm -f "$1"; mkfs.vfat -C -n "$3" -i 12345678 "$1" "$2" >/dev/null
  mcopy -s -m -i "$1" content/* ::/
}

# FAT without partition table
mkfat fat.img 1024 WOMBYTE

# GPT: p1 "userdata" (1 MiB FAT), p2 "system" (512 KiB FAT)
dd if=/dev/zero of=disk_gpt.img bs=512 count=3200 status=none
sgdisk -a 1 -n 1:64:2111 -c 1:userdata -t 1:0700 -n 2:2112:3135 -c 2:system -t 2:0700 \
  -U 11111111-2222-3333-4444-555555555555 disk_gpt.img >/dev/null
mkfat p1.img 1024 USERDATA; mkfat p2.img 512 SYSTEM
dd if=p1.img of=disk_gpt.img bs=512 seek=64 conv=notrunc status=none
dd if=p2.img of=disk_gpt.img bs=512 seek=2112 conv=notrunc status=none

# MBR with extended partition: p1 primary, p5/p6 logical
dd if=/dev/zero of=disk_mbr.img bs=512 count=3300 status=none
printf 'label: dos\nlabel-id: 0x12345678\nstart=64, size=1024, type=6\nstart=1100, size=2100, type=5\nstart=1164, size=1024, type=6\nstart=2252, size=900, type=6\n' \
  | sfdisk -q disk_mbr.img
mkfat q1.img 512 PRIMARY; mkfat q5.img 512 LOGICAL5; mkfat q6.img 450 LOGICAL6
dd if=q1.img of=disk_mbr.img bs=512 seek=64 conv=notrunc status=none
dd if=q5.img of=disk_mbr.img bs=512 seek=1164 conv=notrunc status=none
dd if=q6.img of=disk_mbr.img bs=512 seek=2252 conv=notrunc status=none

RAW=disk_gpt.img
# --- EWF ---
ewf() { ewfacquire -u -q -C case -D desc -E ev -e examiner -N notes "$@" >/dev/null; }
ewf -t e01_deflate -f encase6 -c deflate:best -b 64 "$RAW"
ewf -t e01_multi -f encase6 -c none -S 1MiB -b 64 "$RAW"
ewf -t s01_smart -f smart -c deflate:fast -b 64 "$RAW"
# --- VMDK, VHD, VHDX, QCOW2 ---
qemu-img convert -f raw -O vmdk "$RAW" vmdk_sparse.vmdk
qemu-img convert -f raw -O vmdk -o subformat=streamOptimized "$RAW" vmdk_stream.vmdk
qemu-img convert -f raw -O vmdk -o subformat=monolithicFlat "$RAW" vmdk_flat.vmdk
qemu-img convert -f raw -O vmdk -o subformat=twoGbMaxExtentSparse "$RAW" vmdk_split.vmdk
qemu-img convert -f raw -O vpc -o subformat=dynamic "$RAW" vhd_dynamic.vhd
qemu-img convert -f raw -O vpc -o subformat=fixed,force_size=on "$RAW" vhd_fixed.vhd
qemu-img convert -f raw -O vhdx -o subformat=dynamic,block_size=1M "$RAW" vhdx_dynamic.vhdx
qemu-img convert -f raw -O qcow2 "$RAW" qcow2_plain.qcow2
qemu-img convert -f raw -O qcow2 -c -o compression_type=zlib "$RAW" qcow2_compressed.qcow2
qemu-img convert -f raw -O qcow2 -o compat=0.10 "$RAW" qcow2_v2.qcow2
# --- AFF4 (own writer following AFF4 standard 1.0) and archives/backups ---
python3 /w/gen_aff4.py "$RAW" .
python3 /w/gen_files.py .

# --- copy into the repo (large files gzip-compressed) ---
O=/w
rm -rf $O/e01 $O/vm $O/aff4 $O/archive $O/backup $O/raw
mkdir -p $O/e01 $O/vm $O/aff4 $O/raw
gz() { gzip -9 -n -c "$1" > "$2.gz"; }
gz fat.img $O/raw/fat.img; gz disk_gpt.img $O/raw/disk_gpt.img; gz disk_mbr.img $O/raw/disk_mbr.img
cp e01_deflate.E01 s01_smart.s01 $O/e01/
gz e01_multi.E01 $O/e01/e01_multi.E01; gz e01_multi.E02 $O/e01/e01_multi.E02
for f in vmdk_sparse.vmdk vmdk_stream.vmdk vmdk_split-s001.vmdk vhd_dynamic.vhd vhd_fixed.vhd vhdx_dynamic.vhdx \
         qcow2_plain.qcow2 qcow2_compressed.qcow2 qcow2_v2.qcow2; do gz "$f" "$O/vm/$f"; done
cp vmdk_flat.vmdk vmdk_split.vmdk $O/vm/   # descriptors; the test creates the extents from raw/disk_gpt.img.gz
cp aff4_*.aff4 $O/aff4/
cp -r archive backup $O/
# Ex01 (EWF2) needs a newer libewf, see gen_ex01.sh
bash /w/gen_ex01.sh
# VDI and images inside the image (ADR 0038), from raw/disk_gpt.img.gz
bash /w/gen_nested.sh
chown -R "$HOST_UID:$HOST_GID" $O/e01 $O/vm $O/aff4 $O/raw $O/archive $O/backup
ls -lR $O/e01 $O/vm $O/aff4 $O/raw || true
