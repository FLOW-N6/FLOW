#!/bin/bash
# FAT32 with more than 65 536 clusters and deleted files above cluster 65 536
# (ADR 0028, zeroed high word of the start cluster). Needs only dosfstools, mtools, python3:
#   bash stage_fat32_highword.sh <output-dir>
# mtools allocates clusters from the FSInfo hint "next free cluster"; the hint is set
# so that `dir/` lands at cluster 70 000 (high word 1) and `blocker.bin` occupies exactly the
# clusters with the same low 16 bits (70 000 − 65 536 = 4464 …). The image stays
# almost empty (sparse, highly compressible). The test itself simulates zeroing the high
# words (Windows behavior).
#   keep.txt, blocker.bin, dir/near.txt              kept
#   dir/GONE.BIN (3000 B), dir/a_deleted_file_with_a_long_name.txt (5000 B),
#   dir/EMPTY.BIN (2000 zero bytes), dir/sub/deep.txt  deleted (mdel, mdeltree)
set -euo pipefail
export LC_ALL=C.UTF-8 TZ=UTC
O=${1:-/out}
T=$(mktemp -d)
mkdir -p $T/dir/sub
python3 - $T <<'PY'
import sys
def pat(n, k): return bytes((i * k + (i >> 8)) & 0xFF for i in range(n))
w = lambda p, d: open(sys.argv[1] + '/' + p, 'wb').write(d)
w('keep.txt', b'keep\n')
w('blocker.bin', pat(40 * 512, 11))
w('dir/near.txt', b'near\n')
w('dir/GONE.BIN', pat(3000, 7))
w('dir/a_deleted_file_with_a_long_name.txt', pat(5000, 13))
w('dir/EMPTY.BIN', bytes(2000))
w('dir/sub/deep.txt', b'deep deleted\n')
PY
find $T -exec touch -d @1600000000 {} +
I=$O/fat32-highword.img
rm -f $I && truncate -s 72M $I
mkfs.fat -F 32 -s 1 -S 512 -i 12345678 -n WOMBYTE $I >/dev/null
hint() { python3 -c "import sys,struct; f=open(sys.argv[1],'r+b'); f.seek(512+492); f.write(struct.pack('<I',int(sys.argv[2])))" $I $1; }
mcopy -m -i $I $T/keep.txt ::/
hint 70000
mmd -i $I ::/dir
for f in near.txt GONE.BIN a_deleted_file_with_a_long_name.txt EMPTY.BIN sub; do
    mcopy -s -m -i $I $T/dir/$f ::/dir/
done
hint 4464
mcopy -m -i $I $T/blocker.bin ::/
mdel -i $I ::/dir/GONE.BIN ::/dir/a_deleted_file_with_a_long_name.txt ::/dir/EMPTY.BIN
mdeltree -i $I ::/dir/sub
mdir -i $I -/ ::/
rm -rf $T
gzip -9nf $I
