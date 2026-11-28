#!/bin/bash
# NTFS with deleted files (ADR 0028), runs in debian:trixie-slim (--privileged, FUSE):
#   docker run --rm --privileged -v $PWD/scripts:/s:ro -v $OUT:/out debian:trixie-slim bash /s/stage_ntfs_deleted.sh
# Deletion is done with ntfs-3g (rm in the mount). Result: /out/ntfs-deleted.img
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq ntfs-3g python3 attr fuse3 >/dev/null
O=/out
rm -f $O/ntfs-deleted.img && truncate -s 8M $O/ntfs-deleted.img
mkntfs -q -F -Q -L DELETED -s 512 -c 4096 $O/ntfs-deleted.img
mkdir -p /mnt/n && ntfs-3g -o streams_interface=xattr $O/ntfs-deleted.img /mnt/n
cd /mnt/n
python3 - <<'PY'
import os
T = 1600000000
def put(path, data, t=T):
    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    with open(path, 'wb') as f:
        f.write(data)
    os.utime(path, (t, t))
put('keep.txt', b'still here\n')
put('gone/big.bin', bytes(((i * 31) + (i >> 8)) & 0xFF for i in range(300000)), 1614834366)
put('gone/resident.txt', b'small resident file\n')
put('gone/stays.txt', b'neighbour\n')
put('trash/sub/inner.bin', bytes((i * 7) & 0xFF for i in range(50000)))
put('trash/note.txt', b'note in deleted directory\n')
put('over.bin', bytes((i * 13 + 5) & 0xFF for i in range(200000)))
put('twice.txt', b'first version\n')
PY
setfattr -n user.note -v "stream of a deleted file" gone/resident.txt
touch -d @1600000000 gone/resident.txt
mkdir cmp && setfattr -h -v 0x00000810 -n system.ntfs_attrib_be cmp
python3 -c "
import os
open('cmp/text.txt','wb').write(b'The quick brown fox jumps over the lazy dog.\n'*2000)
os.utime('cmp/text.txt',(1600000000,1600000000))
"
sync
# delete over.bin and refill all free space: its clusters then belong to filler.bin
rm over.bin
python3 - <<'PY'
import os
with open('filler.bin', 'wb') as f:
    try:
        while True:
            f.write(b'\xAB' * 65536)
            f.flush()
    except OSError:
        pass
os.utime('filler.bin', (1600000000, 1600000000))
PY
sync
# now delete the remaining files: their clusters stay free
rm gone/big.bin gone/resident.txt cmp/text.txt
rm -r trash
# same path deleted twice
rm twice.txt
python3 -c "
import os
open('twice.txt','wb').write(b'second version\n'); os.utime('twice.txt',(1600000000,1600000000))
"
rm twice.txt
cd / && sync && umount /mnt/n
ntfsfix -n $O/ntfs-deleted.img || true
gzip -9nf $O/ntfs-deleted.img
ls -l $O
