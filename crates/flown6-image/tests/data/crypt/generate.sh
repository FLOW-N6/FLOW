#!/usr/bin/env bash
# Creates the LUKS test images with the real cryptsetup/dm-crypt (Docker, --privileged for
# loop devices and device mapper). Usage: tests/data/crypt/generate.sh
# Content of every volume: 256 KiB FAT12 (label BUDDLER) with readme.txt ("hallo buddler luks").
# Password of all key slots: buddler-test. Newly created files have different bytes
# (salts, keys), but the same check results.
set -euo pipefail
cd "$(dirname "$0")"
docker run --rm --privileged -e OWNER="$(id -u):$(id -g)" -v "$PWD:/w" debian:trixie bash -euo pipefail -c '
apt-get -qq update >/dev/null
apt-get -qq install -y cryptsetup-bin dosfstools mtools python3 >/dev/null 2>&1
cd /tmp
mkfs.vfat -C -n BUDDLER -i 12345678 plain.img 256 >/dev/null
printf "hallo buddler luks\n" > readme.txt
mcopy -i plain.img readme.txt ::/readme.txt
mk() { # name, size in KiB, cryptsetup options …
  name=$1; size=$2; shift 2
  rm -f "$name.img"; truncate -s "${size}K" "$name.img"
  printf buddler-test | cryptsetup luksFormat --batch-mode "$@" "$name.img" -
  printf buddler-test | cryptsetup open "$name.img" t -
  dd if=plain.img of=/dev/mapper/t bs=4096 conv=fsync status=none
  cryptsetup close t
  # Unused LUKS1 key slots contain random data; fill with zeros for small test files
  # (cryptsetup only reads active slots).
  python3 - "$name.img" <<"PY"
import struct, sys
f = open(sys.argv[1], "r+b"); h = f.read(592)
if h[:6] == b"LUKS\xba\xbe" and struct.unpack(">H", h[6:8])[0] == 1:
    key = struct.unpack(">I", h[108:112])[0]
    for i in range(8):
        o = 208 + 48 * i
        active, _, = struct.unpack(">II", h[o:o + 8])
        off, stripes = struct.unpack(">II", h[o + 40:o + 48])
        if active != 0x00AC71F3:
            f.seek(off * 512); f.write(bytes(key * stripes))
PY
  gzip -9n < "$name.img" > "/w/$name.img.gz"
}
# LUKS1, XTS-AES-128, PBKDF2-SHA256
mk luks1 1408 --type luks1 --cipher aes-xts-plain64 --key-size 256 --hash sha256 --pbkdf-force-iterations 1000 --align-payload 8
# LUKS1, AES-256-CBC-ESSIV, PBKDF2-SHA1
mk luks1-essiv 1408 --type luks1 --cipher aes-cbc-essiv:sha256 --key-size 256 --hash sha1 --pbkdf-force-iterations 1000 --align-payload 8
# LUKS2, XTS-AES-256, Argon2id, 4096-byte sectors
mk luks2 608 --type luks2 --cipher aes-xts-plain64 --key-size 512 --pbkdf argon2id --pbkdf-memory 64 --pbkdf-force-iterations 4 --pbkdf-parallel 1 --sector-size 4096 --luks2-metadata-size 16k --luks2-keyslots-size 256k --offset 640
chown "$OWNER" /w/*.img.gz
'
ls -la ./*.img.gz
