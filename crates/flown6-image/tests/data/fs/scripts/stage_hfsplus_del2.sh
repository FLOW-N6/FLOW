#!/bin/bash
# Runs inside debian:trixie-slim. Fills the empty journaled HFS+ volume /out/hfsplus-del2.img
# (made by `mkfs.hfsplus -J` in ubuntu:24.04) with the real kernel driver in User-Mode-Linux
# and deletes files that need more than the catalog record to come back (ADR 0028): a file
# with more than eight extents (extents overflow tree) and files with a `com.apple.decmpfs`
# attribute (attributes tree). The Linux driver keeps no journal (mount option `force`), so
# `hfsplus_journal.py` writes one from the states saved after each step. No Linux tool
# replays an HFS+ journal (fsck.hfsplus 540.1 skips it), so that part is built to the
# published format only. Data clump size 1 block, else every file grows in 16-block steps
# and two files written alternately end up with few extents.
#   docker run --rm -v $WORK/out:/out ubuntu:24.04 bash -c 'apt-get update -qq &&
#     apt-get install -y -qq hfsprogs >/dev/null && truncate -s 6M /out/hfsplus-del2.img &&
#     mkfs.hfsplus -J -c d=1 -v WombyteDel2 /out/hfsplus-del2.img'
#   docker run --rm -v $HERE/scripts:/s:ro -v $WORK/out:/out debian:trixie-slim bash /s/stage_hfsplus_del2.sh
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
if ! command -v linux >/dev/null; then
    apt-get update -qq
    apt-get install -y -qq user-mode-linux python3 kmod >/dev/null
fi
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
IMG=/out/hfsplus-del2.img
D=/out/hfsplus-del2.d
rm -rf $D && mkdir -p $D
cat > /tmp/fill.py <<'PEOF'
import os, struct, sys, time, zlib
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
def decmpfs(p, ty, size, payload=b""):
    # empty data fork plus the attribute, as macOS writes compressed files; UF_COMPRESSED
    # cannot be set from Linux (the tests patch it into the catalog record)
    put(p, b"")
    os.setxattr(os.path.join(m, p), "osx.com.apple.decmpfs",
                struct.pack("<4sIQ", b"fpmc", ty, size) + payload)
    os.utime(os.path.join(m, p), (T, T))
INLINE = b"deleted compressed inline data\n" * 20
PIECES = 30
def frag():
    # two files written alternately in 4 KiB pieces with fsync: 30 extents each, 22 of them in
    # the extents overflow tree; the kept file has the lower CNID, so the records of the
    # deleted one are the last of their leaf
    pk, pg = os.path.join(m, "keep/frag_keep.bin"), os.path.join(m, "zz_gone/a_frag.bin")
    with open(pk, "ab") as k, open(pg, "wb") as g:
        for i in range(PIECES):
            k.write(pat(4096, 3 + i)); k.flush(); os.fsync(k.fileno())
            g.write(pat(4096, 101 + i)); g.flush(); os.fsync(g.fileno())
    os.utime(pk, (T, T)); os.utime(pg, (T, T))
FILLS = ["zz_gone/fill_with_a_fairly_long_file_name_%03d.txt" % i for i in range(40)]
# catalog keys sort by (parent CNID, name): created in key order, deleted in reverse
GONE = ["zz_gone/a_frag.bin", "zz_gone/b_inline.txt", "zz_gone/c_lzvn.bin", "zz_gone/d_rsrc.bin",
        "zz_gone/e_forked.txt", "zz_gone/f_versions.txt"] + FILLS
if step == "fill0":
    put("hello.txt", b"Hello, Wombyte!\n", 1614834366)
    put("keep/keep.txt", b"keep me\n")
    put("keep/frag_keep.bin", b"")
    decmpfs("keep/cmp_keep.txt", 3, 23 * 20, zlib.compress(b"compressed inline data\n" * 20))
    os.makedirs(os.path.join(m, "zz_gone"))
    frag()
    decmpfs("zz_gone/b_inline.txt", 3, len(INLINE), zlib.compress(INLINE))
    decmpfs("zz_gone/c_lzvn.bin", 7, 1234, b"\x06lzvn-junk")
    decmpfs("zz_gone/d_rsrc.bin", 4, 150000)
    put("zz_gone/e_forked.txt", b"data fork of a forked file\n")
    put("zz_gone/f_versions.txt", b"version one\n")
    for i, p in enumerate(FILLS):
        put(p, b"fill %d\n" % i)
    # the times once more a little later: the final catalog records get a later
    # attributeModDate than any stale copy an earlier node split left in the slack
    time.sleep(1.5)
    for p in GONE:
        os.utime(os.path.join(m, p), (T, T))
elif step == "fill1":
    put("zz_gone/f_versions.txt", b"version two " + pat(5988, 17))
elif step == "del":
    for p in reversed(GONE):
        os.remove(os.path.join(m, p))
PEOF
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe hfsplus
mkdir -p /mnt/h
# journaled volumes are mounted read-only unless forced; the driver ignores the journal
mount -t hfsplus -o force /dev/ubda /mnt/h && python3 /tmp/fill.py /mnt/h $(cat /tmp/step) && sync && umount /mnt/h && echo HFSDEL2_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
cp $IMG $D/empty
for step in fill0 fill1 del; do
    echo $step > /tmp/step
    { TMPDIR=/tmp linux mem=256M ubd0=$IMG root=/dev/root rootfstype=hostfs \
        rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
    grep -q HFSDEL2_OK /tmp/uml.log
    cp $IMG $D/$step
done
# the journal: one transaction per step, all replayed (start == end)
python3 /s/hfsplus_journal.py $IMG $D/empty $D/fill0 $D/fill1 $D/del
rm -rf $D
