#!/bin/bash
# NTFS with shadow copies (VSS, ADR 0028), runs in debian:trixie-slim (--privileged, FUSE):
#   docker run --rm --privileged --device /dev/fuse -v $PWD/scripts:/s:ro -v $OUT:/out debian:trixie-slim bash /s/stage_ntfs_vss.sh
# Three states of the same NTFS (mkntfs + ntfs-3g); from them gen_vss.py builds, following the
# public format description, two volumes: ntfs-vss2.img (shadow copies of states 1 and 2, current
# state 3) and ntfs-vss1.img (shadow copy of state 2, current state 3, with overlays).
# The VSS structures are simulated (no Windows); the NTFS and the deletions are real.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq ntfs-3g python3 attr fuse3 >/dev/null
O=/out
W=$(mktemp -d)
IMG=$W/vol.img
# Device 6 MiB: NTFS in the first 4 MiB (8191 sectors + backup boot sector), rest for the stores.
truncate -s 6M $IMG
mkntfs -q -F -Q -L VSS -s 512 -c 4096 $IMG 8191
mkdir -p /mnt/n
mnt() { ntfs-3g -o streams_interface=xattr $IMG /mnt/n; cd /mnt/n; }
snap() { cd /; sync; umount /mnt/n; cp $IMG $W/s$1.img; ntfscat $IMG '$Bitmap' > $W/s$1.bitmap; }
cat > $W/lib.py <<'PY'
import os
T = 1600000000
def put(path, data, t=T):
    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    with open(path, 'wb') as f:
        f.write(data)
    os.utime(path, (t, t))
def pat(n, mul, add):
    return bytes((i * mul + add + (i >> 8)) & 0xFF for i in range(n))
def fill(path):
    # fills all free space (the file must already exist)
    with open(path, 'ab') as f:
        try:
            while True:
                f.write(b'\xAB' * 4096)
                f.flush()
        except OSError:
            pass
    os.utime(path, (T, T))
PY
export PYTHONPATH=$W

# State 1
mnt
python3 - <<'PY'
from lib import *
put('keep.txt', b'still here\n')
put('changing.txt', b'version one\n')
put('docs/report.txt', b'report\n')
put('old/early.bin', pat(60000, 31, 0), 1614834366)
put('old/early.txt', b'deleted before the second snapshot\n')
put('both/twice.bin', pat(40000, 7, 1))
put('over.bin', pat(50000, 13, 5))
put('fill1.bin', b'')
PY
setfattr -n user.note -v "stream in a snapshot" old/early.txt
touch -d @1600000000 old/early.txt
snap 1

# State 2: old/ deleted and overwritten, twice.bin rewritten, mid/only2.bin new
mnt
rm -r old
python3 - <<'PY'
from lib import *
put('changing.txt', b'version two\n')
put('both/twice.bin', pat(45000, 11, 2))
put('mid/only2.bin', pat(30000, 17, 3))
put('fill2.bin', b'')
fill('fill1.bin')
PY
snap 2

# State 3 (current): over.bin, both/, mid/ deleted; fill1.bin gone, fill2.bin fills everything
mnt
rm -r both mid over.bin fill1.bin
python3 - <<'PY'
from lib import *
put('changing.txt', b'version three\n')
fill('fill2.bin')
PY
cd /; sync; umount /mnt/n

python3 /s/gen_vss.py --out $O/ntfs-vss2.img --snapshot $W/s1.img $W/s1.bitmap \
    --snapshot $W/s2.img $W/s2.bitmap --current $IMG --list-entries 6
python3 /s/gen_vss.py --out $O/ntfs-vss1.img --snapshot $W/s2.img $W/s2.bitmap \
    --current $IMG --overlay
gzip -9nf $O/ntfs-vss1.img $O/ntfs-vss2.img
ls -l $O
