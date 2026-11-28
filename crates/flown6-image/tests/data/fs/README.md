# File system test images

Small self-made images for `tests/fs_images.rs`. All content is synthetic
(no real data); every image is gzip-compressed (`*.img.gz`, about 600 KB in total) and
is unpacked in the test with `flate2`.

## Content (all images)

Created by `scripts/make_tree.py`:

| Path | Content | mtime (UTC) |
| --- | --- | --- |
| `hello.txt` | `Hello, Wombyte!\n` | 2021-03-04 05:06:06 (1614834366) |
| `empty.txt` | empty | 2020-09-13 12:26:40 (1600000000) |
| `dir1/dir2/nested.txt` | `nested file\n` | 1600000000 |
| `big.bin` | 300 000 bytes, byte *i* = `(i*31 + i>>8) & 0xFF`, SHA-256 `7746f603…c0b2ae` | 1600000000 |
| `ünïcödé-文件.txt` | `unicode ✓\n` | 1600000000 |
| `sparse.bin` | 1 050 000 bytes, sparse; 8 × 4096 bytes with value *k*+1 at *k* × 128 KiB | 1600000000 |
| `many/entry_with_a_fairly_long_name_NNNN.txt` | 150 files `file N\n` (multi-block directories, htree) | 1600000000 |
| `link` | symlink to `hello.txt` (must be skipped; not on FAT/exFAT) | – |

Additionally per file system:

| Image | Tool | Particulars |
| --- | --- | --- |
| `ext4.img.gz` | `mkfs.ext4 -d` (e2fsprogs 1.47.2), 8 MiB, 4 KiB blocks | extents (depth 1 for `sparse.bin`), `inline_data` (`hello.txt`), `64bit`, `metadata_csum`, 256-byte inodes (crtime); `e2fsck -fD` builds htree; `far.bin` (see below). mke2fs 1.47.2 loses the hole at the end of `sparse.bin`; the size is corrected with `debugfs sif`. |
| `ext2.img.gz` | `mkfs.ext2 -d`, 4 MiB, 1 KiB blocks | classic block lists up to triple indirect (`far.bin`), htree |
| `f2fs.img.gz` | `mkfs.f2fs` (f2fs-tools 1.16) + kernel driver (User-Mode Linux 6.12), 64 MiB | `extra_attr,inode_checksum,inode_crtime,sb_checksum`; inline data and inline dentries; `far.bin` needs direct, indirect and double indirect node blocks |
| `fat12/16/32.img.gz` | `mkfs.fat` + `mcopy -m` (mtools 4.0.48) | VFAT LFN, additionally `SHORT.TXT` (`short\n`, 8.3 only); short names with NT lowercase bits |
| `exfat.img.gz` | `mkfs.exfat` (exfatprogs 1.2.9) + `exfat-fuse` | – |
| `ntfs.img.gz` | `mkntfs` + `ntfs-3g` (FUSE), 16 MiB, 4 KiB clusters | ADS `hello.txt:secret`; `attrlist.txt` with 80 ADS (`streamNN` = `value of stream NN`) → `$ATTRIBUTE_LIST` with extension entries; directory `compressed/` with LZNT1-compressed `text.txt` (fox sentence × 2000) and `big.bin`; `link` as an Interix symlink |
| `hfsplus.img.gz`, `hfsx.img.gz` | `mkfs.hfsplus` (hfsprogs 540.1, Ubuntu 24.04) + kernel driver (User-Mode Linux) | `frag/a.bin`, `frag/b.bin` (1 MiB each, written alternately in 4 KiB pieces with `fsync`) → extents overflow tree; `cmp/inline.txt` (decmpfs type 3) and `cmp/lzfse.bin` (type 11, damaged stream) as `osx.com.apple.decmpfs` attribute; names in NFD (`ün…`) |
| `apfs.img.gz` | `mkapfs` (apfsprogs `1bd1c1c`) + driver `linux-apfs-rw` (`0318712`) in a self-built User-Mode Linux 6.12 | one volume `Data`, unencrypted; `apfsck` checks the result before `cmp/*` is created (decmpfs type 3, type 4 with resource fork as data stream xattr, type 11) |
| `btrfs.img.gz` | `mkfs.btrfs` (btrfs-progs 6.14) + kernel driver (host module, loop mount), 128 MiB, `-m dup -d single` | `prealloc.bin`; `cmp/{zlib,lzo,zstd}.txt` (compress-force, 4 KiB in the middle overwritten → extent with offset) and `cmp/*-inline.txt`; subvolume `@home`, snapshot `.snapshots/1/snapshot`; `trash/gone.{txt,bin}` deleted → `[deleted]/gen-N/…` |
| `xfs.img.gz.gz`, `xfs4.img.gz.gz` | `mkfs.xfs` (xfsprogs 6.13.0) + kernel driver (User-Mode Linux 6.12), 300 MiB each, 4 AGs; double gzip (mkfs requires ≥ 300 MiB) | v5: crc, bigtime, nrext64, sparse inodes, rmapbt, reflink, 512-byte inodes; v4: `-m crc=0`. `far.bin`, `frag/*` (BMBT); deleted `many/deleted.bin`, `gone.bin` (recovered from the log) |
| `iso_*.img.gz` | xorriso 1.5.6, genisoimage | plain level 1, Joliet, Rock Ridge (hidden, RE/CL), RR+Joliet+El Torito (x86/floppy/EFI, files only in one namespace), zisofs, hybrid MBR, multisession (emulated TOC and dd dump with a gap of 11 400 sectors) |
| `udf102.img.gz` | `mkudffs` (udftools 2.3) + kernel driver (loop mount) | UDF 1.02, 512-byte blocks, short ADs |
| `udf150.img.gz` | ditto, `-m cdrw` | UDF 1.50, sparable partition with sparing table; additionally `Non-Allocatable Space` |
| `udf201.img.gz` | ditto, mount `nostrict` | UDF 2.01, strategy 4096, EFE, long ADs; deleted `gone.txt`, image copied while the file was open |
| `udf250.img.gz`, `udf260.img.gz` | ditto + `scripts/udf_tools.py meta` | 2.01 image (2048/4096) converted to UDF 2.50/2.60 with metadata partition (FSD/root moved out, mirror); checked via read-only mount |
| `udfvat{150,201,260}.img.gz` | `mkudffs -m cdr` + `udf_tools.py vat` | CD-R with VAT, two packet writing steps; no standard tree |
| `udf-bridge.img.gz` | `genisoimage -udf -R -J` (cdrkit 1.1.11) | ISO 9660 + UDF 1.02 on the same data, without `link` |
| `hfs.img.gz` | hfsutils 3.2.6 (Ubuntu 24.04) + `faketime -f`, 3 MiB, without mount | standard tree without symlink, `sparse.bin` written out, `many/entry_NNNN.txt` (names ≤ 31 characters), `ünïcödé.txt` (MacRoman); `12:24.txt`; `forked.txt` with a 1000-byte resource fork → `forked.txt:rsrc`; `frag.bin` in 15 pieces (extents overflow); deleted `del/gone.txt`, `filler.bin`, even `holes/hole_NN.txt` |
| `squashfs-{gzip,lzma,lzo,xz,lz4,zstd,plain}.img.gz` | mksquashfs 4.6.1, `-all-root -mkfs-time 1600000000` | xattrs on `dir1`/`hello.txt` (extended inodes); `plain`: `-noI -noId -noD -noF -noX -b 4096 -always-use-fragments` |
| `erofs-{plain,chunked,lz4,lz4hc,lzma,deflate,zstd,dedupe,frag}.img.gz` | mkfs.erofs 1.8.6, `-T1600000000 --mkfs-time --preserve-mtime` | additionally `x/{random,text,semi,dup}.bin`; variants: `--chunksize=8192`; compact 2B indexes; big pcluster + ztailpacking; MicroLZMA; full indexes (`-Elegacy-compress`); zstd; `-Ededupe`; `-Efragments` |
| `jfs.img.gz` | jfsutils 1.1.15 + JFS driver of the Debian UML kernel 6.12 (`iocharset=utf8`), 32 MiB | `frag/*` (xtree internal), `many/` (dtree external); deleted `gone/deleted_file_with_a_long_name.txt` |
| `yaffs2.img.gz` | `scripts/gen_yaffs2.py` (own generator following the specification; Debian has no yaffs2utils), 2048+64, tags with ECC at spare offset 2 | standard tree; `dir1/hard.txt` (hardlink); `versions.txt` (overwritten); `trunc.bin` (5000 → 100); deleted `gone/deleted.txt` |
| `yaffs2-inband.img.gz` | as above, 4096-byte chunks without OOB, in-band tags | `hello.txt`, `nested.txt`, `big.bin`, `versions.txt` with old state |
| `reiserfs.img.gz` | reiserfsprogs 3.6.27 + kernel 6.1 in User-Mode Linux (`debian:bookworm`; the WSL2 kernel has no ReiserFS), 3.6, 12 MiB | standard tree, `many/` (tree height 2), `tail/mixed.bin` (indirect + tail), `tail/small.txt` (direct); deleted `gone/deleted_tail.txt`, `gone/deleted_big.bin` (from the journal) |
| `reiserfs35.img.gz` | ditto, format 3.5; `scripts/reiserfs35_pad.py` pads `.`/`..` (Linux 6.1 otherwise rejects its own 3.5 directory items) | flat: `hello.txt`, `big.bin`, `mixed.bin`, `small.txt`, `keep.txt`, two deleted files |
| `ufs1.img.gz`, `ufs2.img.gz`, `ufs2-be.img.gz` | NetBSD `makefs` 20190105-3 (`-t ffs`, without mount); UFS1 LE and UFS2 LE with 4096/512, UFS2 BE with 8192/1024 | standard tree + `far.bin` (2.2 MB, double indirect) + `gone/keep.txt`; deletion state simulated with `scripts/ufs_delete.py`: `gone/deleted_ufs_file.txt` (name in the slack), `gone/wiped.bin` (entry zeroed → `inode-165`); birthtime of `hello.txt` synthetic for UFS2 |
| `ntfs-deleted.img.gz` | `mkntfs` + `ntfs-3g` (FUSE), 8 MiB, 4 KiB clusters; `scripts/stage_ntfs_deleted.sh` | ADR 0028. Deleted with `rm` in the mount: `gone/big.bin` (300 000 B, non-resident), `gone/resident.txt` with ADS `note`, `trash/note.txt` and `trash/sub/inner.bin` (directories deleted too), `cmp/text.txt` (LZNT1), `twice.txt` twice (second as `twice.txt.<MFT no.>`); `over.bin` deleted and its clusters then reused by `filler.bin` → size 0; allocated: `keep.txt`, `gone/stays.txt`, `filler.bin` → `[deleted]/mft/…` |
| `deleted-fat12/16/32.img.gz`, `deleted-exfat.img.gz` | `mkfs.fat` + mtools (`mdel`, `mdeltree`) or `mkfs.exfat` + `exfat-fuse`; `scripts/stage_deleted_fat.sh` | ADR 0028. `keep.txt`, `tail.txt`, `overwriter_with_a_long_name.bin` allocated; deleted: `a_deleted_file_with_a_long_name.txt` (5000 B, LFN), `DELSHORT.TXT` (8.3 only), `OVERW.BIN` (clusters reused by the overwriter → size 0), `gone/inner_deleted_document.txt` and `gone/sub/deep.txt` (directory deleted recursively) → `[deleted]/dirent/…`; FAT32: FSInfo hint set to 2 before overwriting |
| `ext2del.img.gz`, `ext3del.img.gz`, `ext4del.img.gz` | `mkfs.ext2/3/4` + kernel driver (loop mount, privileged), 4/8/16 MiB, 1 KiB/1 KiB/4 KiB blocks, ext4 with `64bit,metadata_csum`, journal 4 MiB; `scripts/stage_ext_deleted.sh` | ADR 0028. `keep.txt`, `gone/reuse.bin` allocated; deleted `gone/deleted.txt`, `gone/big.bin` (300 000 bytes, byte *i* = *i*·7+3), `sub/a.txt`, `sub/deep/b.txt` (`rm -r sub`), `gone/over.bin` (blocks overwritten by `reuse.bin`), `gone/pad.txt` (inode reallocated). ext2 → `[deleted]/inode/[orphan]/inode-N` + `[deleted]/dirent/…`; ext3/ext4 → `[deleted]/journal/…` |
| `hfsplus-del.img.gz` | `mkfs.hfsplus` (hfsprogs, Ubuntu 24.04) + kernel driver (User-Mode Linux 6.12), 6 MiB; `scripts/stage_hfsplus_del.sh` | ADR 0028. `hello.txt`, `keep/*`, `filler.bin` allocated; `zz_gone/*` deleted → `[deleted]/catalog/zz_gone/deleted_big.bin`, `deleted_one.txt`, `many_…_001–003.txt` with content, `many_…_000.txt` and `[orphan]/inner.txt` only as thread remnants (size 0). Reallocated blocks and the journal are reproduced by the test. |
| `f2fs-deleted.img.gz` | `mkfs.f2fs` (f2fs-tools 1.16) + kernel driver (User-Mode Linux 6.12, `alloc_mode=reuse,nodiscard`), 64 MiB; `scripts/stage_f2fs_deleted.sh` | ADR 0028. `keep.txt`, `pin.bin`; deleted `trash/gone.bin` (5 MiB, direct node, 10 fsync versions of the inode), `trash/gone.txt` (inline), `trash/sub/deep.bin`, `trash/over.bin` (4 MiB, partly overwritten by `filler.bin` → size 0) → `[deleted]/node/…` |
| `apfs-deleted.img.gz`, `apfs-snapshot.img.gz` | like `apfs.img.gz` (`scripts/stage_apfs_deleted.sh`), plus `apfs-snap`, 24 MiB each | ADR 0028. `keep/keep.txt` remains; deleted `trash/gone.txt`, `trash/gone.bin`, `trash/over.bin`, `keep/snap.bin`, `olddir/sub/inner.txt`; `keep/old-name.txt` → `new-name.txt`. deleted: deletion as the last transaction without `umount` → `[deleted]/xid-N/…` from the checkpoint before, blocks in the free queue. snapshot: snapshot `snap1` before the deletion, then `keep/later.txt` → entries from the object map, data allocated |
| `ntfs-journals.img.gz` | `mkntfs`, kernel driver ntfs3 (User-Mode Linux) + `ntfs-3g`, 8 MiB; `scripts/stage_ntfs_journals.sh`, `scripts/ntfs_journals.py` | ADR 0028. Real: tree, index blocks, deletion (ntfs3), reallocation of the MFT entries (ntfs-3g) → `$I30` slack. Simulated: content of `$Extend/$UsnJrnl:$J` (sparse start 3 MiB, V2/V3/V4) and `$LogFile` (2.0). → `[deleted]/usn/…` (20), `[deleted]/i30/…` (4, 2 of them without reference), `[deleted]/logfile/…` (5), `[deleted]/mft/…` (2) |
| `ntfs-vss1.img.gz`, `ntfs-vss2.img.gz` | `mkntfs` + `ntfs-3g` (FUSE), device 6 MiB, NTFS 4 MiB, 4 KiB clusters; `scripts/stage_ntfs_vss.sh` + `scripts/gen_vss.py` | ADR 0028. Three real states; the VSS structures (header 0x1E00, catalog, stores behind the NTFS) are simulated following the public format description, not by Windows. vss2: shadow copies of state 1 and 2 (block lists chained) → `[deleted]/vss-1/old/early.{bin,txt}` (+ADS `note`), `[deleted]/vss-2/{both/twice.bin,mid/only2.bin,over.bin,fill1.bin}`; vss1: only state 2, with overlay entries. Allocated: `keep.txt`, `changing.txt`, `docs/report.txt`, `fill2.bin` |
| `f2fs-fsync.img.gz` | `mkfs.f2fs` + kernel driver (User-Mode Linux 6.12, `nodiscard`), 64 MiB; `scripts/stage_f2fs_fsync.sh` | ADR 0028, roll-forward. Written with fsync after the last checkpoint, then powered off without umount: `d/new.bin`, `d/big.bin` (direct node), `inline.txt`, `base.bin` extended; deleted before that `trash/old.bin` (blocks overwritten by the chain → size 0). Control run in the script (`RF_VERIFY`) |
| `fat32-highword.img.gz` | `mkfs.fat -F 32 -s 1` + mtools, 72 MiB (> 131 072 clusters), FSInfo hint set; `scripts/stage_fat32_highword.sh` | ADR 0028. `dir/` from cluster 70 000, `blocker.bin` on the clusters with the same lower 16 bits; deleted `dir/GONE.BIN`, `dir/a_deleted_file_with_a_long_name.txt`, `dir/EMPTY.BIN`, `dir/sub/deep.txt`. Zeroing the high words is simulated by the test |
| `udf-table.img.gz` | `mkudffs -r 2.01 -b 2048 --space=unalloctable` + kernel driver, 6 MiB; `scripts/stage_udf_table.sh` | ADR 0028. Free space as an unallocated space table; standard tree, `hole.bin` deleted (several extents) |
| `btrfs-log.img.gz` | `mkfs.btrfs -m single -d single -O block-group-tree` + kernel driver, 128 MiB; `scripts/stage_btrfs_log.sh` | ADR 0028. Block group tree, open log tree: `synced.bin` only in the log (image copied while mounted after fsync), `keep.bin`, deleted `gone.bin` |
| `ext4fc.img.gz`, `ext4fc-crash.img.gz`, `ext4xj.img.gz` + `ext4xj-journal.img.gz`, `ext4rev.img.gz` | `mkfs.ext4` (e2fsprogs 1.47.2) + kernel driver 6.6 (loop mount, privileged); `scripts/stage_ext_fastcommit.sh` | ADR 0028. **fc** (16 MiB, 4 KiB, `fast_commit`, 16 FC blocks): `gone/fc1.txt`, `gone/fcbig.bin` (100 000 bytes pattern, extent leaf outside the inode), `sub/inner.txt` created and deleted via `fsync` → `[deleted]/fast-commit/…`; `-crash` = copy in mounted state; `over.bin`/`pad.txt` (inode number reallocated) → no entry. **xj** (4 MiB, 1 KiB, journal device 2 MiB, `journal_dev`): `gone/deleted.txt`, `gone/big.bin` deleted; only with the journal device `[deleted]/journal/…`. **rev** (16 MiB): `rm -r old`, directory block of `new/` reallocated (revoke) → `a1.txt` only as `[deleted]/journal/[orphan]/inode-N`. Generation is timing-dependent (5 s commit interval). |
| `ext4-backup1k.img.gz`, `ext4-backup4k.img.gz` | `mkfs.ext4 -d` (e2fsprogs 1.47.0, `E2FSPROGS_FAKE_TIME=1600000000`, fixed UUID/hash_seed), 12 MiB with 1 KiB blocks or 40 MiB with 4 KiB blocks and `-g 8192` | ADR 0065. `hello.txt` ("backup superblock test"), `docs/data.bin` (200 000 bytes, byte *i* = (*i*·7+3) mod 256), `docs/sub/note.txt`; superblock copy in group 1 (block 8193 or 8192 = 32 MiB, not at the standard location). The test (`tests/hardening_ext_backup.rs`) destroys the primary superblock |
| `hfsplus-del2.img.gz` | `mkfs.hfsplus -J -c d=1` (hfsprogs, Ubuntu 24.04) + kernel driver (User-Mode Linux 6.12, `-o force`), 6 MiB; `scripts/stage_hfsplus_del2.sh`, journal from the intermediate states with `scripts/hfsplus_journal.py` | ADR 0028. Allocated: `hello.txt`, `keep/keep.txt`, `keep/frag_keep.bin` (30 extents), `keep/cmp_keep.txt` (decmpfs type 3). Deleted `zz_gone/`: `a_frag.bin` (30 extents, overflow remnants in the slack), `b_inline.txt` (type 3), `c_lzvn.bin` (type 7), `d_rsrc.bin` (type 4, without fork), `e_forked.txt`, `f_versions.txt` (12 → 6000 bytes), `fill_…_000–039.txt`. Journal reproduced (three transactions, clean, the first across the end of the ring; no Linux tool replays HFS+ journals). UF_COMPRESSED and resource forks are set by the test. |
| `apfs-deleted-cmp.img.gz` | like `apfs-deleted.img.gz` (`scripts/stage_apfs_deleted.sh`, variant `deleted-cmp`), 24 MiB | ADR 0028. `keep/cmp/*` allocated, `trash/cmp/{inline.txt,rsrc.bin,lzfse.bin}` (`extras.py decmpfs`) deleted as the last transaction → `[deleted]/xid-N/trash/cmp/…`; the test sets UF_COMPRESSED in the former inode. |

`far.bin` (`scripts/extras.py far`): 9 GiB + 4 KiB, sparse, 4096 bytes each of `0x11` at 0,
`0x22` at 5 MiB, `0x33` at 13 MiB, `0x44` at 9 GiB.

## Generating

```sh
./generate.sh [workdir]
```

Needs Docker with `--privileged` (loop devices, FUSE). Procedure:

1. `scripts/stage_hfs_mkfs.sh` in `ubuntu:24.04`: empty HFS+/HFSX volumes
   (hfsprogs is not packaged in Debian trixie).
2. `scripts/stage_main.sh` in `debian:trixie-slim`: ext2/ext4/FAT/exFAT/NTFS directly or via
   FUSE; HFS+, HFSX and F2FS are filled in User-Mode Linux (`user-mode-linux` package) with the
   real kernel drivers, because the host kernel (WSL2) does not have these drivers.
3. `scripts/stage_apfs.sh` in `debian:trixie-slim`: builds a UML kernel from
   `linux-source-6.12`, the out-of-tree module linux-apfs-rw and apfsprogs (both GPL-2.0,
   only used as tools, no code from them in FLOW), formats with `mkapfs -L Data`
   and copies the tree in with the kernel driver inside the UML guest.

4. ADR 0026 (`scripts/stage_*.sh`): btrfs (host kernel module, privileged), ISO 9660 (xorriso,
   genisoimage), UDF (mkudffs + host kernel, privileged; `udf_tools.py` builds the metadata partition
   and VAT steps that no Linux tool writes), XFS and JFS (User-Mode Linux), HFS and the
   Apple Partition Map `../partition/apm.img` (hfsutils, parted in `ubuntu:24.04`, hfsutils is missing
   in trixie), SquashFS and EROFS (unprivileged), YAFFS2 (own generator), ReiserFS
   (`debian:bookworm`, kernel 6.1 in User-Mode Linux), UFS (makefs, deletion state via script).
   Further test data: `../volmgr/` (LVM2, MD RAID, LUKS→LVM) and `../optical/` (CD raw formats),
   each with its own `generate.sh` and README.

The images are not byte-for-byte reproducible (tool timestamps, UUIDs,
ctime/btime); file contents and mtimes are. The tests only check those.

## Further tests with these images

- `apfs_decmpfs`, `hfsplus_decmpfs`, `hfsx_decmpfs`: Linux cannot set `UF_COMPRESSED`;
  the test sets the flag in the inode (APFS, checksum recomputed) or catalog entry
  (HFS+) and checks size/content of the unpacked files and `Unsupported` for LZFSE.
  Linux cannot write HFS+ resource forks (`<file>/rsrc` → ENOTDIR); type 4 is
  only covered there by a unit test (`fs::decmpfs`).

- `apfs_encrypted_volume_is_rejected`: clears `APFS_FS_UNENCRYPTED` in the volume superblock
  (checksum recomputed) → `ImageError::Encrypted`.
- `apfs_multiple_volumes_get_prefixes`: registers the same volume a second time in
  `nx_fs_oid` (mkapfs only creates one volume) → paths `Data/…` and `Data-1/…`.
- `fuzz_*`: truncation to 0–89 % and random bit flips in non-empty sectors; all
  files are read (bounded); errors are allowed, panics and hangs are not.
  `fuzz_apfs_resealed` recomputes the Fletcher checksum after the flip so that the
  errors reach the parsers. Longer runs: `FLOWN6_FUZZ_ITERS=50000 cargo test
  --release -p flown6-image --test fs_images fuzz` (last run with
  `CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true` without findings).

Sample files for carving are under `../carve/` (7z from 7-Zip, RAR 4/5 from rar, Matroska/WebM from
ffmpeg, MPF JPEG from Pillow; synthetic content; `../carve/generate.sh`).
