#!/bin/bash
# Runs inside debian:trixie-slim (no privileges needed). Builds the EROFS test images into /out.
#   docker run --rm -v "$PWD/scripts:/s:ro" -v "$OUT:/out" debian:trixie-slim bash /s/stage_erofs.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq erofs-utils python3 >/dev/null
python3 /s/make_tree.py /tree
# x/: incompressible data (plain pclusters), text with a tail (ztailpacking), half-compressible
# data and the same data behind a 7-byte prefix (dedupe with partial references)
python3 - <<'PY'
import os
def rnd(n, x):
    out = bytearray()
    for _ in range(n):
        x ^= (x << 13) & 0xFFFFFFFF; x ^= x >> 17; x ^= (x << 5) & 0xFFFFFFFF
        out.append(x & 0xFF)
    return bytes(out)
text = b"".join(b"line %05d: the quick brown fox\n" % i for i in range(2000))[:50001]
os.makedirs("/tree/x")
semi = bytes(b & 0x03 for b in rnd(20000, 2))
for name, data in [("random.bin", rnd(9000, 1)), ("text.bin", text), ("semi.bin", semi),
                   ("dup.bin", b"prefix!" + semi)]:
    with open(f"/tree/x/{name}", "wb") as f:
        f.write(data)
    os.utime(f"/tree/x/{name}", (1600000000, 1600000000))
os.utime("/tree/x", (1600000000, 1600000000))
PY
O=/out
mk() { # name, options...
    local name=$1; shift
    rm -f $O/$name.img
    # -T + --mkfs-time + --preserve-mtime: build time 1600000000, real mtimes kept; files with mtime == build time get compact (32-byte) inodes,
    # hello.txt an extended one
    mkfs.erofs -d0 -T1600000000 --mkfs-time --preserve-mtime --all-root -U 01234567-89ab-cdef-0123-456789abcdef \
        "$@" $O/$name.img /tree
    gzip -9nf $O/$name.img
}
mk erofs-plain
mk erofs-chunked --chunksize=8192
mk erofs-lz4 -zlz4
mk erofs-lz4hc -zlz4hc,level=12 -C65536 -Eztailpacking
mk erofs-lzma -zlzma -C16384 -Eztailpacking
mk erofs-deflate -zdeflate -Elegacy-compress
mk erofs-zstd -zzstd -C32768
# dedupe: dup.bin reuses the pclusters of semi.bin (partial references)
mk erofs-dedupe -zlz4 -Ededupe
# fragments without dedupe -> interlaced plain pclusters
mk erofs-frag -zlz4hc -Efragments
mkfs.erofs -V | head -1
