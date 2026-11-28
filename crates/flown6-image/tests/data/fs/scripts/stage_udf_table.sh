#!/bin/bash
# Stage (debian:trixie-slim, privileged, loop mount): UDF 2.01 whose free space is tracked as an
# Unallocated Space Table (Unallocated Space Entry, `mkudffs --space=unalloctable`) instead of a
# bitmap (ADR 0028, `unallocated()`); filled by the host kernel's UDF driver, then one file
# deleted so the table holds several extents.
# Result: /out/udf-table.img
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
apt-get update -qq
apt-get install -y -qq udftools python3 >/dev/null
python3 /s/make_tree.py /tree
O=/out
mkdir -p /mnt/u
rm -f $O/udf-table.img && truncate -s 6M $O/udf-table.img
mkudffs -m hd -r 2.01 -b 2048 --space=unalloctable --uuid=0123456789abcdef --label=WOMBYTE $O/udf-table.img
mount -o loop $O/udf-table.img /mnt/u
python3 -c "open('/mnt/u/hole.bin','wb').write(bytes(range(256)) * 400)"
cp -a /tree/. /mnt/u/
sync
rm /mnt/u/hole.bin
umount /mnt/u
mount -o loop,ro $O/udf-table.img /mnt/u
diff -r --no-dereference /tree /mnt/u
df -B 2048 /mnt/u
umount /mnt/u
