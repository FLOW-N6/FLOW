#!/bin/bash
# Runs inside debian:bookworm (privileged). Builds /out/reiserfs.img (format 3.6) and
# /out/reiserfs35.img (format 3.5): mkreiserfs (reiserfsprogs) and the ReiserFS driver of the
# Debian User-Mode-Linux kernel 6.1 (the WSL2 host kernel and trixie's 6.12 lack ReiserFS).
# reiserfs.img: standard tree (make_tree.py; many/ spans several leaves), tail/mixed.bin (two
# indirect blocks plus a tail in a direct item), tail/small.txt (direct item only) and gone/
# with keep.txt and two deleted files (tail and indirect), written, synced, removed, synced.
# reiserfs35.img: Linux 6.1 rejects the 3.5 directory items it writes itself for new
# directories (shorter than entry_count * 24 bytes), so the 3.5 image is flat: hello.txt,
# big.bin, mixed.bin, small.txt and the same two deleted files in the root directory. The root
# directory item of mkreiserfs is padded first (reiserfs35_pad.py) so that it mounts at all.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq reiserfsprogs user-mode-linux python3 kmod >/dev/null
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
dpkg-query -W reiserfsprogs user-mode-linux
rm -rf /tree && python3 /s/make_tree.py /tree
for v in 3.6 3.5; do
    img=/out/reiserfs.img
    [ $v = 3.5 ] && img=/out/reiserfs35.img
    rm -f $img && truncate -s 12M $img
    mkreiserfs -q -f -f --format $v -b 4096 -s 513 -l wombyte $img
done
python3 /s/reiserfs35_pad.py /out/reiserfs35.img
cat > /tmp/files.py <<'PEOF'
import os, sys
r, mode = sys.argv[1], sys.argv[2]
def w(p, data):
    p = os.path.join(r, p)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.utime(p, (1600000000, 1600000000))
pre = "" if mode == "flat" else "tail/"
gone = "" if mode == "flat" else "gone/"
if mode == "flat":
    w("hello.txt", open("/tree/hello.txt", "rb").read())
    os.utime(os.path.join(r, "hello.txt"), (1614834366, 1614834366))
    w("big.bin", open("/tree/big.bin", "rb").read())
w(pre + "mixed.bin", bytes((i * 7 + 3) & 0xFF for i in range(9000)))
w(pre + "small.txt", b"small tail\n" * 5)
w(gone + "keep.txt", b"kept\n")
if mode != "flat":
    os.utime(os.path.join(r, "tail"), (1600000000, 1600000000))
os.sync()
for name, data in (("deleted_tail.txt", b"deleted reiserfs tail\n" * 20),
                   ("deleted_big.bin", bytes((i * 13 + 5) & 0xFF for i in range(20000)))):
    w(gone + name, data)
os.sync()
for name in ("deleted_tail.txt", "deleted_big.bin"):
    os.remove(os.path.join(r, gone + name))
if mode != "flat":
    os.utime(os.path.join(r, "gone"), (1600000000, 1600000000))
os.sync()
PEOF
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe reiserfs 2>/dev/null
mkdir -p /mnt/a /mnt/b
if mount -t reiserfs /dev/ubda /mnt/a; then
    cp -a --sparse=always /tree/. /mnt/a/ && sync
    python3 /tmp/files.py /mnt/a tree && umount /mnt/a && echo REISER_OK_36
fi
if mount -t reiserfs -o nouser_xattr,noacl /dev/ubdb /mnt/b; then
    python3 /tmp/files.py /mnt/b flat && umount /mnt/b && echo REISER_OK_35
fi
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
{ TMPDIR=/tmp timeout 600 linux mem=256M ubd0=/out/reiserfs.img ubd1=/out/reiserfs35.img root=/dev/root \
    rootfstype=hostfs rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } \
    | tee /tmp/uml.log | tail -5
grep -q REISER_OK_36 /tmp/uml.log
grep -q REISER_OK_35 /tmp/uml.log
reiserfsck --check -y /out/reiserfs.img
# the padded root item leaves the directory size in the root stat data 13 bytes short
reiserfsck --fix-fixable -y /out/reiserfs35.img || [ $? -le 1 ]
reiserfsck --check -y /out/reiserfs35.img
