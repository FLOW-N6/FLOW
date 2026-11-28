#!/bin/bash
# Runs inside debian:trixie-slim (privileged). Builds /out/jfs.img: mkfs.jfs (jfsutils) and
# the JFS driver of the Debian User-Mode-Linux kernel (built in, the WSL2 host kernel lacks
# JFS). Contents: standard tree (make_tree.py), frag/a.bin + frag/b.bin (xtree with an
# internal root and external leaf pages), many/ (dtree with external pages) and gone/ with
# keep.txt, short.txt and one deleted file (written, synced, removed, synced). JFS overwrites
# the low 16 bits of the inode number in freed dtree slots; the reader names a free inode
# only when that is unambiguous, so the image contains exactly one deleted file.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq jfsutils user-mode-linux python3 kmod >/dev/null
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
dpkg-query -W jfsutils user-mode-linux
rm -rf /tree && python3 /s/make_tree.py /tree
rm -f /out/jfs.img && truncate -s 32M /out/jfs.img
mkfs.jfs -q -L wombyte /out/jfs.img
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe nls_utf8
mkdir -p /mnt/j
# iocharset=utf8: otherwise the kernel stores every UTF-8 byte as one UTF-16 unit
mount -t jfs -o iocharset=utf8 /dev/ubda /mnt/j || exit 1
mkdir /mnt/j/gone
python3 - <<'PEOF'
import os
for name, data in (("keep.txt", b"kept\n"),
                   ("deleted_file_with_a_long_name.txt", b"deleted jfs file\n" * 300),
                   ("short.txt", b"short deleted\n" * 10)):
    p = "/mnt/j/gone/" + name
    with open(p, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.utime(p, (1600000000, 1600000000))
PEOF
sync
cp -a --sparse=always /tree/. /mnt/j/
python3 /s/extras.py frag /mnt/j
sync
rm /mnt/j/gone/deleted_file_with_a_long_name.txt
touch -d @1600000000 /mnt/j/gone
sync && umount /mnt/j && echo JFS_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
{ TMPDIR=/tmp linux mem=256M ubd0=/out/jfs.img root=/dev/root rootfstype=hostfs rootflags=/ rw \
    init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
grep -q JFS_OK /tmp/uml.log
fsck.jfs -n /out/jfs.img
