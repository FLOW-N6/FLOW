#!/bin/bash
# Deleted files on FAT12/16/32 (mtools) and exFAT (exfat-fuse), ADR 0028.
# Usage: docker run --rm --privileged --device /dev/fuse -v scripts:/s:ro -v out:/out \
#         debian:trixie-slim bash /s/stage_deleted_fat.sh
# Contents per image (mtime 1600000000, TZ=UTC):
#   keep.txt, tail.txt                          kept
#   OVERW.BIN (6000 B)                          deleted, clusters then taken by
#   overwriter_with_a_long_name.bin (8000 B)    allocated (kept)
#   a_deleted_file_with_a_long_name.txt (5000 B) deleted
#   DELSHORT.TXT ("short deleted\n")            deleted, 8.3 name only (FAT)
#   gone/inner_deleted_document.txt, gone/sub/deep.txt  directory deleted recursively
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8 TZ=UTC
apt-get update -qq
apt-get install -y -qq dosfstools mtools exfatprogs exfat-fuse fuse3 python3 >/dev/null
O=/out
T=/t && rm -rf $T && mkdir -p $T/a/gone/sub $T/b
python3 - <<'PY'
def pat(n, k): return bytes((i * k + (i >> 8)) & 0xFF for i in range(n))
w = lambda p, d: open('/t/' + p, 'wb').write(d)
w('a/keep.txt', b'keep\n')
w('a/OVERW.BIN', pat(6000, 7))
w('a/a_deleted_file_with_a_long_name.txt', pat(5000, 13))
w('a/DELSHORT.TXT', b'short deleted\n')
w('a/gone/inner_deleted_document.txt', pat(3000, 3))
w('a/gone/sub/deep.txt', b'deep deleted\n')
w('a/tail.txt', b'tail\n')
w('b/overwriter_with_a_long_name.bin', pat(8000, 5))
PY
find $T -exec touch -d @1600000000 {} +
ORDER="keep.txt OVERW.BIN a_deleted_file_with_a_long_name.txt DELSHORT.TXT gone tail.txt"
for spec in "fat12 12 4M 4" "fat16 16 8M 1" "fat32 32 40M 1"; do
    set -- $spec
    I=$O/deleted-$1.img
    rm -f $I && truncate -s $3 $I
    mkfs.fat -F $2 -s $4 -i 12345678 -n WOMBYTE $I >/dev/null
    for f in $ORDER; do mcopy -s -m -i $I $T/a/$f ::/; done
    mdel -i $I ::/OVERW.BIN
    # FAT32: mtools continues searching from the FSInfo hint "next free cluster"; reset to 2
    # (only a hint) so the new file occupies the freed clusters.
    [ $2 = 32 ] && printf '\002\000\000\000' | dd of=$I bs=1 seek=$((512 + 492)) conv=notrunc status=none
    mcopy -m -i $I $T/b/overwriter_with_a_long_name.bin ::/
    mdel -i $I ::/a_deleted_file_with_a_long_name.txt ::/DELSHORT.TXT
    mdeltree -i $I ::/gone
    mdir -i $I -/ ::/
    gzip -9nf $I
done
I=$O/deleted-exfat.img
rm -f $I && truncate -s 8M $I
mkfs.exfat -L WOMBYTE $I >/dev/null
LOOP=$(losetup -f --show $I)
M=/mnt/x && mkdir -p $M
mnt() { mount.exfat-fuse $LOOP $M; }
umnt() { sync && umount $M; }
mnt
for f in $ORDER; do cp -r --preserve=timestamps $T/a/$f $M/; done
umnt; mnt
rm $M/OVERW.BIN
umnt; mnt
cp --preserve=timestamps $T/b/overwriter_with_a_long_name.bin $M/
umnt; mnt
rm $M/a_deleted_file_with_a_long_name.txt $M/DELSHORT.TXT
rm -r $M/gone
ls -la $M
umnt
losetup -d $LOOP
gzip -9nf $I
chmod a+rw $O/deleted-*.img.gz
