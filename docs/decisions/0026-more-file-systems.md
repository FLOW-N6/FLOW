# 0026 – More file systems, volume managers, optical media and deleted files

Date: 2026-11-10 · Status: accepted · changes: 0002 (LVM2 was rejected) · extends: 0018
(deleted records in the viewer), 0023 (nested encrypted volumes)

## Context

Wanted: read all file systems common in forensics, explicitly including btrfs, APFS (already
present), CDFS, ISO 9660, Joliet and UDF. Until now: APFS, HFS+/HFSX, NTFS, ext2/3/4, F2FS,
FAT12/16/32, exFAT; partition tables MBR and GPT; LVM2 rejected.

Scope decisions (2026-11-10):

- Scope: stage A (btrfs, ISO 9660/Joliet/Rock Ridge/El Torito, UDF, XFS, HFS, Apple Partition
  Map), stage B (SquashFS, EROFS, YAFFS2, LVM2, Linux MD RAID) and from stage C everything except the
  very elaborate formats: UFS1/2, JFS, ReiserFS 3, BSD disklabel, Windows LDM. **Not**:
  ZFS, ReFS, Storage Spaces (detected and rejected with a clear message).
- CD/DVD: raw formats too (`.bin/.cue`, `.nrg`, `.mdf/.mds`, `.cdi`); every session is read.
- Several namespaces (Rock Ridge/Joliet/ISO 9660/UDF): the best one is the main tree, the others
  appear with a prefix where they differ.
- btrfs: subvolumes and snapshots with their path as prefix; no multi-device.
- Deleted files: the new file systems already deliver deleted files or files present only in
  earlier states.
- Test data: no real media available; everything is checked with synthetic images.

## Decision

### Common rules

- As before pure Rust, read-only, no panic on broken input, no endless loops
  (cycles in directory trees and chains are detected), sizes and counts bounded
  (`fs::util::check_size`/`check_count`).
- `fs::probe` gives the readers the first 128 KiB (`fs::HEAD_LEN`), because superblocks lie up to
  64 KiB + 8 KiB (btrfs, ReiserFS, UFS2) and ISO/UDF from 32 KiB.
- **Deleted files:** `Entry::deleted(state, path, size)` places them under
  `[deleted]/<state>/<path>` and sets `Entry.deleted = Some(state)`. The state has no
  colon (e.g. `session-1`, `gen-4711`, `unalloc`, `orphan`). The engine turns every row
  from such a file into a deleted row: `source_ref` =
  `recovered:file-<state>:<original reference>`, in the record `deleted: true` and
  `recovered_from: file-<state>`. Thus the canonical data layer Q3/§4.3 (`is_deleted`)
  and ADR 0018 apply without change in the viewer. The source panel (`raw.rs`) strips the state again.
- **Several namespaces:** main tree without prefix; files that only another namespace shows
  (different data area or different size) under `[joliet]/…`, `[iso9660]/…` etc.
  `FileSystem::data_offset` returns the data start of a file for this.
- **Volume layer** (`container/volume.rs`) is recursive: unlock encryption →
  volume manager (`volmgr`: LDM only on the whole image, LVM2, MD RAID) → hybrid ISO
  (ISO 9660/UDF at 32 KiB takes precedence over MBR/GPT/APM) → partition table (GPT, MBR, APM; in
  MBR partitions 0xA5/0xA6/0xA9 BSD disklabel) → file system. Depth at most 5. Path prefixes
  are chained (`p2/vg0-root/…`). Missing parts (further PVs, RAID members) are reported per
  volume, not as an abort.
- **Optical session starts:** `BlockDevice::session_starts()` returns the session starts if
  the container knows them (cue/nrg/mds/cdi); otherwise ISO 9660 searches by itself.
- **Compression:** zstd via `ruzstd` 0.8.3 (MIT), xz/lzma via `lzma-rs` 0.3.0 (MIT,
  dependencies `byteorder` Unlicense/MIT, `crc` MIT/Apache-2.0), LZO1X as own decoder
  (`fs::lzo`, checked against liblzo2), gzip/zlib via `flate2`, lz4 via `lz4_flex`.

### Per format

All readers are own pure-Rust implementations based on public format descriptions; code from
Linux, The Sleuth Kit, libyal or the tools was not taken over (only read as format knowledge).
Test images are created with the official tools in Docker
(`crates/flown6-image/tests/data/fs/generate.sh`, `…/volmgr/generate.sh`, `…/optical/generate.sh`).

| Format | Module | Deleted files (state) |
| --- | --- | --- |
| btrfs | `fs/btrfs*` | older states from the `backup_roots` (`gen-<G>`) |
| ISO 9660/Joliet/Rock Ridge/El Torito | `fs/iso9660*` | files of earlier sessions (`session-<n>`) |
| UDF 1.02–2.60 | `fs/udf*` | deleted FIDs with valid FE (`deleted`), older VATs (`vat-<block>`) |
| XFS v4/v5 | `fs/xfs*` | free inodes and inode log items (`unalloc`) |
| HFS | `fs/hfs*` | catalog records in slack and in free nodes (`catalog`) |
| SquashFS 4.0, EROFS | `fs/squashfs*`, `fs/erofs.rs` | none (created read-only) |
| YAFFS2 | `fs/yaffs2.rs` | unlinked/deleted objects (`unlinked`), older versions (`seq-<n>`) |
| JFS | `fs/jfs.rs` | free inodes with valid xtree (`unalloc`) |
| UFS1/UFS2 | `fs/ufs.rs` | free inodes with plausible block pointers, names from directory slack (`unalloc`) |
| ReiserFS 3 | `fs/reiserfs.rs` | old leaf nodes in free blocks (`unalloc`) and in the journal (`journal`) |

- **btrfs:** superblock at 64 KiB, `sys_chunk_array` and chunk tree: SINGLE/DUP complete,
  RAID1/1C3/1C4 via any local copy, RAID0/10/5/6 only with local stripes; several devices →
  `Unsupported`, unless all chunks are readable on this device. Checksums are not verified;
  every node header is validated (bytenr, fsid, level, generation = pointer generation), with DUP
  falling back to the second copy. Walk from FS_TREE; subvolumes and snapshots under their path
  (only with matching ROOT_REF), unlinked ones under `[subvol-<id>]/`; `inode` = `<subvol>:<ino>`,
  btime = otime. Extents inline/regular/prealloc/holes, zlib, LZO (btrfs segments) and zstd.
  Deleted: from the `backup_roots` only nodes missing in the current state; regular inodes whose
  inode (same generation) or path is missing today (renamed files therefore appear under the
  old path). Not: log tree, encrypted extents. Source: btrfs docs "On-disk Format".
- **ISO 9660/Joliet/Rock Ridge/El Torito:** VD set from sector 16 (PVD, Joliet SVD `%/@` `%/C` `%/E`,
  Enhanced VD, Boot Record), block size from the VD; versions `;n` removed, the highest applies;
  "associated" as `<name>:associated`; multi-extent and interleave. Rock Ridge (SUSP/RRIP 1.12):
  SP, CE, NM, PX, TF, RE/CL; zisofs (`pz`). Main tree Rock Ridge > Joliet > ISO 9660, differing
  files under `[joliet]/`, `[iso9660]/`. El Torito as `[boot]/boot-<n>-<platform>.img`.
  Multisession: session starts from the container, otherwise search from sector 0/32 (emulated TOC)
  and in windows of 20 000 sectors after the session end; main tree = last session. Not: High
  Sierra, zisofs2. Sources: ECMA-119, Joliet Specification, IEEE P1281/P1282, El Torito 1.0.
- **UDF:** ECMA-167 and OSTA UDF 1.02–2.60; NSR02/NSR03, anchor 256/512 or N-256/N-1, sectors
  512–4096, main/reserve VDS; partition maps type 1, sparable, virtual (VAT 1.50/2.0x), metadata
  (with mirror); ICB strategies 4/4096, FE/EFE, all AD kinds, AED chains. Named streams are
  not delivered. The Linux driver truncates deleted files to 0 when freeing them; they then
  appear only with name and times.
- **UDF bridge** (`fs/optical.rs`): UDF is the main tree, ISO 9660 files with a different data area
  additionally under `[iso9660]/` (matched via `data_offset` + size).
- **CD/DVD raw formats** (`container/cdimage*`): cue/bin, bare bin/img/mdf (sync pattern), Nero nrg
  (v1/v2, DAO/TAO), Alcohol mds/mdf v1, DiscJuggler cdi 2.0/3.0/3.5, CloneCD ccd/img/sub →
  block device with absolute addresses (LBA × 2048), gaps and audio tracks as zeros,
  `session_starts()`. Raw sectors: mode byte per sector (Mode 1, Mode 2 Form 1, 2336, subchannel);
  EDC/ECC not checked. Rejected: pure audio CDs, scrambled CloneCD data, MDS v2.
  Cross-checked with bchunk, nrg2iso, mdf2iso, iat; nrg/mds/cdi/ccd only checked against
  self-created files. Sources: CDRWIN cue sheet, ECMA-130, cdemu format docs.
- **XFS:** superblock v4 (directories v2 only) and v5 (ftype, bigtime, nrext64, sparse inodes;
  finobt/rmapbt/reflink/metadir tolerated), several AGs, inode formats local/extents/btree,
  unwritten extents and holes as zeros, directories shortform/block/leaf/node. Realtime files
  appear, `open` returns `Unsupported`. Deleted: extents from the literal area of free inodes
  (older kernels leave them in place) or from inode log items of the internal log (Linux 6.12 zeroes
  the literal area), only if all extents are free according to bnobt; names from remnants of freed
  directory entries, otherwise `inode-<n>`. Source: "XFS Algorithms & Data Structures", 3rd edition.
- **HFS:** MDB `BD` at 1024 (a wrapper with HFS+ is read by `hfsplus`); extents overflow and catalog tree;
  non-empty resource forks as `<path>:rsrc`; MacRoman → UTF-8, `/` → `:`; times are local
  time without zone and are taken over unchanged. Source: Inside Macintosh: Files.
- **SquashFS:** only 4.0 little-endian (older and big-endian are rejected); gzip, lzma, lzo, xz
  (BCJ/delta filters → `Unsupported` per block), lz4, zstd; fragments, sparse blocks.
- **EROFS:** compact/extended inodes; flat, inline, chunk-based, compressed with full and
  compact lcluster indexes, big pcluster, ztailpacking, fragments, dedupe; lz4, MicroLZMA (lzma-rs
  with a reconstructed LZMA-alone header), deflate, zstd. Unknown algorithms and multi-device →
  `Unsupported` per file. The shared decompression (`fs/squashfs/decomp.rs`) bounds every
  output and checks the chunk headers in advance for LZMA2 (protection against decompression bombs).
- **YAFFS2:** no superblock; geometry (chunk 512–16 384, spare 16–1280, tag offsets or
  in-band tags) from the first 8 MiB, chosen by the most plausible object headers matching the tags;
  asked as the last `probe`, empty and random data are not detected.
  Not: YAFFS1, big-endian or distributed tags. Only checked with an own generator (Debian has no
  `mkyaffs2image`). Source: "How YAFFS works" (Aleph One).
- **JFS:** superblock at 32 KiB, fileset inode map (IAG), xtree, dtree with UTF-16 names,
  `di_otime` → btime. On deletion JFS overwrites the lower 16 bits of the inode number in free
  dtree slots; a name is therefore assigned only when the match is unambiguous, otherwise `inode-<n>`.
  Sources: IBM "JFS Overview"/"JFS Layout".
- **ReiserFS 3:** superblock at 64 KiB (3.5 old: 8 KiB), `ReIsErFs`/`ReIsEr2Fs`/`ReIsEr3Fs`; S+ tree
  complete with level check and cycle detection; keys v1/v2, stat data 32/44 bytes,
  directory items without hash lookup, direct items (tails) and indirect items (0 = hole). No
  creation time. Deleted: strictly validated old leaf nodes in free blocks (`unalloc`) and
  in the journal (`journal`), only objects whose key is missing today; newest stat data by ctime or
  journal transaction; reallocated indirect blocks discard the file. Test images with kernel 6.1
  in User-Mode Linux; 3.5 only flat, `unalloc` only synthetic. Source: "The structure of the Reiser
  file system" (F. Buchholz).
- **UFS1/UFS2:** superblock at 8 KiB, 64 KiB, 0 or 256 KiB, magic UFS1/UFS2 (Solaris MTB like UFS1),
  both byte orders; cylinder groups with UFS1 offset, inodes 128/256 bytes, birthtime → btime;
  direct and single/double/triple indirect blocks, fragments, holes; directories 4.4BSD and the old
  format without `d_type`. Extended attributes are not delivered. Deleted (`unalloc`): regular inodes
  free according to the cg bitmap whose block pointers are plausible and whose fragments are free; name
  from entries in the slack behind an extended `d_reclen`, otherwise `inode-<n>`. FreeBSD usually zeroes
  the block pointers on deletion; such files cannot be recovered. Test images with NetBSD makefs,
  deletion state via script; Solaris and Apple UFS as well as UFS1 big-endian unchecked. Sources:
  McKusick et al. "A Fast File System for UNIX", fs(5)/dir(5), BSD headers as format description.
- **Apple Partition Map:** `ER`/`PM`, block size from `sbBlkSize` with fallback to 512; only
  data partitions; name as prefix, type in `Partition::type_name`. Source: Inside Macintosh: Devices.
- **BSD disklabel:** on the whole disk and in MBR partitions 0xA5/0xA6/0xA9; magic twice,
  both byte orders, sector 1 or offset 64, checksum mandatory; OpenBSD 48 bit; `c`
  (NetBSD also `d`) and unused ones are dropped; absolute offsets are converted to the slice.
  Only checked with synthetic labels. Sources: FreeBSD `sys/disklabel.h`, disklabel(5).
- **LVM2** (`volmgr/lvm2*`): label and PV header with CRC, metadata ring buffer (newest `seqno`),
  own parser for the config format, LVs as mapping device (`lvm2/map.rs`, also for MD/LDM).
  Linear/striped, `mirror`/`raid1` (one leg suffices), `raid0`, `raid10` with 2 images, thin (B-tree
  of the thin metadata), old COW snapshots. Warning instead of volume: extents on other PVs, RAID 4/5/6,
  cache/vdo/integrity/writecache. Deleted LVs from older ring buffer versions as
  `<vg>-<lv>-deleted-seq<N>`, only if their extents are free today. Limit: a VG spanning several
  partitions of the same image is not readable (one warning per partition).
- **MD RAID** (`volmgr/mdraid.rs`): superblocks 0.90 (both byte orders) and 1.0/1.1/1.2 with
  checksum; RAID 1, RAID 10 near with a complete copy and single-member arrays are delivered,
  otherwise a warning with the number of missing members.
- **LDM** (`volmgr/ldm.rs`): MBR type 0x42 or GPT "LDM metadata"; PRIVHEAD, TOCBLOCK, VMDB, VBLK;
  simple, spanned and mirrored volumes with a complete plex on this storage medium;
  striped/RAID-5 across several storage media → warning. Name = drive letter or volume name.
  Only checked synthetically (no Linux tool writes LDM).
- Sources volume managers: LVM2 on-disk description, device-mapper kernel docs (dm-raid,
  dm-snapshot, thin-provisioning), md(4), Linux RAID wiki "RAID superblock formats", kernel docs
  `ldm.rst`.

## Consequences

- `Entry` has a new field `deleted`; every deleted file lies under `[deleted]/<state>/`.
  Description files with `**/` globs or suffix matches (glob anchoring) automatically include deleted
  files; system detection ignores them.
- LVM2 is no longer rejected (changes ADR 0002); Storage Spaces (GPT type), ReFS and ZFS are
  detected and rejected with a clear message, for partitions only the affected one.
- `kind()` shows the whole chain, e.g. `raw+gpt+luks2+lvm2+ext4` or `cue+iso9660`.
- Test status: everything only checked with synthetic images from the official tools (or own
  generators for YAFFS2, LDM, BSD disklabel, nrg/mds/cdi/ccd, UDF metadata/VAT); real
  media were not available. Fuzz tests (truncation, bit flips) for every reader.
- New dependencies: `ruzstd` 0.8.3 (MIT), `lzma-rs` 0.3.0 (MIT) with `byteorder`
  (Unlicense/MIT), `crc`/`crc-catalog` (MIT/Apache-2.0).
- Open: multi-device (btrfs, ZFS, MD/LVM across several images), ReFS, ZFS, Storage Spaces,
  High Sierra, YAFFS1, named UDF streams. ~~Deleted files in the existing file systems
  (ext4, NTFS, FAT, exFAT, HFS+, APFS, F2FS)~~ – implemented with ADR 0028.
