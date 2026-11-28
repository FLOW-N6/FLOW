#!/usr/bin/env bash
# VDI images and an image with images inside (ADR 0038), from raw/disk_gpt.img.gz.
# Usage (from this directory): ./gen_nested.sh   (runs in Docker like generate.sh)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ "${WOMBYTE_IN_DOCKER:-}" != 1 ]; then
  exec docker run --rm -e WOMBYTE_IN_DOCKER=1 -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
    -v "$HERE":/w -w /w debian:trixie-slim bash /w/gen_nested.sh
fi
export DEBIAN_FRONTEND=noninteractive SOURCE_DATE_EPOCH=1790000000 TZ=UTC MTOOLS_SKIP_CHECK=1
if ! command -v qemu-img >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq dosfstools mtools qemu-utils >/dev/null
fi
T=$(mktemp -d); cd "$T"
gunzip -c /w/raw/disk_gpt.img.gz > disk_gpt.img
gunzip -c /w/raw/fat.img.gz > usb.img
# --- VDI (dynamic and fixed) ---
qemu-img convert -f raw -O vdi disk_gpt.img vdi_dynamic.vdi
qemu-img convert -f raw -O vdi -o static=on disk_gpt.img vdi_static.vdi
# --- outer FAT image with VDI, split VMDK and raw image ---
qemu-img convert -f raw -O vmdk -o subformat=twoGbMaxExtentSparse disk_gpt.img disk.vmdk
mkdir -p outer/VMs/alpha outer/VMs/beta outer/images
cp vdi_dynamic.vdi outer/VMs/alpha/alpha.vdi
cp disk.vmdk disk-s001.vmdk outer/VMs/beta/
cp usb.img outer/images/usb.img
printf 'aeusseres Image\n' > outer/readme.txt
rm -f nested_outer.img; mkfs.vfat -C -n OUTER -i 87654321 nested_outer.img 16384 >/dev/null
mcopy -s -m -i nested_outer.img outer/* ::/
mkdir -p /w/vm /w/nested
gzip -9 -n -c vdi_dynamic.vdi > /w/vm/vdi_dynamic.vdi.gz
gzip -9 -n -c vdi_static.vdi > /w/vm/vdi_static.vdi.gz
gzip -9 -n -c nested_outer.img > /w/nested/nested_outer.img.gz
chown -R "$HOST_UID:$HOST_GID" /w/vm /w/nested
ls -l /w/vm/vdi_* /w/nested
