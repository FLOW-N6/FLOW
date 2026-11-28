#!/bin/bash
# Runs inside debian:trixie-slim (privileged), same toolchain as stage_apfs.sh (User-Mode-Linux
# kernel, linux-apfs-rw, apfsprogs). Builds /out/apfs-deleted.img (files that are created,
# synced and then deleted or renamed; found again through older checkpoints) and
# /out/apfs-snapshot.img (same, but a snapshot taken before the deletion keeps the old tree
# and the data alive), ADR 0028. Every step is its own mount, so each leaves a checkpoint.
# /out/apfs-deleted-cmp.img: deleted files with a decmpfs attribute (extras.py decmpfs: data
# in the attribute, in the resource fork, LZFSE); Linux cannot set UF_COMPRESSED, the tests
# patch it into the old inode records.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq build-essential bc flex bison libelf-dev git ca-certificates xz-utils \
    python3 linux-source-6.12 kmod >/dev/null
B=/build
mkdir -p $B && cd $B
if ! grep -q "^CONFIG_ZLIB_INFLATE=y" $B/linux/.config 2>/dev/null; then
    rm -rf linux && mkdir linux
    tar xf /usr/src/linux-source-6.12.tar.xz -C linux --strip-components=1
    cd linux
    make ARCH=um defconfig >/dev/null
    scripts/config --enable MODULES --enable BLK_DEV_UBD --enable HOSTFS \
        --enable LIBCRC32C --enable CRYPTO_CRC32C --enable CRYPTO --enable NLS --enable NLS_UTF8 --enable CRYPTO_DEFLATE --enable ZLIB_INFLATE
    make ARCH=um olddefconfig >/dev/null
    make ARCH=um -j"$(nproc)" >/dev/null
    cd $B
fi
fetch() { # repo dir commit
    [ -d "$2" ] || { git init -q "$2" && git -C "$2" remote add origin "$1"; }
    git -C "$2" fetch -q --depth 1 origin "$3" && git -C "$2" checkout -q FETCH_HEAD
}
git config --global --add safe.directory "*"
fetch https://github.com/linux-apfs/linux-apfs-rw.git linux-apfs-rw 03187127cd2e62cf78321cdb942eb3a7b17981f9
fetch https://github.com/linux-apfs/apfsprogs.git apfsprogs 1bd1c1c2140d13d1b6d2e03379316572bee70aa3
make -C $B/linux-apfs-rw KERNEL_DIR=$B/linux ARCH=um >/dev/null
make -C $B/apfsprogs/mkapfs >/dev/null
make -C $B/apfsprogs/apfsck >/dev/null
make -C $B/apfsprogs/apfs-snap >/dev/null
# UML guest: $1 = script run in the mounted volume /mnt/a; $2 = replacement for umount
uml_run() {
    cat > /tmp/init.sh <<IEOF
#!/bin/sh
UMOUNT="${2:-}"
mount -t proc proc /proc
insmod /build/linux-apfs-rw/apfs.ko
mkdir -p /mnt/a
mount -t apfs -o readwrite /dev/ubda /mnt/a && cd /mnt/a && sh -ex /tmp/step.sh && cd / && sync && \${UMOUNT:-umount /mnt/a} && echo UML_STEP_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
    chmod +x /tmp/init.sh
    echo "$1" > /tmp/step.sh
    { TMPDIR=/tmp $B/linux/linux mem=256M ubd0=$IMG root=/dev/root rootfstype=hostfs \
        rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
    grep -q UML_STEP_OK /tmp/uml.log
}
pat() { python3 -c "import sys;n=int(sys.argv[1]);k=int(sys.argv[2]);sys.stdout.buffer.write(bytes(((i*k)+(i>>8))&255 for i in range(n)))" "$1" "$2"; }
pat 200000 7 > /tmp/gone.bin
pat 150000 13 > /tmp/snap.bin
pat 100000 5 > /tmp/over.bin
for KIND in ${KINDS:-deleted snapshot deleted-cmp}; do
    IMG=/out/apfs-$KIND.img
    rm -f $IMG && truncate -s 24M $IMG
    $B/apfsprogs/mkapfs/mkapfs -L Data $IMG
    if [ $KIND = deleted-cmp ]; then
        # transparently compressed files, kept and deleted; the deletion is the last
        # transaction (no umount), as for apfs-deleted.img
        uml_run '
mkdir keep trash
echo "kept file" > keep/keep.txt
touch -d @1600000000 keep/keep.txt
python3 /s/extras.py decmpfs /mnt/a/keep apfs
python3 /s/extras.py decmpfs /mnt/a/trash apfs
'
        uml_run 'rm -r trash' true
        $B/apfsprogs/apfsck/apfsck $IMG || true
        continue
    fi
    # 1: initial state
    uml_run '
mkdir keep trash olddir olddir/sub
echo "kept file" > keep/keep.txt
echo "deleted small file" > trash/gone.txt
cp /tmp/gone.bin trash/gone.bin
cp /tmp/over.bin trash/over.bin
echo "in a deleted directory" > olddir/sub/inner.txt
echo "renamed later" > keep/old-name.txt
cp /tmp/snap.bin keep/snap.bin
touch -d @1600000000 keep/keep.txt keep/old-name.txt keep/snap.bin
touch -d @1614834366 trash/gone.txt trash/gone.bin trash/over.bin olddir/sub/inner.txt
'
    # 2: apfs-snapshot.img only – the snapshot preserves this state
    [ $KIND = snapshot ] && uml_run "$B/apfsprogs/apfs-snap/apfs-snap /mnt/a snap1"
    # 3: delete, rename. The driver keeps only four checkpoints and immediately reallocates the
    # blocks of the second-to-last state. Without a snapshot the deletion is therefore the last
    # transaction: after `sync` the guest is powered off without umount.
    DEL='
rm trash/gone.txt trash/gone.bin trash/over.bin keep/snap.bin
rm -r olddir
mv keep/old-name.txt keep/new-name.txt
'
    if [ $KIND = snapshot ]; then uml_run "$DEL"; else uml_run "$DEL" true; fi
    # 4: apfs-snapshot.img only – further checkpoints
    [ $KIND = snapshot ] && uml_run 'echo "later file" > keep/later.txt; touch -d @1600000000 keep/later.txt'
    $B/apfsprogs/apfsck/apfsck $IMG || true
done
