#!/bin/bash
# Regenerates all file system test images in this directory (needs Docker, privileged mode).
# The images are not byte-reproducible (kernel/tool timestamps, UUIDs); file contents and
# file mtimes are, see scripts/make_tree.py. Usage: ./generate.sh [workdir]
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${1:-$(mktemp -d)}
mkdir -p "$WORK/out" "$WORK/apfsbuild"
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out ubuntu:24.04 bash /s/stage_hfs_mkfs.sh
docker run --rm --privileged --device /dev/fuse -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_main.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out -v "$WORK/apfsbuild":/build \
    debian:trixie-slim bash /s/stage_apfs.sh
# ADR 0026: further file systems.
docker run --rm --privileged -v /lib/modules:/lib/modules:ro -v "$HERE/scripts":/s:ro \
    -v "$WORK/out":/out debian:trixie-slim bash /s/stage_btrfs.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out debian:trixie-slim bash /s/stage_iso.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_udf.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out debian:trixie-slim bash /s/stage_xfs.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out ubuntu:24.04 bash /s/stage_hfs.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out debian:trixie-slim bash /s/stage_squashfs.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out debian:trixie-slim bash /s/stage_erofs.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_jfs.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out debian:trixie-slim bash /s/stage_yaffs2.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:bookworm bash /s/stage_reiserfs.sh
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out debian:trixie-slim bash /s/stage_ufs.sh
# ADR 0028: deleted files in NTFS, FAT/exFAT, ext2/3/4, HFS+, F2FS and APFS.
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out -v "$WORK/apfsbuild":/build \
    debian:trixie-slim bash /s/stage_apfs_deleted.sh
docker run --rm --privileged --device /dev/fuse -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_ntfs_deleted.sh
docker run --rm --privileged --device /dev/fuse -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_deleted_fat.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_ext_deleted.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_f2fs_deleted.sh
docker run --rm -v "$WORK/out":/out ubuntu:24.04 bash -c 'apt-get update -qq &&
    apt-get install -y -qq hfsprogs >/dev/null && truncate -s 6M /out/hfsplus-del.img &&
    mkfs.hfsplus -v WombyteDel /out/hfsplus-del.img'
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_hfsplus_del.sh
mkdir -p "$WORK/ntfs3build"
docker run --rm --privileged --device /dev/fuse -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    -v "$WORK/ntfs3build":/build debian:trixie-slim bash /s/stage_ntfs_journals.sh
docker run --rm --privileged --device /dev/fuse -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_ntfs_vss.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_f2fs_fsync.sh
bash "$HERE/scripts/stage_fat32_highword.sh" "$WORK/out"
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_udf_table.sh
docker run --rm --privileged -v /lib/modules:/lib/modules:ro -v "$HERE/scripts":/s:ro \
    -v "$WORK/out":/out debian:trixie-slim bash /s/stage_btrfs_log.sh
docker run --rm --privileged -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_ext_fastcommit.sh
docker run --rm -v "$WORK/out":/out ubuntu:24.04 bash -c 'apt-get update -qq &&
    apt-get install -y -qq hfsprogs >/dev/null && truncate -s 6M /out/hfsplus-del2.img &&
    mkfs.hfsplus -J -c d=1 -v WombyteDel2 /out/hfsplus-del2.img'
docker run --rm -v "$HERE/scripts":/s:ro -v "$WORK/out":/out \
    debian:trixie-slim bash /s/stage_hfsplus_del2.sh
# The Apple Partition Map belongs to the partition tests.
gzip -9 -n -c "$WORK/out/apm.img" > "$HERE/../partition/apm.img.gz" && rm "$WORK/out/apm.img"
# XFS (≥ 300 MiB) is written double gzip-compressed by stage_xfs.sh itself.
for f in "$WORK"/out/*.img; do
    case "$(basename "$f")" in xfs*.img) continue ;; esac
    gzip -9 -n -c "$f" > "$HERE/$(basename "$f").gz"
done
cp "$WORK"/out/*.img.gz "$WORK"/out/*.img.gz.gz "$HERE"/ 2>/dev/null || true
ls -l "$HERE"/*.img.gz "$HERE"/*.img.gz.gz
