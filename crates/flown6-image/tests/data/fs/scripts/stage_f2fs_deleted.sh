#!/bin/bash
# Stage (debian:trixie-slim, privileged): F2FS image with deleted files (ADR 0028), filled
# and emptied by the real kernel driver in User-Mode Linux. Result: /out/f2fs-deleted.img
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq f2fs-tools user-mode-linux python3 kmod >/dev/null
O=/out
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
rm -f $O/f2fs-deleted.img && truncate -s 64M $O/f2fs-deleted.img
mkfs.f2fs -q -f -l wombyte -O extra_attr,inode_checksum,inode_crtime,sb_checksum $O/f2fs-deleted.img
cat > /tmp/fill.py <<'PEOF'
import os, sys

def blocks(tag, first, count):
    # Block k = (k as u32 LE + 4-byte tag) × 512: unique per block, compresses well.
    return b"".join((k.to_bytes(4, "little") + tag) * 512 for k in range(first, first + count))

def write(path, tag, count, mtime=1600000000):
    with open(path, "wb") as f:
        f.write(blocks(tag, 0, count))
        f.flush(); os.fsync(f.fileno())
    os.utime(path, (mtime, mtime))

m = sys.argv[2]
if sys.argv[1] == "create":
    with open(m + "/keep.txt", "w") as f:
        f.write("keep me\n")
    os.makedirs(m + "/trash/sub")
    # over.bin first: it lands in the frontmost data segments, which become free after the
    # deletion and which the driver reallocates first.
    write(m + "/trash/over.bin", b"OVER", 1024)
    # gone.bin (5 MiB, needs a direct node block) in ten steps with fsync: the
    # inode block remains in several versions. pin.bin is kept.
    g = open(m + "/trash/gone.bin", "wb"); p = open(m + "/pin.bin", "wb")
    for i in range(10):
        g.write(blocks(b"GONE", i * 128, 128)); g.flush(); os.fsync(g.fileno())
        p.write(blocks(b"PINN", i, 1)); p.flush(); os.fsync(p.fileno())
    g.close(); p.close()
    os.utime(m + "/trash/gone.bin", (1600000000, 1614834366))
    with open(m + "/trash/gone.txt", "w") as f:
        f.write("deleted inline file\n")
    os.utime(m + "/trash/gone.txt", (1600000000, 1600000000))
    with open(m + "/trash/sub/deep.bin", "wb") as f:
        f.write(blocks(b"DEEP", 0, 3)[:10000])
    os.utime(m + "/trash/sub/deep.bin", (1600000000, 1600000000))
else:
    # New data: the driver allocates free segments from the front (alloc_mode=reuse) and,
    # once the current segment is full, overwrites some of over.bin's blocks.
    write(m + "/filler.bin", b"FILL", 700)
    with open(m + "/after.txt", "w") as f:
        f.write("after\n")
PEOF
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe f2fs
mkdir -p /mnt/f
# nodiscard: otherwise the driver discards freed blocks immediately (UML ubd implements discard).
mount -t f2fs -o alloc_mode=reuse,nodiscard /dev/ubda /mnt/f || exit 1
python3 /tmp/fill.py create /mnt/f && sync
rm -r /mnt/f/trash && sync
python3 /tmp/fill.py refill /mnt/f && sync
umount /mnt/f && echo F2FS_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
{ TMPDIR=/tmp linux mem=256M ubd0=$O/f2fs-deleted.img root=/dev/root \
    rootfstype=hostfs rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
grep -q F2FS_OK /tmp/uml.log
fsck.f2fs $O/f2fs-deleted.img >/dev/null
