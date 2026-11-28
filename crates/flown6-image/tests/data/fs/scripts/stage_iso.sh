#!/bin/bash
# Runs inside debian:trixie-slim. Builds the ISO 9660 test images (tests/fs_iso9660.rs) into /out:
#   docker run --rm -v "$PWD/scripts":/s:ro -v "$OUT":/out debian:trixie-slim bash /s/stage_iso.sh
# All images use the standard tree from make_tree.py; multisession images change it per session.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8 SOURCE_DATE_EPOCH=1600000000
apt-get update -qq
apt-get install -y -qq xorriso genisoimage python3 >/dev/null
xorriso -version | head -1
genisoimage -version
python3 /s/make_tree.py /tree
O=/out
T=1600000000
touchf() { printf "$2" > "$1"; touch -d @$T "$1"; }

# 1. plain ISO 9660 level 1 (8.3 names in upper case, no extensions)
genisoimage -quiet -iso-level 1 -V PLAIN -o $O/iso_plain.img /tree

# 2. Joliet without Rock Ridge (ISO level 2 for the primary tree)
genisoimage -quiet -iso-level 2 -J -joliet-long -V JOLIET -o $O/iso_joliet.img /tree

# 3. Rock Ridge only, plus a hidden file and a deep tree (relocated directory)
mkdir -p /rr && cp -a /tree/. /rr/
mkdir -p /rr/d1/d2/d3/d4/d5/d6/d7/d8/d9 && touchf /rr/d1/d2/d3/d4/d5/d6/d7/d8/d9/deep.txt 'deep\n'
genisoimage -quiet -R -iso-level 2 -hidden hello.txt -V RR -o $O/iso_rr.img /rr

# 4. Rock Ridge + Joliet with El Torito (no-emulation x86, 1.44 MB floppy, EFI) and files
#    visible in only one of the two name spaces
mkdir -p /rrj && cp -a /tree/. /rrj/ && mkdir -p /rrj/boot
python3 - <<'EOF'
import os
def w(p, data):
    open(p, "wb").write(data); os.utime(p, (1600000000, 1600000000))
w("/rrj/boot/boot.img", bytes([0xB0]) * 2048 + bytes([0xB1]) * 2048)
w("/rrj/boot/floppy.img", bytes([0xF1]) * 512 + bytes(1474560 - 512))
w("/rrj/boot/efi.img", bytes([0xE1]) * 8192)
w("/rrj/rronly.txt", b"only rock ridge\n")
w("/rrj/jolietonly.txt", b"only joliet\n")
EOF
xorriso -as mkisofs -quiet -R -J -joliet-long -V RRJ \
    -hide-joliet rronly.txt -hide jolietonly.txt \
    -c boot/boot.cat -b boot/boot.img -no-emul-boot -boot-load-size 4 \
    -eltorito-alt-boot -b boot/floppy.img \
    -eltorito-alt-boot -e boot/efi.img -no-emul-boot \
    -o $O/iso_rrj_boot.img /rrj

# 5. zisofs (Rock Ridge ZF entries), compressed by xorriso
xorriso -outdev $O/iso_zisofs.img -blank as_needed -volid ZISOFS -joliet off \
    -zisofs level=9:block_size=32k -map /tree / -set_filter_r --zisofs / -- -commit

# 6. Hybrid ISO: MBR with the ISO as partition 1 and an appended partition 2
mkdir -p /hyb && cp -a /tree/. /hyb/
head -c 65536 /dev/zero | tr '\0' '\125' > /tmp/part2.bin
xorriso -as mkisofs -quiet -R -J -V HYBRID -partition_offset 16 \
    -append_partition 2 0x83 /tmp/part2.bin -o $O/iso_hybrid.img /hyb

# 7. Multisession on a file (xorriso emulated TOC): session 2 removes hello.txt, replaces
#    dir1/dir2/nested.txt and adds added.txt; session 3 adds third.txt
touchf /tmp/nested2.txt 'nested file, second version\n'
touchf /tmp/added.txt 'added in session 2\n'
touchf /tmp/third.txt 'added in session 3\n'
rm -f $O/iso_multi.img
xorriso -dev $O/iso_multi.img -volid MULTI -joliet on -map /tree / -commit
xorriso -dev $O/iso_multi.img -rm /hello.txt -- -map /tmp/nested2.txt /dir1/dir2/nested.txt \
    -map /tmp/added.txt /added.txt -commit
xorriso -dev $O/iso_multi.img -map /tmp/third.txt /third.txt -commit
xorriso -indev $O/iso_multi.img -toc

# 8. Multisession as read from a CD with dd: session 2 written blindly at the absolute address
#    after a lead-out/lead-in gap of 11400 sectors (zeros), absolute LBAs throughout
xorriso -as mkisofs -quiet -R -J -V DD -o /tmp/s1.iso /tree
S1=$(( $(stat -c %s /tmp/s1.iso) / 2048 ))
NWA=$(( S1 + 11400 ))
xorriso -indev /tmp/s1.iso -outdev /tmp/s2.iso -grow_blindly $NWA \
    -rm /hello.txt -- -map /tmp/nested2.txt /dir1/dir2/nested.txt -map /tmp/added.txt /added.txt -commit
cp /tmp/s1.iso $O/iso_multi_dd.img
truncate -s $(( NWA * 2048 )) $O/iso_multi_dd.img
cat /tmp/s2.iso >> $O/iso_multi_dd.img
echo "dd: s1=$S1 nwa=$NWA"
ls -l $O
