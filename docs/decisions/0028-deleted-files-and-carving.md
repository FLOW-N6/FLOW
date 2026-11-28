# 0028 – Deleted files in all common file systems and file carving

Date: 2026-11-11 · Status: accepted · extends: 0026 (deleted files of the new file systems),
0018 (deleted records in the viewer), 0025 (carving in SQLite files)

## Context

ADR 0026 left open: deleted files in the older readers (NTFS, FAT, exFAT, ext2/3/4, HFS+,
APFS, F2FS). The NTFS reader explicitly skipped free MFT entries. Carving for files did not
exist; the only carving was the one inside SQLite files (ADR 0025).

Scope decisions (2026-11-11):

- Implement both: recovery via the file system metadata for all common file systems where this
  is possible, and file carving.
- Carving can be switched on and off in the Processing options.
- Additional carving option: only files that are complete with some probability, or
  fragments too (e.g. header without end).

## Decision

### Deleted files via the metadata (always active)

As in ADR 0026: `Entry.deleted = <state>`, path `[deleted]/<state>/<original path>`; in the
case file `recovered:file-<state>:…`, `deleted: true`. Common rules:

- **Content only if it is plausibly still there:** all data areas are free according to the
  allocation information. Otherwise the file appears with name and times, but size 0.
- Parent path not resolvable → `<state>/[orphan]/<name>`; name unknown → `inode-<n>`.
- Same path several times → suffix `.<inode>` (or start cluster, catalog ID). Since 2026-11-27 in the
  state instead (`[deleted]/<state>#<inode>/<path>`, ADR 0064 addendum 2026-11-27).
- Only metadata is read, no full scan of the data area.

| File system | State | Source | Limits |
| --- | --- | --- | --- |
| NTFS | `mft` | free MFT entries: name, parent chain (also via deleted directories), times, resident and non-resident data (also LZNT1), ADS; check against `$Bitmap` | reused MFT entries no longer yield content (names: see the following rows) |
| NTFS | `usn` | `$Extend\$UsnJrnl:$J`: USN_RECORD_V2/V3 with reason FILE_DELETE; only the allocated runs, a record counts only if its USN field equals its offset; last name and parent reference, path via the MFT, otherwise via directory names from the journals | name only (size 0, no times: the record's timestamp is the time of deletion); up to 2 million names and 2 GiB (the most recent) |
| NTFS | `i30` | slack of the `$I30` index blocks (behind the end entry, free blocks according to `$BITMAP`, blocks of deleted directories): strictly checked index entries with `$FILE_NAME`, four times taken over; also names with an overwritten entry header if no file of that name exists in the directory and no MFT entry has the same creation time | size 0; earlier names of renamed, later deleted files may additionally appear |
| NTFS | `logfile` | `$LogFile`: index operations (Add/DeleteIndexEntryRoot/Allocation) and InitializeFileRecordSegment from all pages with valid fixups, the LSN must match the position; last name per file | size 0; attribute operations are not evaluated; only checked against simulated logs |
| NTFS | `vss-<n>` | Windows shadow copies: header at 0x1E00, catalog, per store block list and bitmap; per shadow copy a view of the volume (own store, then younger stores, then today's volume), with the NTFS reader on top. Only files whose path is missing today are delivered, per path from the youngest shadow copy (n by creation time, 1 = oldest); content complete | no earlier versions of still existing files; at most 64 shadow copies; an unreadable store takes all older ones with it; one `$MFT` pass per shadow copy; only checked against self-created structures |
| FAT12/16/32 | `dirent` | entries with 0xE5; long name from the deleted LFN entries, otherwise short name with a leading `_`; deleted directories recursively | the FAT chain is deleted: content only if the needed clusters from the start cluster are contiguously free (fragmented files are not detected); a zeroed high word (FAT32, > 65 536 clusters) is only corrected if the cluster does not fit as is and exactly one high word of the neighbours in the directory leads to free clusters, otherwise size 0 |
| exFAT | `dirent` | entry sets with cleared InUse bit: full name, start cluster, size, NoFatChain; check against the allocation bitmap | – |
| ext2 | `inode`, `dirent` | free inodes with preserved block pointers; names from the slack of the directory blocks | the driver zeroes the inode number in the directory entry: content (`[orphan]/inode-<n>`) and name (`dirent/…`, size 0) cannot be linked |
| ext3/ext4 | `journal`, `fast-commit` | youngest valid copy of inode, extent leaves and directory blocks in the jbd2 journal (also an external journal device in another partition of the same image); with `fast_commit` additionally the tag sequences in the fast-commit area (names from CREAT/LINK/UNLINK, inode copies, block mapping from ADD_RANGE/DEL_RANGE), only with a valid CRC in the TAIL. Revoke entries separate the copies of a block by owner: a newly allocated directory block yields no names of its predecessor | ring buffer or area get overwritten; no replay; journal up to 1 GiB; if the external journal is not in the image, a hint says so in the report |
| HFS+/HFSX | `catalog`, `journal` | records in the slack of allocated leaves, in free nodes and in the journal, for the catalog, extents overflow and attributes tree. Journal: block lists with a valid checksum, from them only copies of leaf nodes of these trees; raw scan if the journal header is invalid. Several versions: youngest `attributeModDate`. More than 8 fragments via overflow remnants (chain without gaps, exact block count, everything free). decmpfs via remnants of the attribute record. Resource forks as `<path>:rsrc`, also for allocated files | journal only rebuilt from the public description, not checked against a macOS journal; LZVN/LZFSE only with size; often only the thread record remains (name without times) |
| F2FS | `node` | inode blocks in node segments that are invalid according to the SIT and whose inode number is free; name from `i_name`, parent via `i_pino`; check against SIT and SSA. The roll-forward chain (fsync without checkpoint) is replayed as when mounting: such files are allocated files | with active discard usually nothing remains; encrypted inodes (FBE) are skipped |
| APFS | `xid-<n>` | earlier states: snapshots (older entries of the volume object map) and older container superblocks in the checkpoint area; every old node must pass checksum, type, object ID and transaction; check against the space manager (not needed for snapshots). Renamed files: old path with size 0. decmpfs from xattr and data stream of the earlier state | only few checkpoints remain, and their metadata blocks are reallocated quickly; sealed volumes, physical tree and encrypted contents: no entries; Fusion: only one device |

For NTFS the precedence per file (MFT reference) is `mft` > `usn` > `i30` > `logfile`.

The readers from ADR 0026 (btrfs, XFS, UFS, JFS, ReiserFS, HFS, UDF, ISO 9660, YAFFS2) continue
to deliver deleted files; JFS now only delivers content if all extents are free according to the
block map.

### Recycle bin (Windows)

`windows/Microsoft.Windows.RecycleBin/deleted_items` reads, per `$Recycle.Bin/<SID>/$I…` (on FAT/exFAT
without SID folder: `$RECYCLE.BIN/$I…`), the original path, the original size, the deletion time
(timeline), the folder (on NTFS the user's SID) and the name of the metadata file; format version 1
(Vista–8.1) and 2 (Windows 10+). `deleted_content` lists the `$R` files as media. New in the engine
for this: pseudo columns `$file.path`, `$file.name`, `$file.dir`; UTF-16 text ends at the first
U+0000. The link from `$I` to `$R` is only recognisable through the same name remainder (no field
of its own). INFO2 (Windows XP) is not covered.

### Unpartitioned space and lost file systems

Gaps between partitions of 1 MiB or more are first searched for file systems: at the start of the
gap and at every MiB boundary the signature is checked (NTFS, FAT, exFAT, ext, XFS, APFS, HFS+,
F2FS, BitLocker, LUKS, LVM). A hit is read like a partition, prefix
`unpartitioned-<sector>`, format chain with `unpartitioned`. The rest of the gap is a leaf without
file system and is searched completely during carving.

### Unallocated space

`FileSystem::unallocated()` returns the unallocated areas (`FreeSpace`: allocation unit and
`(offset, length)` relative to the file system's device). Implemented for NTFS (`$Bitmap`), FAT (FAT
entries 0), exFAT (allocation bitmap), ext2/3/4 (block bitmaps, with BLOCK_UNINIT/flex_bg/
bigalloc), HFS+ (allocation file), HFS (volume bitmap), F2FS (SIT), XFS (bnobt), UFS
(cylinder groups), JFS (block map), ReiserFS (bitmap), btrfs (gaps in the extent tree, also with
block group tree; with extent tree v2 from the free space tree; an open log tree counts as
allocated; not with RAID0/10/5/6), APFS (chunk bitmaps and free queue of the space manager; without
Fusion tier 2) and UDF (unallocated/freed space bitmap or table; not with VAT and mastered
volumes). Read-only formats (SquashFS, EROFS, ISO 9660) return `None`, as does YAFFS2 (no
allocation information, chunks in the dump never contiguous).

### Carving (`flown6-image/src/carve.rs`, option, default off)

- **Where:** in the unallocated space of every file system and completely in leaves without a
  readable file system (unknown or damaged partition, image without file system). File systems
  without allocation information are not searched and are named in the report
  (`image.carving.skipped`). Locked encrypted volumes are not searched.
- **How:** at every boundary of the allocation unit (cluster/block; without file system 512 bytes)
  the header is checked, then the structure of the format up to the end. File headers in the middle
  of a cluster are not searched for (embedded thumbnails etc.).
- **Formats:** JPEG, PNG, GIF, BMP, TIFF (also TIFF-based raw formats), WebP/AVI/WAV,
  HEIC/AVIF/MP4/MOV/M4A/3GP, PDF, ZIP including docx/xlsx/pptx/odt/ods/odp/epub/apk/jar, OLE2
  (doc/xls/ppt/msg), RTF, SQLite, 7z, RAR 4/5, Matroska/WebM, Windows event logs (EVTX)
  and registry hives. gzip and MP3 stay out: their end does not follow reliably from the structure.
- **Complete** (state `carved`): the end follows from the structure. JPEG: valid segment sequence
  and entropy data up to EOI. PNG: all chunk checksums up to IEND. GIF: block sequence up to the
  trailer. BMP: size matches dimensions and bit depth. TIFF: tags ascending, extent from IFDs
  and strips. RIFF: chunk sequence adds up to the header size. ISO BMFF: known boxes, `moov` and
  `mdat` (images: `meta`). PDF: last `%%EOF` whose `startxref` points to a cross-reference table
  in the file. ZIP: end of central directory whose offsets add up relative to the header
  (also ZIP64). OLE2: FAT chain consistent, length from the last allocated sector. RTF: braces
  closed. SQLite: page size × page count, counters in the header consistent. 7z: start header CRC,
  length from the next header and its CRC. RAR: block chain with header CRC up to end of archive.
  Matroska: segment of known size, first-level elements add up. EVTX/hive: header and
  chunk checksums or `hbin` chain. In addition the file must be plausibly decodable without a
  decoder: JPEG needs tables and frame before their use, PNG a valid IHDR and IDAT with a
  zlib header, MP4 `moov` with `mvhd` and a non-empty `mdat`, PDF a valid version and an object.
  Follow-up images named via MPF and the MP4 of a Motion Photo belong to the JPEG.
- **Small stuff:** images below 64 × 64 pixels (dimensions from the header) are discarded
  (`CarveOptions.min_pixels`, 0 = off; `image.carving.filtered_small`).
- **No noise (engine, `flown6-engine/src/carved.rs`):** a carved file produces no
  artifacts if it is empty, consists only of zeros, or its SHA-256 equals that of a non-carved
  file (allocated or recovered via the metadata) or of an earlier carved one; the first one
  remains (complete before fragments, then by path). Hashing happens only for equal sizes.
  Report: `totals.carved_duplicates`, `totals.carved_empty`.
- **Carved SQLite databases:** complete carved `.db` files run through sqlite descriptions without
  `path_glob` if the structure matches, the query reads at least one distinctive table (no
  common name, no name from another app's query) and all descriptions matching this way belong to
  the same app; otherwise no assignment (e.g. browsers of the same engine). Report:
  `totals.carved_sqlite_assigned`. Details in `docs/case-file.md`.
- **Fragments** (state `carved-fragment`, additional option): header found, end missing or the
  structure breaks off. Delivered is the start up to the break, at most up to the next
  file header or the first empty block; without a recognisable break up to 16 MiB. Pieces without
  their own header (middle parts, ends) are not searched for: without a header the type is not
  certain, and no viewer displays them. If a checksum-protected chain breaks off (RAR, EVTX,
  hive, Matroska), the fragment ends exactly at the last valid element.
- **No duplicate finds:** whatever starts inside a complete file belongs to it. Whatever starts at
  the beginning of a file recovered via the metadata (`data_offset`) is not carved again.
- **Path:** `[deleted]/carved/<extension>/f<offset>-<length>.<extension>` (offset 14 digits, decimal,
  relative to the file system's device), under the same prefix as the file system (`p2/…`). Without
  name, times and inode. The path suffices for opening: `VolumeSource::open` also resolves it
  when the image was opened without carving (viewer, source panel, media export after the run).
- **In the case file:** like every deleted file – `recovered:file-carved:…` or
  `recovered:file-carved-fragment:…`, `deleted: true`; the files run through the same
  descriptions (media, documents, hashes, list matching). The viewer labels the state
  "carving in unallocated space" or "carving in unallocated space, incomplete". The descriptions
  `<platform>/filesystem/timestamps` (v+1) allow an empty `mtime`, otherwise every
  carved file would be a conversion error.
- **Switches:** FLOW Process, Options › Carving: "Search unallocated space for files"
  and "Include fragments (incomplete files)". CLI `flowN6 run --carve` or
  `--carve-fragments`. API `carve`/`carveFragments` in `POST /api/launcher/run`.
  `flown6_image::open_image_opts` with `OpenOptions.carve`.
- **Report:** `run.json` › `image.carving`: `fragments`, `scanned_bytes`, `files`,
  `fragment_files`, `by_type`, `skipped`.
- **Performance:** the unallocated space is read once, in packets of 64 MiB on several
  threads (like the engine: fewer on hard disks and network drives). The result is
  independent of the number of threads. Abort via the run's abort signal.

### Viewer and Processor

- **Filter "Carving"** in the "Deleted" section, independent of it: Include / Carved only /
  Hide carved / Hide fragments (API `carved=only|exclude|nofragments`). Carved =
  `recovered:file-carved:` or `recovered:file-carved-fragment:`; rows from the unallocated
  area of a SQLite file (ADR 0025) do not count.
- **Without full scan:** the artifacts of carved files lie in few ID ranges.
  `flown6-view/src/carved.rs` reads them from `segments` on the first filtering, counts only within
  them and verifies in the background (otherwise falls back to `source_ref`). Benchmark case with
  3.76 million artifacts, 400 000 of them carved (inserted): once about 1.2 s, then lists, tree and
  timeline in 1–15 ms instead of 2–7 s. Schema ≤ 4, `--live` and the HTML export compute via `source_ref`.
- **Progress:** phase `carve` with range and percentage in the status file (`runs.rs`), in the
  Processor and in the FLOW dashboard; also for runs via the CLI.
- **Summary:** after the run the Processor shows files, fragments, finds per extension,
  searched size and "not searched: …" from `image.carving`.
- **Labels of the states** in the viewer: carving, `$UsnJrnl`, `$I30`, `$LogFile`, shadow copy n.
- Open: for large cases the "Deleted" filter still reads all rows (index in
  `flown6-case` needed).

## Rejected

- **Carving on by default:** lengthens every run by reading the whole unallocated space
  and yields files without names; that should be a deliberate choice.
- **Searching for headers at every byte or sector position:** mainly finds embedded thumbnails
  and parts of allocated containers and multiplies the runtime.
- **Reassembling fragmented files** (skipping gaps, trying candidates):
  the result would be guesswork; such files appear as a fragment.
- **Fragments without header:** see above.
- **Adding carving to an existing case file afterwards:** artifact IDs are created in
  job order, derived tables and indexes would have to be rebuilt, and the
  case file would no longer be byte-identical with a fresh run. A new run with carving replaces the
  case; tags and notes are kept via `record_key`.
- **Carving file slack, guessing fragmented FAT chains, heuristically linking ext2 names and
  contents:** yields mostly fragments or unfounded assignments.

## Consequences

- Cases from disk images contain more deleted files; all are marked as deleted
  and traceable via their state.
- On opening, every reader additionally reads its allocation information (NTFS: `$Bitmap`, about
  32 MB per TB), ext3/ext4 the journal, NTFS the allocated part of `$UsnJrnl:$J`, all
  `$INDEX_ALLOCATION` and `$LogFile`, and the `$MFT` once per shadow copy. There is
  no switch for this.
- **Checked with real tools or kernel drivers** (`tests/data/fs/README.md`): NTFS
  (ntfs-3g, ntfs3: `mft`, `$I30` slack), FAT (mtools), exFAT (exfat-fuse), ext2/3/4 (also
  fast commit, external journal, revoke), HFS+ (slack remnants, overflow, decmpfs), F2FS (also
  roll-forward), APFS (linux-apfs-rw), UDF, btrfs. Carving: files from 7-Zip, RAR, ffmpeg and
  Pillow, plus a run via the CLI with a real JPEG and PDF.
- **Only checked against self-created structures:** `$LogFile`, HFS+ journal, FAT32 high word,
  btrfs extent tree v2, EVTX, registry hives, Motion Photos. Assumptions are marked in the code
  (`ASSUMPTION` markers) or in the module docs.
- **Checked with data written by Windows** (2026-11-11, Windows 11, `tools/windows-testimage.ps1`:
  VHD with NTFS, FAT32 and exFAT; deletion, recycle bin, whole folder, overwriting by
  filler files, `$UsnJrnl`, two shadow copies). Every delivered content matches the original by
  SHA-256, no wrong content. NTFS: all 13 deleted files including ADS come back completely via the
  shadow copies, including the overwritten one; Windows had reallocated the MFT entries
  immediately, the names are additionally in `$UsnJrnl`. FAT32/exFAT: non-overwritten
  files with content (FAT without LFN with `_` instead of the first character, which Windows does not
  store), overwritten ones with name and size 0, files in the deleted folder via carving (images);
  text from an overwritten folder is missing (no carving without file structure). Recycle bin on
  all three volumes (on FAT/exFAT without SID folder). Repeatable with
  `FLOWN6_WINDOWS_TESTIMAGE=<folder> cargo test -p flown6-image --test windows_testimage -- --ignored`.
  This led to two corrections: names from `$UsnJrnl`/`$I30`/`$LogFile` and MFT remnants without
  content are dropped if a shadow copy delivers the same file with content; on FAT/exFAT the
  remnant of a move is dropped (deleted entry with start cluster and size of an allocated file,
  e.g. after moving to the recycle bin).
- **Not checked:** `$I30` slack and `$LogFile` from Windows (in the images tested, `$UsnJrnl` had already
  delivered all names), files deleted by macOS, TRIM on SSDs, images in the TB range.
- Open: earlier versions of still existing files from shadow copies; attribute operations in the
  `$LogFile`; switch for the NTFS journals (runtime on large images); MP3, gzip;
  Samsung SEF trailer; INFO2 (Windows XP); link `$I` → `$R` as a field; sealed
  APFS volumes and Fusion.
