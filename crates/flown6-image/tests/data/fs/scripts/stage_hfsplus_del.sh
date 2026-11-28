#!/bin/bash
# Runs inside debian:trixie-slim. Fills the empty HFS+ volume /out/hfsplus-del.img (made by
# `mkfs.hfsplus` in ubuntu:24.04, see below) with the real kernel driver in User-Mode-Linux,
# then deletes files so that catalog remnants stay behind (ADR 0028):
#   docker run --rm -v $WORK/out:/out ubuntu:24.04 bash -c 'apt-get update -qq &&
#     apt-get install -y -qq hfsprogs >/dev/null && truncate -s 6M /out/hfsplus-del.img &&
#     mkfs.hfsplus -v WombyteDel /out/hfsplus-del.img'
#   docker run --rm -v $HERE/scripts:/s:ro -v $WORK/out:/out debian:trixie-slim bash /s/stage_hfsplus_del.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq user-mode-linux python3 kmod >/dev/null
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
cat > /tmp/fill.py <<'PEOF'
import os, sys
m, step = sys.argv[1], sys.argv[2]
T = 1600000000
def put(p, data, t=T):
    p = os.path.join(m, p)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f:
        f.write(data); f.flush(); os.fsync(f.fileno())
    os.utime(p, (t, t))
def pat(n, seed):
    return bytes(((i * seed) + (i >> 8)) & 0xFF for i in range(n))
GONE = [("zz_gone/deleted_big.bin", pat(200000, 13)),
        ("zz_gone/deleted_one.txt", b"deleted file one\n" * 50)]
GONE += [("zz_gone/many_with_a_fairly_long_file_name_%03d.txt" % i, b"gone %d\n" % i)
         for i in range(60)]
GONE += [("zz_gone/sub/inner.txt", b"inner file in a deleted folder\n")]
if step == "fill":
    put("hello.txt", b"Hello, Wombyte!\n", 1614834366)
    put("keep/keep.txt", b"keep me\n")
    put("keep/big.bin", pat(100000, 31))
    # Catalog keys sort by (parent CNID, name): create in key order ...
    for p, data in GONE:
        put(p, data)
    put("zz_gone/zz_overwritten.bin", pat(40000, 7))
elif step == "del1":
    # last record of its leaf: stays intact in the slack
    os.remove(os.path.join(m, "zz_gone/zz_overwritten.bin"))
elif step == "over":
    # first fit: takes the blocks just freed
    put("filler.bin", b"\xEE" * 40000)
elif step == "del2":
    # ... and delete in reverse key order, so each removed record is the last of its leaf
    for p, _ in reversed(GONE):
        os.remove(os.path.join(m, p))
        if p.endswith("inner.txt"):
            os.rmdir(os.path.join(m, "zz_gone/sub"))
PEOF
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe hfsplus
mkdir -p /mnt/h
for step in fill del1 over del2; do
    mount -t hfsplus /dev/ubda /mnt/h && python3 /tmp/fill.py /mnt/h $step && sync && umount /mnt/h || exit 1
done
echo HFSDEL_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
{ TMPDIR=/tmp linux mem=256M ubd0=/out/hfsplus-del.img root=/dev/root rootfstype=hostfs \
    rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
grep -q HFSDEL_OK /tmp/uml.log
