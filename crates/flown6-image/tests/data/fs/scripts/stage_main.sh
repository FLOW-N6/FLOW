#!/bin/bash
# Runs inside debian:trixie-slim (privileged, /dev/fuse). Builds all non-APFS test images
# into /out. HFS+/HFSX must already exist (empty) from stage_hfs_mkfs.sh.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq e2fsprogs dosfstools mtools exfatprogs exfat-fuse ntfs-3g f2fs-tools \
    user-mode-linux python3 attr fuse3 kmod >/dev/null
python3 /s/make_tree.py /tree
python3 /s/make_tree.py /tree-nolink --no-symlink
cp -a /tree /tree-far && python3 /s/extras.py far /tree-far
export E2FSPROGS_FAKE_TIME=1600000000 MKE2FS_DEVICE_SECTSIZE=512
O=/out
FIXED_UUID=0123456789abcdef0123456789abcdef
# ext4: extents, inline data, 64bit, metadata_csum, crtime (256-byte inodes); dirs re-indexed
rm -f $O/ext4.img
mkfs.ext4 -q -F -b 4096 -I 256 -O inline_data,64bit,metadata_csum,^has_journal \
    -U 01234567-89ab-cdef-0123-456789abcdef -E hash_seed=01234567-89ab-cdef-0123-456789abcdef \
    -L wombyte -d /tree-far $O/ext4.img 8M
# mke2fs 1.47.2 -d drops the trailing hole of sparse extent files; restore the real size
debugfs -w -R "sif /sparse.bin size 1050000" $O/ext4.img
e2fsck -fyD $O/ext4.img || [ $? -le 1 ]
# ext2: legacy block maps (1 KiB blocks -> double indirect for big.bin), htree via -D
rm -f $O/ext2.img
mkfs.ext2 -q -F -b 1024 -I 128 -U 01234567-89ab-cdef-0123-456789abcdef \
    -E hash_seed=01234567-89ab-cdef-0123-456789abcdef -L wombyte2 -d /tree-far $O/ext2.img 4M
e2fsck -fyD $O/ext2.img || [ $? -le 1 ]
# FAT12/16/32 via mtools (-m keeps mtime)
for spec in "fat12 12 4M 4" "fat16 16 8M 1" "fat32 32 40M 1"; do
    set -- $spec
    rm -f $O/$1.img && truncate -s $3 $O/$1.img
    mkfs.fat -F $2 -s $4 -i 12345678 -n WOMBYTE $O/$1.img >/dev/null
    (cd /tree-nolink && mcopy -s -m -i $O/$1.img ./* ::/)
    # an 8.3-only upper-case name without LFN
    printf 'short\n' > /tmp/SHORT.TXT && touch -d @1600000000 /tmp/SHORT.TXT
    mcopy -m -i $O/$1.img /tmp/SHORT.TXT ::/SHORT.TXT
done
# exFAT via FUSE
rm -f $O/exfat.img && truncate -s 8M $O/exfat.img
mkfs.exfat -L WOMBYTE $O/exfat.img >/dev/null
LOOP=$(losetup -f --show $O/exfat.img)
mkdir -p /mnt/x && mount.exfat-fuse $LOOP /mnt/x
cp -r --preserve=timestamps /tree-nolink/. /mnt/x/ && sync && umount /mnt/x && losetup -d $LOOP
# NTFS via ntfs-3g: symlink (reparse point), ADS, compressed directory
rm -f $O/ntfs.img && truncate -s 16M $O/ntfs.img
mkntfs -q -F -Q -L WOMBYTE -s 512 -c 4096 $O/ntfs.img
mkdir -p /mnt/n && ntfs-3g -o streams_interface=xattr $O/ntfs.img /mnt/n
cp -a /tree/. /mnt/n/
setfattr -n user.secret -v "hidden stream data" /mnt/n/hello.txt
# many alternate data streams overflow the MFT record -> $ATTRIBUTE_LIST + extension records
printf 'attribute list\n' > /mnt/n/attrlist.txt
for i in $(seq -w 0 79); do setfattr -n user.stream$i -v "value of stream $i" /mnt/n/attrlist.txt; done
touch -d @1600000000 /mnt/n/attrlist.txt
mkdir /mnt/n/compressed
setfattr -h -v 0x00000810 -n system.ntfs_attrib_be /mnt/n/compressed
python3 -c "
import os
open('/mnt/n/compressed/text.txt','wb').write(b'The quick brown fox jumps over the lazy dog.\n'*2000)
open('/mnt/n/compressed/big.bin','wb').write(open('/tree/big.bin','rb').read())
for p in ('/mnt/n/compressed/text.txt','/mnt/n/compressed/big.bin','/mnt/n/compressed'):
    os.utime(p,(1600000000,1600000000))
"
getfattr -n system.ntfs_attrib_be /mnt/n/compressed/text.txt
sync && umount /mnt/n
# HFS+/HFSX and F2FS via User-Mode-Linux (the host kernel lacks these drivers)
KV=$(ls /usr/lib/uml/modules) && mkdir -p /lib/modules && ln -sfn /usr/lib/uml/modules/$KV /lib/modules/$KV
rm -f $O/f2fs.img && truncate -s 64M $O/f2fs.img
mkfs.f2fs -q -f -l wombyte -O extra_attr,inode_checksum,inode_crtime,sb_checksum $O/f2fs.img
cat > /tmp/init.sh <<'IEOF'
#!/bin/sh
mount -t proc proc /proc
modprobe hfsplus; modprobe f2fs
mkdir -p /mnt/h /mnt/x /mnt/f
mount -t hfsplus /dev/ubda /mnt/h && cp -a /tree/. /mnt/h/ && python3 /s/extras.py frag /mnt/h && python3 /s/extras.py decmpfs /mnt/h hfs && umount /mnt/h && echo HFS_OK
mount -t hfsplus /dev/ubdb /mnt/x && cp -a /tree/. /mnt/x/ && python3 /s/extras.py frag /mnt/x && python3 /s/extras.py decmpfs /mnt/x hfs && umount /mnt/x && echo HFSX_OK
mount -t f2fs /dev/ubdc /mnt/f && cp -a /tree/. /mnt/f/ && python3 /s/extras.py far /mnt/f && sync && umount /mnt/f && echo F2FS_OK
echo o > /proc/sysrq-trigger
sleep 30
IEOF
chmod +x /tmp/init.sh
{ TMPDIR=/tmp linux mem=256M ubd0=$O/hfsplus.img ubd1=$O/hfsx.img ubd2=$O/f2fs.img root=/dev/root \
    rootfstype=hostfs rootflags=/ rw init=/tmp/init.sh con=null con0=null,fd:1 2>&1 || true; } | tee /tmp/uml.log | tail -5
grep -q HFS_OK /tmp/uml.log
grep -q HFSX_OK /tmp/uml.log
grep -q F2FS_OK /tmp/uml.log
fsck.f2fs $O/f2fs.img >/dev/null
