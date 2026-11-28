#!/bin/bash
# NTFS: names of deleted files from $UsnJrnl:$J, $I30 slack and $LogFile (ADR 0028). Runs in
# debian:trixie-slim (--privileged, FUSE), /build holds the User-Mode Linux kernel:
#   docker run --rm --privileged --device /dev/fuse -v $PWD/scripts:/s:ro -v $OUT:/out \
#       -v $WORK/ntfs3build:/build debian:trixie-slim bash /s/stage_ntfs_journals.sh
# Real: files, directories and indexes are written by the kernel driver ntfs3 (in User-Mode Linux,
# the WSL2 host lacks it); it also deletes and reallocates the MFT entries. The $I30 slack
# is therefore the result of a real driver.
# Simulated: $UsnJrnl:$J (file created by ntfs-3g, contents from ntfs_journals.py) and $LogFile
# (ntfs_journals.py) – no Linux driver writes these journals. The references in them come
# from the image before the deletion. Result: /out/ntfs-journals.img.gz
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq build-essential bc flex bison libelf-dev ca-certificates xz-utils \
    python3 linux-source-6.12 kmod ntfs-3g fuse3 >/dev/null
B=/build
mkdir -p $B && cd $B
if ! grep -q "^CONFIG_NTFS3_FS=y" $B/linux/.config 2>/dev/null || [ ! -x $B/linux/linux ]; then
    rm -rf linux && mkdir linux
    tar xf /usr/src/linux-source-6.12.tar.xz -C linux --strip-components=1
    cd linux
    make ARCH=um defconfig >/dev/null
    scripts/config --enable BLK_DEV_UBD --enable HOSTFS --enable NLS --enable NLS_UTF8 \
        --enable NTFS3_FS
    make ARCH=um olddefconfig >/dev/null
    make ARCH=um -j"$(nproc)" >/dev/null
fi
O=/out
IMG=$O/ntfs-journals.img
rm -f $IMG $IMG.gz && truncate -s 8M $IMG
mkntfs -q -F -Q -L JOURNALS -s 512 -c 4096 $IMG
# UML guest: $1 = Python script run in the volume /mnt/n mounted with ntfs3
uml_run() {
    cat > /tmp/init.sh <<IEOF
#!/bin/sh
mount -t proc proc /proc
mkdir -p /mnt/n
mount -t ntfs3 /dev/ubda /mnt/n && cd /mnt/n && python3 $1 && cd / && sync && umount /mnt/n && echo UML_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
    chmod +x /tmp/init.sh
    { TMPDIR=/tmp $B/linux/linux mem=256M ubd0=$IMG root=/dev/root rootfstype=hostfs \
        rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
    grep -q UML_OK /tmp/uml.log
}
# 1. Create the tree (ntfs3).
cat > /tmp/create.py <<'PY'
import os, time
T = 1600000000
def put(path, data, t=T):
    os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
    # Each file gets its own creation time (the kernel counts in ticks of 10 ms):
    # the reader takes a name without a reference for the former name of an existing
    # file if the creation times are equal.
    time.sleep(0.03)
    with open(path, 'wb') as f:
        f.write(data)
    os.utime(path, (t, t))
# Placeholders: ntfs-3g reallocates freed MFT entries only from number 64 on.
for i in range(44):
    put(f'pad/p-{i:02}.bin', b'pad\n')
for i in range(60):
    put(f'docs/report-{i:02}-quarterly-figures.txt', b'report %d\n' % i, T + i)
put('docs/keep.txt', b'kept\n')
put('old/a.txt', b'a\n')
put('old/b.txt', b'b\n')
put('proj/keep.txt', b'kept\n')
put('proj/renamed-before.txt', b'renamed\n')
for c in 'abcd':
    put(f'proj/log-{c}.txt', b'log %s\n' % c.encode(), T + 100)
put('lost/x.txt', b'x\n')
put('logdir/y.txt', b'y\n')
put('stay.txt', b'stays\n')
put('late.txt', b'deleted last\n')
os.sync()
PY
uml_run /tmp/create.py
# 2. Create $Extend/$UsnJrnl:$J (ntfs-3g): sparse start, followed by allocated space for the
#    simulated journal. Before the deletion, so the file does not take a freed entry.
mkdir -p /mnt/g && ntfs-3g -o show_sys_files,streams_interface=windows $IMG /mnt/g
python3 - <<'PY'
import os
# ntfs-3g legt in $Extend nichts an, verschiebt aber dorthin.
with open('/mnt/g/usn.tmp', 'wb'):
    pass
with open('/mnt/g/usn.tmp:$J', 'wb') as f:
    f.truncate(3 << 20)
    f.seek(3 << 20)
    f.write(b'\xa5' * 32768)
os.rename('/mnt/g/usn.tmp', '/mnt/g/$Extend/$UsnJrnl')
PY
sync && umount /mnt/g
python3 /s/ntfs_journals.py dump $IMG /tmp/before.json
# 3. Delete (ntfs3).
cat > /tmp/delete.py <<'PY'
import os, shutil
T = 1600000000
for i in range(10, 40):
    os.remove(f'docs/report-{i:02}-quarterly-figures.txt')
# For these two, complete copies of their index entries remain in the slack (shifted forward
# when the files before them were deleted).
for i in (50, 52):
    os.remove(f'docs/report-{i:02}-quarterly-figures.txt')
shutil.rmtree('old')
os.rename('proj/renamed-before.txt', 'proj/after.txt')
os.remove('proj/after.txt')
for c in 'abcd':
    os.remove(f'proj/log-{c}.txt')
shutil.rmtree('lost')
shutil.rmtree('logdir')
os.sync()
PY
uml_run /tmp/delete.py
# 4. Reallocate the freed entries (ntfs-3g). ntfs3 increments the sequence number not when
#    freeing but when reusing, and takes entries at the end of the MFT for new files;
#    ntfs-3g takes the lowest free ones from entry 64 after each mount and increments
#    when freeing. Hence fill twice (each with its own mount): after the first pass
#    the new files would carry the same reference as the deleted ones. Then delete late.txt
#    (entry stays free, stage mft).
fill() {
    ntfs-3g $IMG /mnt/g
    python3 - "$1" <<'PY'
import os, shutil, sys
T = 1600000000
shutil.rmtree('/mnt/g/fill', ignore_errors=True)
os.mkdir('/mnt/g/fill')
for i in range(70):
    p = f'/mnt/g/fill/f-{i:03}.bin'
    with open(p, 'wb') as f:
        f.write(b'fill %d\n' % i)
    os.utime(p, (T, T))
if sys.argv[1] == 'last':
    os.remove('/mnt/g/late.txt')
PY
    sync && umount /mnt/g
}
fill first
fill last
# 5. Delete one file with ntfs3: its entry stays free, but without $FILE_NAME (ntfs3
#    removes the name on deletion) – stage mft as [orphan]/inode-<n>.
cat > /tmp/late.py <<'PY'
import os
os.remove('docs/report-55-quarterly-figures.txt')
os.sync()
PY
uml_run /tmp/late.py
python3 /s/ntfs_journals.py check $IMG /tmp/before.json
# 6. Write simulated journals directly into the image (after the last mount: ntfs-3g clears
#    $LogFile on every mount).
python3 /s/ntfs_journals.py usn $IMG /tmp/before.json
python3 /s/ntfs_journals.py logfile $IMG /tmp/before.json
gzip -9nf $IMG
ls -l $O
