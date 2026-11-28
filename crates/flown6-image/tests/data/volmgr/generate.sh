#!/usr/bin/env bash
# Creates the volume manager test images with the real Linux tools (lvm2, mdadm,
# cryptsetup) in Docker (--privileged for loop devices, device mapper and MD).
# Usage: tests/data/volmgr/generate.sh
# Content see tests/data/volmgr/README.md. UUIDs, timestamps and salts change with
# every run; the check results stay the same.
set -euo pipefail
cd "$(dirname "$0")"
docker run --rm --privileged -e OWNER="$(id -u):$(id -g)" -e DM_DISABLE_UDEV=1 \
  -v /lib/modules:/lib/modules:ro -v "$PWD:/w" debian:trixie bash -euo pipefail -c '
apt-get -qq update >/dev/null
apt-get -qq install -y lvm2 thin-provisioning-tools mdadm cryptsetup-bin e2fsprogs dosfstools \
  mtools python3 kmod >/dev/null 2>&1
for m in dm_mod dm_snapshot dm_thin_pool dm_raid dm_mirror raid0 raid1 raid10; do modprobe $m || true; done
# Without udev: libdevmapper creates the device files itself.
sed -i -e "s/^\(\s*\)# *udev_sync = 1/\1udev_sync = 0/" -e "s/^\(\s*\)# *udev_rules = 1/\1udev_rules = 0/" /etc/lvm/lvm.conf
LVMCFG="devices { obtain_device_list_from_udev = 0 } activation { udev_sync = 0 udev_rules = 0 }"
lvm() { command lvm "$@" --config "$LVMCFG"; }
cd /tmp
# Clean up also on errors: device mapper/MD devices and loop devices belong to the host kernel.
cleanup() {
  for v in vg0 vgr vgc; do lvm vgchange -q -an $v >/dev/null 2>&1 || true; done
  cryptsetup close cl >/dev/null 2>&1 || true
  [ -e /dev/md/bt ] && mdadm --stop /dev/md/bt >/dev/null 2>&1 || true
  for l in $(losetup -a | grep -F "(/tmp/" | cut -d: -f1); do losetup -d "$l" || true; done
}
trap cleanup EXIT
mkdir -p src
printf "Hello, Wombyte!\n" > src/hello.txt
mkdir -p src/dir1/dir2; printf "nested file\n" > src/dir1/dir2/nested.txt
python3 -c "import sys; sys.stdout.buffer.write(bytes(((i*31)+(i>>8))&0xFF for i in range(300000)))" > src/big.bin
fat() { # device, label: FAT with hello.txt, big.bin, dir1/dir2/nested.txt
  mkfs.vfat -n "$2" -i 12345678 "$1" >/dev/null
  mcopy -i "$1" src/hello.txt src/big.bin ::/
  mmd -i "$1" ::/dir1 ::/dir1/dir2
  mcopy -i "$1" src/dir1/dir2/nested.txt ::/dir1/dir2/
}
ext4() { # device: ext4 with the source tree
  mkfs.ext4 -q -F -b 1024 -N 64 -E root_owner=0:0 -d src "$1"
}
loop() { truncate -s "$2" "$1"; losetup -f --show "$1"; }

# --- LVM2 on one PV: linear, multi-segment, striped (both stripes on this PV),
# thin pool + thin LV, old COW snapshot, deleted LV ---
L=$(loop lvm-single.img 12M)
lvm pvcreate -q --metadatasize 1m "$L"
lvm vgcreate -q -s 64k vg0 "$L"
lvm lvcreate -q -y -Wn -Zn -L 3m -n root vg0
lvm lvcreate -q -y -Wn -Zn -L 128k -n data vg0
lvm lvcreate -q -y -Wn -Zn -L 64k -n tmp vg0
lvm lvextend -q -L 512k vg0/data
lvm lvcreate -q -y -Wn -Zn -L 512k -n stripe vg0
# Rebuild the LV "stripe" into two stripes of 4 extents on the same PV (lvcreate otherwise
# requires one PV per stripe).
lvm vgcfgbackup -q -f vg0.cfg vg0
python3 - vg0.cfg <<"PY"
import re, sys
p = sys.argv[1]; t = open(p).read()
i = t.index("\t\tstripe {")
j = t.index("stripes = [", i)
k = t.index("]", j)
pe = int(re.search(r"\"pv0\", (\d+)", t[j:k]).group(1))
seg = t[i:k]
seg = seg.replace("stripe_count = 1\t# linear", "stripe_count = 2\n\t\t\t\tstripe_size = 8")
seg = re.sub(r"stripes = \[[^\]]*", f"stripes = [\n\t\t\t\t\t\"pv0\", {pe},\n\t\t\t\t\t\"pv0\", {pe + 4}\n\t\t\t\t", seg)
t = t[:i] + seg + t[k:]
open(p, "w").write(t)
PY
grep -A12 "stripe {" vg0.cfg | tail -8
lvm vgchange -q -an vg0
lvm vgcfgrestore -q -f vg0.cfg vg0
lvm vgchange -q -ay vg0
lvm lvcreate -q -y -Zn --type thin-pool -L 1m -c 64k --poolmetadatasize 2m -n pool vg0
lvm lvcreate -q -y -Wn -V 4m -T vg0/pool -n thin
ext4 /dev/mapper/vg0-root
fat /dev/mapper/vg0-data DATA
fat /dev/mapper/vg0-stripe STRIPE
fat /dev/mapper/vg0-thin THIN
lvm lvcreate -q -y -s -L 256k -c 4k -n snap vg0/root
# Change the origin after the snapshot: the snapshot shows the old state.
printf "changed\n" > changed.txt
debugfs -w -R "rm hello.txt" /dev/mapper/vg0-root >/dev/null 2>&1
debugfs -w -R "write changed.txt hello.txt" /dev/mapper/vg0-root >/dev/null 2>&1
debugfs -w -R "write changed.txt new.txt" /dev/mapper/vg0-root >/dev/null 2>&1
lvm lvcreate -q -y -Wn -Zn -L 256k -n gone vg0
mkfs.vfat -n GONE /dev/mapper/vg0-gone >/dev/null
printf "deleted lv\n" > gone.txt; mcopy -i /dev/mapper/vg0-gone gone.txt ::/
lvm lvremove -q -y vg0/gone
lvm lvs -a -o lv_name,segtype,devices,seg_start_pe vg0
lvm vgchange -q -an vg0
losetup -d "$L"

# --- LVM2 raid1 and mirror across two PVs; one LV only on PV b ---
A=$(loop lvm-raid1-a.img 4M); B=$(loop lvm-raid1-b.img 4M)
lvm pvcreate -q --metadatasize 1m "$A" "$B"
lvm vgcreate -q -s 64k vgr "$A" "$B"
lvm lvcreate -q -y -Wn -Zn --type raid1 -m1 -L 512k -n mir vgr
lvm lvcreate -q -y -Wn -Zn --type mirror -m1 --mirrorlog core -L 512k -n oldmir vgr
lvm lvcreate -q -y -Wn -Zn -L 512k -n onb vgr "$B"
fat /dev/mapper/vgr-mir MIR
fat /dev/mapper/vgr-oldmir OLDMIR
fat /dev/mapper/vgr-onb ONB
for i in $(seq 50); do
  s=$(lvm lvs --noheadings -o sync_percent vgr/mir vgr/oldmir | tr -d " " | sort -u)
  [ "$s" = "100.00" ] && break; sleep 0.2
done
sync
lvm lvs -a -o lv_name,segtype,devices,sync_percent vgr
lvm vgchange -q -an vgr
losetup -d "$A" "$B"

# --- LUKS2 → LVM2 → ext4 (small tree without big.bin: encrypted bytes do not compress) ---
mkdir -p small/dir1/dir2; cp src/hello.txt small/; cp src/dir1/dir2/nested.txt small/dir1/dir2/
truncate -s 3M luks-lvm.img
printf buddler-test | cryptsetup luksFormat --batch-mode --type luks2 --cipher aes-xts-plain64 \
  --key-size 256 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 --luks2-metadata-size 16k \
  --luks2-keyslots-size 128k --offset 320 --sector-size 512 luks-lvm.img -
printf buddler-test | cryptsetup open luks-lvm.img cl -
lvm pvcreate -q --metadatasize 128k /dev/mapper/cl
lvm vgcreate -q -s 64k vgc /dev/mapper/cl
lvm lvcreate -q -y -Wn -Zn -l 100%FREE -n root vgc
mkfs.ext4 -q -F -b 1024 -N 32 -O ^has_journal -E root_owner=0:0,lazy_itable_init=1,nodiscard -d small /dev/mapper/vgc-root
lvm vgchange -q -an vgc
cryptsetup close cl

# --- MD RAID: RAID1 with 0.90/1.0/1.1/1.2, RAID10 near-2, RAID0 (one member per image) ---
md() { # name, metadata, level, file system, further mdadm options …
  n=$1; e=$2; l=$3; f=$4; shift 4
  A=$(loop "$n-a.img" 3M); B=$(loop "$n-b.img" 3M)
  mdadm --create /dev/md/bt --run --quiet --assume-clean -e "$e" -l "$l" -n 2 "$@" "$A" "$B"
  D=$(readlink -f /dev/md/bt)
  if [ "$f" = fat ]; then fat "$D" MD; else ext4 "$D"; fi
  sync; mdadm --stop "$D" >/dev/null 2>&1
  losetup -d "$A" "$B"
  mv "$n-a.img" "$n.img"; rm -f "$n-b.img"
}
md md-raid1-090 0.90 1 fat
md md-raid1-10 1.0 1 ext4 --name=data
md md-raid1-11 1.1 1 fat --name=data
md md-raid1-12 1.2 1 fat --name=data
md md-raid10-n2 1.2 10 fat --layout=n2 --chunk=64 --name=r10
md md-raid0 1.2 0 fat --chunk=64 --name=stripe

for f in lvm-single lvm-raid1-a lvm-raid1-b luks-lvm md-raid1-090 md-raid1-10 md-raid1-11 md-raid1-12 md-raid10-n2 md-raid0; do
  gzip -9n < "$f.img" > "/w/$f.img.gz"
done
chown "$OWNER" /w/*.img.gz
'
ls -la ./*.img.gz
