#!/bin/bash
# Runs inside ubuntu:24.04 (hfsutils is not packaged in Debian trixie). Builds hfs.img
# (classic HFS, Mac OS Standard) and apm.img (Apple Partition Map with HFS + FAT) with
# hfsutils/parted/mtools only, without mounting. Times are set with faketime (hfsutils
# stores "now" as local time; TZ=UTC makes that UTC).
# Usage: docker run --rm -v <scripts>:/s:ro -v <out>:/out ubuntu:24.04 bash /s/stage_hfs.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive TZ=UTC
apt-get update -qq && apt-get install -y -qq hfsutils faketime parted dosfstools mtools python3 >/dev/null
W=$(mktemp -d)
cd "$W"
T_HELLO="2021-03-04 05:06:06"
T_OTHER="2020-09-13 12:26:40"
# Absolute time without "@": the clock stands still (otherwise it keeps running from the start value).
at() { faketime -f "$1" "${@:2}"; }

# Source files (contents as in make_tree.py; HFS has no sparse files and no symlinks,
# names at most 31 characters → many/entry_NNNN.txt).
python3 - <<'PY'
import struct
open("hello.txt", "wb").write(b"Hello, Wombyte!\n")
open("empty.txt", "wb").write(b"")
open("nested.txt", "wb").write(b"nested file\n")
open("big.bin", "wb").write(bytes(((i * 31) + (i >> 8)) & 0xFF for i in range(300000)))
open("unicode.txt", "wb").write("unicode ✓\n".encode())
s = bytearray(1050000)
for k in range(8):
    s[k * 131072:k * 131072 + 4096] = bytes([k + 1]) * 4096
open("sparse.bin", "wb").write(bytes(s))
open("slash.txt", "wb").write(b"slash\n")
open("frag.bin", "wb").write(bytes((i * 13 + (i >> 10)) & 0xFF for i in range(15 * 1024)))
open("gone.txt", "wb").write(b"this file was deleted\n" * 50)

# MacBinary II with data and resource fork (hcopy -m), times 2020-09-13 12:26:40 UTC.
def crc16(b):
    c = 0
    for x in b:
        c ^= x << 8
        for _ in range(8):
            c = ((c << 1) ^ 0x1021) & 0xFFFF if c & 0x8000 else (c << 1) & 0xFFFF
    return c
data = b"data fork\n"
rsrc = bytes((i * 7) & 0xFF for i in range(1000))
name = b"forked.txt"
t = 1600000000 + 2082844800
h = bytearray(128)
h[1] = len(name)
h[2:2 + len(name)] = name
h[65:69] = b"TEXT"
h[69:73] = b"ttxt"
struct.pack_into(">II", h, 83, len(data), len(rsrc))
struct.pack_into(">II", h, 91, t, t)
h[122] = 129
h[123] = 129
struct.pack_into(">H", h, 124, crc16(h[:124]))
pad = lambda b: b + bytes(-len(b) % 128)
open("forked.bin", "wb").write(bytes(h) + pad(data) + pad(rsrc))
PY

# --- hfs.img -------------------------------------------------------------------------
rm -f /out/hfs.img
truncate -s 3M /out/hfs.img
at "$T_OTHER" hformat -l Wombyte /out/hfs.img
at "$T_HELLO" hcopy -r hello.txt :hello.txt
at "$T_OTHER" hcopy -r empty.txt :empty.txt
at "$T_OTHER" hmkdir :dir1
at "$T_OTHER" hmkdir :dir1:dir2
at "$T_OTHER" hcopy -r nested.txt :dir1:dir2:nested.txt
at "$T_OTHER" hcopy -r big.bin :big.bin
# ünïcödé.txt in MacRoman
at "$T_OTHER" hcopy -r unicode.txt $':\x9fn\x95c\x9ad\x8e.txt'
at "$T_OTHER" hcopy -r sparse.bin :sparse.bin
at "$T_OTHER" hcopy -r slash.txt ':12/24.txt'
at "$T_OTHER" hmkdir :many
for i in $(seq 0 149); do
    n=$(printf '%04d' "$i")
    printf 'file %d\n' "$i" > f.txt
    at "$T_OTHER" hcopy -r f.txt ":many:entry_$n.txt"
done
at "$T_OTHER" hcopy -m forked.bin :forked.txt
# Fragmentation → extents overflow tree: 30 gap fillers of 1 KiB each, fill the rest of the volume
# with filler.bin, delete every second gap filler, frag.bin (15 KiB) only fits in 15 pieces.
at "$T_OTHER" hmkdir :holes
head -c 1024 /dev/zero | tr '\0' 'h' > hole.txt
for i in $(seq 0 29); do
    at "$T_OTHER" hcopy -r hole.txt ":holes:hole_$(printf '%02d' "$i").txt"
done
free=$(hvol | sed -n 's/^Volume has \([0-9]*\) bytes free$/\1/p')
head -c "$free" /dev/zero > filler.bin
at "$T_OTHER" hcopy -r filler.bin :filler.bin
for i in $(seq 0 2 29); do
    at "$T_OTHER" hdel ":holes:hole_$(printf '%02d' "$i").txt"
done
at "$T_OTHER" hcopy -r frag.bin :frag.bin
hvol
at "$T_OTHER" hdel :filler.bin
at "$T_OTHER" hmkdir :del
at "$T_OTHER" hcopy -r gone.txt :del:gone.txt
at "$T_OTHER" hdel :del:gone.txt
hls -laR :
humount

# --- apm.img: Apple Partition Map, partition "MacHD" (HFS) and "DosData" (FAT12) --------
rm -f /out/apm.img
truncate -s 12M /out/apm.img
parted -s /out/apm.img mklabel mac
parted -s /out/apm.img mkpart MacHD hfs 64s 8255s
parted -s /out/apm.img mkpart DosData fat16 8256s 24575s
parted -s /out/apm.img unit s print
python3 - <<'PY'
import struct
b = open("/out/apm.img", "rb").read()
bs = struct.unpack(">H", b[2:4])[0]
n = struct.unpack(">I", b[bs + 4:bs + 8])[0]
for i in range(1, n + 1):
    e = b[i * bs:(i + 1) * bs]
    print(i, e[:2], struct.unpack(">II", e[8:16]), e[16:48].rstrip(b"\0"), e[48:80].rstrip(b"\0"))
PY
# Format HFS separately and copy it in (hformat writes into Apple_HFS partitions,
# but parted creates the HFS partition differently depending on the version).
truncate -s $((8192 * 512)) hfs_part.img
at "$T_OTHER" hformat -l MacHD hfs_part.img
at "$T_HELLO" hcopy -r hello.txt :hello.txt
at "$T_OTHER" hcopy -r nested.txt :nested.txt
humount
dd if=hfs_part.img of=/out/apm.img bs=512 seek=64 conv=notrunc
truncate -s $((16320 * 512)) fat_part.img
mkfs.fat -F 12 -n DOSDATA fat_part.img
touch -d "@1614834366" hello.txt
touch -d "@1600000000" nested.txt
mcopy -m -i fat_part.img hello.txt ::hello.txt
mcopy -m -i fat_part.img nested.txt ::nested.txt
dd if=fat_part.img of=/out/apm.img bs=512 seek=8256 conv=notrunc
