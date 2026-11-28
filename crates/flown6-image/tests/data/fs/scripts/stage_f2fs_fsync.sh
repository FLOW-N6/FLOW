#!/bin/bash
# Stage (debian:trixie-slim, privileged): F2FS image with files written via fsync without a
# checkpoint (roll-forward chain, ADR 0028): kernel driver in User-Mode Linux; after the fsyncs
# the machine is powered off without umount/sync. Result: /out/f2fs-fsync.img; as a check
# a second run mounts a copy (the driver replays the chain) and lists the files
# (`RF_VERIFY` lines in the log).
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq f2fs-tools user-mode-linux python3 kmod >/dev/null
O=/out
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
rm -f $O/f2fs-fsync.img && truncate -s 64M $O/f2fs-fsync.img
mkfs.f2fs -q -f -l wombyte -O extra_attr,inode_checksum,inode_crtime,sb_checksum $O/f2fs-fsync.img
cat > /tmp/fill.py <<'PEOF'
import os, sys

def blocks(tag, first, count):
    # Block k = (k as u32 LE + 4-byte tag) × 512: unique per block, compresses well.
    return b"".join((k.to_bytes(4, "little") + tag) * 512 for k in range(first, first + count))

def write(path, data, mode="wb", mtime=1600000000):
    # Set times before the fsync: only what the fsync writes survives.
    with open(path, mode) as f:
        f.write(data)
        f.flush()
        os.utime(path, (mtime, mtime))
        os.fsync(f.fileno())

m = sys.argv[2]
if sys.argv[1] == "create":
    os.makedirs(m + "/d")
    os.makedirs(m + "/trash")
    write(m + "/keep.txt", b"keep me\n")
    write(m + "/base.bin", blocks(b"BASE", 0, 20))
    write(m + "/trash/old.bin", blocks(b"OLDF", 0, 30))
else:
    # After the checkpoint: new files (inode only, inode + direct node, inline data) and
    # an extended existing file, each with fsync. nosync.txt stays in the page cache.
    write(m + "/d/new.bin", blocks(b"NEWF", 0, 300), mtime=1614834366)
    write(m + "/d/big.bin", blocks(b"BIGF", 0, 1100))
    write(m + "/inline.txt", b"fsynced inline file\n")
    write(m + "/base.bin", blocks(b"BASE", 20, 5), mode="ab")
    with open(m + "/nosync.txt", "w") as f:
        f.write("never synced\n")
PEOF
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe f2fs
mkdir -p /mnt/f
mount -t f2fs -o nodiscard /dev/ubda /mnt/f || exit 1
python3 /tmp/fill.py create /mnt/f && sync
rm -r /mnt/f/trash && sync
python3 /tmp/fill.py fsync /mnt/f && echo F2FS_OK
# Power off without umount and without sync: the last checkpoint does not know the new files.
echo o > /proc/sysrq-trigger
sleep 30
IEOF
cat > /tmp/verify.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe f2fs
mkdir -p /mnt/f
mount -t f2fs -o nodiscard /dev/ubda /mnt/f || exit 1
cd /mnt/f && for f in $(find . -type f | sort); do
  echo "RF_VERIFY $f $(stat -c '%s %Y' $f) $(md5sum < $f | cut -c1-32)"
done
cd / && umount /mnt/f && echo VERIFY_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh /tmp/verify.sh
{ TMPDIR=/tmp linux mem=256M ubd0=$O/f2fs-fsync.img root=/dev/root \
    rootfstype=hostfs rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
grep -q F2FS_OK /tmp/uml.log
cp $O/f2fs-fsync.img /tmp/verify.img
{ TMPDIR=/tmp linux mem=256M ubd0=/tmp/verify.img root=/dev/root \
    rootfstype=hostfs rootflags=/ rw init=/tmp/verify.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml2.log | grep -a -E "RF_VERIFY|VERIFY_OK|recover|F2FS-fs"
grep -q VERIFY_OK /tmp/uml2.log
