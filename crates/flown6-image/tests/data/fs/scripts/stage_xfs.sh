#!/bin/bash
# Runs inside debian:trixie-slim (no privileges needed). Builds xfs.img (v5: CRC, ftype,
# bigtime, nrext64, finobt, rmapbt, sparse inodes, reflink) and xfs4.img (v4, -m crc=0)
# into /out. Both are filled by the real XFS driver of User-Mode-Linux (the WSL2 host kernel
# lacks XFS v4). mkfs.xfs refuses file systems below 300 MiB and gzip cannot compress zeros
# better than ~1:1000, so the images are gzipped twice (*.img.gz.gz, ~130 KB and ~65 KB).
# Usage: docker run --rm -v "$PWD/scripts":/s:ro -v "$OUT":/out debian:trixie-slim bash /s/stage_xfs.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq xfsprogs user-mode-linux python3 >/dev/null
python3 /s/make_tree.py /tree
python3 /s/extras.py far /tree
O=/out
rm -f $O/xfs.img $O/xfs4.img
truncate -s 300M $O/xfs.img $O/xfs4.img
mkfs.xfs -q -f -L buddler -m uuid=01234567-89ab-cdef-0123-456789abcdef $O/xfs.img
mkfs.xfs -q -f -L buddler4 -m crc=0,uuid=01234567-89ab-cdef-0123-456789abcde4 $O/xfs4.img
cat > /tmp/fill.sh <<'FEOF'
#!/bin/sh
# $1 = mount point. Standard tree, fragmented files (BMBT), then two deleted files.
set -e
cp -a --sparse=always /tree/. $1/
# allocsize=4k (mount option) keeps speculative preallocation from merging the pieces
python3 /s/extras.py frag $1
python3 - $1 <<'PEOF'
import os, sys
d = sys.argv[1]
def pat(n, seed):
    return bytes(((i * seed) + (i >> 9)) & 0xFF for i in range(n))
for p, n, s in (("many/deleted.bin", 3 * 4096 + 100, 7), ("gone.bin", 20000, 11)):
    with open(os.path.join(d, p), "wb") as f:
        f.write(pat(n, s))
        f.flush()
        os.fsync(f.fileno())
os.sync()
PEOF
sync
rm $1/many/deleted.bin $1/gone.bin
sync
FEOF
chmod +x /tmp/fill.sh
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
mkdir -p /mnt/a /mnt/b
mount -t xfs -o allocsize=4k /dev/ubda /mnt/a && /tmp/fill.sh /mnt/a && umount /mnt/a && echo XFS5_OK
mount -t xfs -o allocsize=4k /dev/ubdb /mnt/b && /tmp/fill.sh /mnt/b && umount /mnt/b && echo XFS4_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
{ TMPDIR=/tmp linux mem=256M ubd0=$O/xfs.img ubd1=$O/xfs4.img root=/dev/root \
    rootfstype=hostfs rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | grep -i "xfs\|error\|fail" | tail -20
grep -q XFS5_OK /tmp/uml.log
grep -q XFS4_OK /tmp/uml.log
xfs_repair -n $O/xfs.img
xfs_repair -n $O/xfs4.img
for f in xfs xfs4; do
    xfs_info $O/$f.img
    for p in frag/a.bin frag/b.bin big.bin sparse.bin many; do
        echo "$f $p: $(xfs_db -r -c "path /$p" -c "print core.format core.nextents" $O/$f.img | tr '\n' ' ')"
    done
    xfs_db -r -c "path /" -c "print core.format" $O/$f.img
done
for f in xfs xfs4; do
    gzip -9 -n -c $O/$f.img | gzip -9 -n > $O/$f.img.gz.gz
done
ls -l $O/*.img.gz.gz
