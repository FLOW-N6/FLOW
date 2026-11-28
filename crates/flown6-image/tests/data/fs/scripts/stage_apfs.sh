#!/bin/bash
# Runs inside debian:trixie-slim (privileged). Builds a User-Mode-Linux kernel plus the
# linux-apfs-rw module and apfsprogs (mkapfs), formats an APFS container and copies the test
# tree into it from inside UML. Output: /out/apfs.img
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
git -C $B/linux-apfs-rw log -1 --format="linux-apfs-rw %H"
git -C $B/apfsprogs log -1 --format="apfsprogs %H"
make -C $B/linux-apfs-rw KERNEL_DIR=$B/linux ARCH=um >/dev/null
make -C $B/apfsprogs/mkapfs >/dev/null
make -C $B/apfsprogs/apfsck >/dev/null
rm -rf /tree && python3 /s/make_tree.py /tree
rm -f /out/apfs.img && truncate -s 16M /out/apfs.img
$B/apfsprogs/mkapfs/mkapfs -L Data /out/apfs.img
# UML guest: $1 = command run in the mounted volume /mnt/a
uml_run() {
    cat > /tmp/init.sh <<IEOF
#!/bin/sh
mount -t proc proc /proc
insmod /build/linux-apfs-rw/apfs.ko
mkdir -p /mnt/a
mount -t apfs -o readwrite /dev/ubda /mnt/a && $1 && sync && umount /mnt/a && echo UML_COPY_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
    chmod +x /tmp/init.sh
    { TMPDIR=/tmp $B/linux/linux mem=256M ubd0=/out/apfs.img root=/dev/root rootfstype=hostfs \
        rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
    grep -q UML_COPY_OK /tmp/uml.log
}
uml_run "cp -a /tree/. /mnt/a/"
$B/apfsprogs/apfsck/apfsck /out/apfs.img
# decmpfs test files only after the check: apfsck rightly complains about decmpfs attributes
# without UF_COMPRESSED, which Linux cannot set (the tests set it via patch).
uml_run "python3 /s/extras.py decmpfs /mnt/a apfs"
