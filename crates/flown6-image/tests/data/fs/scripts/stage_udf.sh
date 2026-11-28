#!/bin/bash
# Runs inside debian:trixie-slim (privileged, loop devices). Builds the UDF test images into
# /out with mkudffs (udftools) and the host kernel's UDF driver (writes up to UDF 2.01);
# udf-bridge.img with genisoimage -udf (ISO 9660 + UDF 1.02); udf_tools.py adds what no
# Linux tool writes (Metadata Partition, packet-writing steps on a VAT disc).
#   docker run --rm --privileged -v "$PWD/scripts":/s:ro -v "$WORK/out":/out \
#       debian:trixie-slim bash /s/stage_udf.sh
#   for f in "$WORK"/out/udf*.img; do gzip -9 -n -c "$f" > "$(basename "$f").gz"; done
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq udftools genisoimage python3 >/dev/null
python3 /s/make_tree.py /tree
python3 /s/make_tree.py /tree-nolink --no-symlink
O=/out
mkdir -p /mnt/u
fill() { # image, extra mount options
    mount -o loop${2:+,$2} "$1" /mnt/u
    cp -a /tree/. /mnt/u/
    sync
}
# UDF 1.02, 512-byte blocks (hard disk), strategy 4, short ADs
rm -f $O/udf102.img && truncate -s 6M $O/udf102.img
mkudffs -m hd -r 1.02 -b 512 --ad=short --uuid=0123456789abcdef --label=WOMBYTE $O/udf102.img
fill $O/udf102.img && umount /mnt/u
# UDF 1.50 on CD-RW: sparable partition with sparing tables, packets of 32 blocks
rm -f $O/udf150.img && truncate -s 8M $O/udf150.img
mkudffs -m cdrw -r 1.50 --uuid=0123456789abcdef --label=WOMBYTE $O/udf150.img
fill $O/udf150.img bs=2048 && umount /mnt/u
# UDF 2.01, strategy 4096, extended file entries, long ADs; deleted files (mounted with
# nostrict so the kernel keeps the ICB of deleted FIDs)
rm -f $O/udf201.img && truncate -s 6M $O/udf201.img
mkudffs -m hd -r 2.01 -b 2048 --strategy=4096 --ad=long --uuid=0123456789abcdef --label=WOMBYTE $O/udf201.img
fill $O/udf201.img nostrict
# The kernel truncates a deleted file when its inode is released, so the image is copied
# while the deleted files and directory are still open (as a crash or live acquisition would)
python3 - <<'PY'
import os, shutil
os.makedirs('/mnt/u/trash/sub')
open('/mnt/u/gone.txt', 'wb').write(b'this file was deleted\n')
open('/mnt/u/trash/sub/inner.bin', 'wb').write(bytes(range(256)) * 40)
for p in ('/mnt/u/gone.txt', '/mnt/u/trash/sub/inner.bin'):
    os.utime(p, (1600000000, 1600000000))
os.sync()
fds = [os.open(p, os.O_RDONLY) for p in ('/mnt/u/gone.txt', '/mnt/u/trash/sub/inner.bin', '/mnt/u/trash/sub')]
os.unlink('/mnt/u/gone.txt')
os.unlink('/mnt/u/trash/sub/inner.bin')
os.rmdir('/mnt/u/trash/sub')
os.sync()
shutil.copyfile('/out/udf201.img', '/tmp/udf201.snap')
for fd in fds:
    os.close(fd)
PY
umount /mnt/u
mv /tmp/udf201.snap $O/udf201.img
check() { # image, mount options, source tree
    mount -o loop,ro${2:+,$2} "$1" /mnt/u
    diff -r --no-dereference "$3" /mnt/u
    umount /mnt/u
}
# UDF 2.50/2.60 with Metadata Partition: mkudffs only writes these with a VAT on write-once
# media and the kernel cannot write them, so a kernel-filled 2.01 image (2048- and
# 4096-byte blocks) is converted by udf_tools.py meta and checked by a read-only mount
for spec in "250 2048 0x0250" "260 4096 0x0260"; do
    set -- $spec
    rm -f $O/udf$1.img && truncate -s 8M $O/udf$1.img
    mkudffs -m hd -r 2.01 -b $2 --ad=long --uuid=0123456789abcdef --label=WOMBYTE $O/udf$1.img
    fill $O/udf$1.img bs=$2 && umount /mnt/u
    python3 /s/udf_tools.py meta $O/udf$1.img $3
    check $O/udf$1.img bs=$2 /tree
done
# VAT discs (CD-R): mkudffs writes the VAT as last block; the image ends there. Two packet
# writing steps are appended by udf_tools.py vat (step 2 deletes a.txt and rewrites b.bin).
# The kernel cannot read the UDF 1.50 VAT that mkudffs writes into the ICB behind extended
# attributes (it ignores the EA length there), so only 2.01/2.60 are checked by mounting.
mkdir -p /vat1 /vat2
printf 'first version of a\n' > /vat1/a.txt
python3 -c "open('/vat1/b.bin','wb').write(bytes((i*7)&255 for i in range(5000)))"
python3 -c "open('/vat2/b.bin','wb').write(bytes((i*11+3)&255 for i in range(6000)))"
printf 'third file\n' > /vat2/c.txt
for r in 1.50 2.01 2.60; do
    n=$(echo $r | tr -d .)
    rm -f $O/udfvat$n.img && truncate -s 32M $O/udfvat$n.img
    vb=$(mkudffs -m cdr -r $r --uuid=0123456789abcdef --label=WOMBYTE $O/udfvat$n.img |
        sed -n 's/^vatblock=//p')
    truncate -s $(( (vb + 1) * 2048 )) $O/udfvat$n.img
    python3 /s/udf_tools.py vat $O/udfvat$n.img 1
    [ $n = 150 ] || check $O/udfvat$n.img bs=2048 /vat1
    python3 /s/udf_tools.py vat $O/udfvat$n.img 2
    [ $n = 150 ] || check $O/udfvat$n.img bs=2048 /vat2
done
# Bridge disc: ISO 9660 (Rock Ridge, Joliet) + UDF 1.02 sharing the same file data
genisoimage -quiet -udf -R -J -V WOMBYTE -o $O/udf-bridge.img /tree-nolink
ls -l $O
