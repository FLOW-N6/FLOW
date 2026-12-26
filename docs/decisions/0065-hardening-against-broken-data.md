# 0065 – Hardening against broken images and data

Date: 2026-11-14 · Status: accepted · extends: 0021 (creating disk images), 0014 (status files
of runs), 0028 (deleted files and carving)

## Context

Real storage media and images are considerably more broken than any test collection: truncated or
missing segments, defective chunks, unreadable sectors, overwritten metadata, cycles in directory
and B-tree structures, length fields containing nonsense. Until now the runner caught panics per
file. What **cannot** be caught in Rust, however, terminated the whole process: stack overflow
(deep recursion), failed huge allocation (length from a broken field) and access violations in C
libraries. Infinite loops held a worker forever. In FLOW, Processing ran in the UI process: a
single broken artifact terminated FLOW together with all other runs.

Goal: Imager, Processing and opening the data **always** run to completion, even in the worst
state. Errors are logged compactly and not silently discarded (canonical-data-layer Q5).

## Decision

### 1. Activities with a budget (`flown6-guard`)

Every job (description file × file) is an **activity** with key
`job:<description>:<path>` and a budget:

- **Time**: 120 s plus 1 s per 8 MiB of the file (`FLOWN6_JOB_SECONDS` sets the base value). Waiting
  for the writer (full result buffer) does not count.
- **Memory**: net memory allocated by the thread, ¼ of RAM, 512 MiB to 4 GiB
  (`FLOWN6_JOB_MEMORY_MB`). Counted by the global allocator `GuardAlloc` (in `flown6-engine`).

Once the budget is exceeded, every further read of the file returns `TimedOut` ("time budget
exceeded"), or the job counts as "memory budget exceeded": the parser aborts via its normal error
path, the result is a **file error**, and the run continues.

### 2. Hard limit and supervised child process

`flowN6 run` and Processing in FLOW run as a **child process** under a supervisor:

- The child writes a **crash journal** (in the local temp folder) (`S <id> <key>` start, `E` end, `P`/`R` pause,
  `T`/`M` hard limit, `X` regular end). One line is one write call; whatever the kernel has
  survives the crash.
- **Hard limits** only under a supervisor: time = 2 × budget + 60 s (then `T`, exit 87); memory =
  a single request above the budget or twice the budget net (then `M`, the allocation fails).
- If the child ends without `X`, the supervisor evaluates the journal: if exactly one activity was
  running (or the cause is known via `T`/`M`), it is **skipped** in the next attempt and reported
  as a file error of kind `crash`/`hung`/`memory`. If several were running, they become
  **suspects**: in the next attempt each suspect runs alone (write lock; all other jobs in
  parallel with a read lock; whoever waits releases the lock). If it crashes again, the cause is
  unambiguous.
- The run starts over each time (the case file is written atomically via `.partial` anyway), up
  to 12 restarts; a crash outside any activity is retried at most once.
- For this, FLOW starts itself with `FLOWN6_WORKER=processing`; the job is passed via stdin
  (including keys – never on disk), log, phases and result as JSON lines via stdout, `cancel`
  aborts. The UI survives every crash of a run.
- Disabling (debugging): `--no-supervise` or `FLOWN6_NO_ISOLATION=1`.
- The panic hook no longer prints panics in jobs per file to stderr; message and source location
  are in the file error.
- For tests: `FLOWN6_GUARD_TEST_FAULT=<abort|stack|oom|hang|panic>:<part of the key>`.

`image create --then-run` also starts the pipeline run as a supervised child process; a crash in
Processing leaves the finished image and the acquisition report untouched.

An **encrypted iTunes/Finder backup without a password** no longer aborts a run: runs
(`allow_empty`) read it as an ordinary folder or as an archive with raw names, so that the
unencrypted parts (`Info.plist`, `Status.plist`, `Manifest.plist`) are evaluated; the note is in
`errors.jsonl`. The view and preview still report it as blocked (password required).

### 3. Compact error log `errors.jsonl`

Next to `run.json` (or next to the image for the Imager): one line per error, but at most 20
individual lines per group (stage, kind, source, message without numbers/paths), after that only
counted; at the end one line per group and a summary (`byKind`, `byStage`). Kinds: `io`,
`format`, `panic`, `timeout`, `memory`, `crash`, `conversion`, `uncovered`, `warning`. The console
shows up to 50 errors individually, above that the 15 largest groups. FLOW shows the totals in the
run result (`problems`); a display in the Viewer is optional (default: off).

### 4. Parsers and readers

Ground rules for everything that reads data from images: no panic on input data; allocations
clamped to the amount of data actually present; recursion limited and cycles detected; a broken
part (directory, inode, record, partition, chunk) never discards the whole; unreadable regions are
gaps, not a total failure; decompression limited to the declared size.

Destroyed headers (only when nothing else is detected, limited in length and time):

- **ext2/3/4**: copy of the superblock including group descriptors from group 1, 3, 5, 7, 9, 25, …
  (block size 1/2/4 KiB), otherwise on a 1 MiB grid up to 2 GiB (other group sizes);
  note "primary superblock damaged, used backup superblock in group N".
- **FAT32 without boot sector and copy** (sector 0 zeroed/unreadable): cluster size and data start
  from subdirectories (`.`/`..`), FAT size from the entries *i* → *i + 1*; the FAT copy with more
  evidence is read. A FAT entry 0 in the middle of the chain of an allocated file counts as
  damage: files are read on contiguously, directories as long as the next cluster looks like
  directory entries.
- **No partition table and no file system at the start**: search for lost partitions
  (sector 63 and every MiB up to 64 GiB, at most 20 s) by signature or by an ext superblock copy
  whose group number yields the start (prefix `unpartitioned-<sector>`).
- Notes about the detour (copy used, geometry reconstructed) appear as the file system's first
  note in the run report – also for NTFS/FAT32 boot sector copies.
- squashfs, erofs, ISO 9660, JFS, ReiserFS, UFS and YAFFS2 report skipped parts compactly per
  kind (count and three examples) instead of silently.
- **Carving**: foreign PDF ends and ZIP EOCDs are checked by sampling without moving the search
  window, ZIP EOCDs arithmetically up front; previously every headerless PDF/ZIP candidate read
  a 256 KiB window per foreign end (read amplification in the test 34× → 4×).

Open: FAT12/16 without boot sector (fixed root directory); ext with `meta_bg` beyond
`s_first_meta_bg` and with `sparse_super2` at deviating copies; the search for lost partitions in
gaps between existing partitions only by signature (not via superblock copies); the EOCD search
still runs once per carving thread.

### 5. Imager: resuming, ranges with offsets, giving up

- **Target full or storage medium gone during direct E01/AFF4 writing** is resumable like raw,
  in the container itself (no restart, no raw detour): the writers continuously save a state –
  E01 after each closed group (`sectors` + `table`/`table2`, now every 2048 chunks = 64 MiB)
  and each new segment, AFF4 after each bevy (data + index, 64 MiB). For this, the writer writes
  the AFF4 zip itself (Zip64, bevies `Stored`). On abort, the partial image is truncated to this
  state (which also frees space), and the AFF4 is finalized into a valid zip with a central
  directory; next to it are `<name>.resume.json` (format, source, saved bytes, unreadable ranges
  so far, writer state) and the map `<name>.map`. Likewise if only the finalization (tables,
  hashes, central directory) fails on the full target.
  With "resume" (`--resume`) the Imager reads back the saved chunks (zlib/Adler-32 or
  decompression checked; the hashes are derived from them), only then truncates, and continues
  reading the source from the saved state. If the partial image does not match the state, it stays
  unchanged (input error). Paths in the state are relative: the partial image, `.resume.json` and
  the map can be moved together to another target and resumed there. Compression and segment size
  stay those of the partial image.
  Rejected: a raw intermediate image (needs more space on the full target) and "truncated container
  + follow-up image" (two images instead of one). Cancellation by the user discards the partial
  image as before; segmented raw is still not resumable.
- **Unreadable ranges with byte offsets**: After finalization the Imager writes `<name>.map`
  (GNU ddrescue format, `-` = unreadable, zeros in the image; after a rescue, its map is extended).
  Added to this are ranges that an image source itself only delivers as zeros (damaged chunks,
  missing segments): `BlockDevice::damaged_ranges` in `flown6-image`, in the report as
  `repair.damagedRanges` (at most 1000) with `damagedRangeCount`/`damagedBytes`.
  `repair.badRangeCount` counts all unreadable ranges (`badRanges` lists at most 10 000).
  `<name>.errors.jsonl` gets one line per kind `{"type":"ranges","kind":"bad-sector"|
  "source-damage","total",…,"listed",…,"bytes",…,"ranges":[[offset,length],…]}` with at most
  1000 merged ranges; they are complete in the map.
- **Giving up on a dead storage medium** stays at 1 h by default (and at least 1000 consecutive
  failed attempts), configurable with `--give-up <SECONDS>` or `FLOWN6_GIVE_UP_SECS`
  (FLOW: field `giveUpSecs` of the job); the wait time for a vanished device (60 s) with
  `--device-wait` or `FLOWN6_DEVICE_WAIT_SECS`.

### 6. Tests

- `crates/flown6-cli/tests/crash_recovery.rs`: abort, stack overflow, huge allocation, hang
  and panic in the run; FLOW survives a stack overflow in Processing.
- Corruption tests per parser (truncation, bit flips, zeroed/0xFF zones, self-references).
- `tools/hardening/damage.py` creates damaged copies of real images in clearly labelled
  folders (`hardening-damaged/<source>__<damage>__seed<n>/` with
  `README-DAMAGED.txt`); `tools/hardening/sweep.py` sends each through Imager, Processing
  and opening and logs exit, duration, crashes and error counts.

### 6. Addenda (2026-11-15)

- **Deadlines of the database readers**: SQLite connections on image data are interrupted after
  `FLOWN6_SQLITE_SECONDS` (default 300) plus `FLOWN6_SQLITE_SECONDS_PER_MIB` (default 2) per MiB
  (`SQLITE_INTERRUPT`). LevelDB reads through its own file layer: every read access and every
  iteration step checks the activity's budget and the deadline
  `FLOWN6_LEVELDB_SECONDS` / `FLOWN6_LEVELDB_SECONDS_PER_MIB` (same defaults, size = all
  copied LevelDB files). The result is a file error of kind `timeout`; a silently aborted read
  also counts as an error, not as complete. The deadlines apply in addition to the job's budget
  (section 1), also outside a run (Viewer, agent).
- **Viewer CSV export streamed**: a blocking thread reads row by row and sends chunks of 64 KiB;
  until the first row the time budget of a query applies, after that reading ends when the client
  drops the response. Output (BOM, `;`, formula protection, at most 500 000 rows) and SHA-256 in
  the activity log as before; only a complete export is logged.
- **Case index with a damaged exhibit** (ADR 0033): if a case file cannot be read, it is rescued
  with `recover::salvage` into `.fall-rettung/`, references to lost rows are removed and the
  derived structures recomputed (`derived::rebuild_after_salvage`); reading happens from the copy.
  If the damage only shows up during copying, the build starts over (first with rescue, then
  without the exhibit). Not rescuable: the exhibit is missing from the index
  (`meta.sources[].skipped`, `artifactIds` empty). A note per exhibit in `meta.sources[].problem`
  and `fall.errors.jsonl` (stage `fall`); the Viewer counts it in `import_error`/
  `import_skipped_count` (canonical-data-layer Q5). A schema that is too old or newer remains
  an error. The index is only rebuilt when the case file changes.
- **Faster rescue**: tables with rowid are copied block by block (20 000 rows) via `INSERT … SELECT`
  from the source attached at the target, each block one transaction; if a block fails, it runs
  row by row over the second connection (skipping unreadable regions by rowid bisection), and after
  an error-free block it goes back to block-wise. If the source's schema is not fully readable,
  only the row-by-row path is possible (in one transaction). Values are bound without copying;
  shadow tables of the full-text index are not copied if its content table has losses (it is
  rebuilt anyway in that case, with a large buffer as when writing); cache 256 MiB and multiple
  threads when sorting the indexes. A taken-over full-text index is checked for its structure
  (`integrity-check` with `rank` 0, without comparison against the content) and rebuilt if
  anything is found (SQLite reads silently corrupted bytes without an error). Measurement
  (`tests/recover.rs`, `large_salvage_timing`, 400 destroyed pages): see CHANGELOG.

## Consequences

- A run always delivers a case file, even if individual artifacts are missing; what is missing is
  listed in `errors.jsonl` and `run.json`.
- A crash costs a restart of the run (time), not the result.
- Slight overhead: two journal lines per job, counting per allocation.

## Addendum 2026-11-26: temp-space budget

Evidence decides how much is written to the temp folder: a decompressed `.gz`/`.tar.gz`/ADB
backup, an iTunes backup unpacked from an archive (each entry only bounded by its stated size), a
SQLite or LevelDB copy of a huge (sparse) file a description matches. Without a limit such
evidence fills the temp disk and stops the run and everything else on that disk.

- Every temp write goes through a lease of `flown6_guard::temp`. **Artifact leases** (SQLite copies
  incl. WAL/journal/attached files/gunzip, LevelDB copies, zip entries spooled to disk, the
  inspection tools) count against one budget per process = per run: `FLOWN6_TEMP_LIMIT` (bytes,
  suffix `K`/`M`/`G`/`T`, binary), default 20 GiB. A lease gives its bytes back with its temp
  folder.
- **Container leases**: unpacking the exhibit the examiner chose (top-level `.gz`/`.tar.gz`, ADB
  backup, nested zip, iTunes backup in an archive, `Manifest.db` copy) and the per-worker bounded
  media copies for thumbnails (≤ 4 GiB each; larger videos one at a time and only with room to spare,
  addendum 2026-12-26 of ADR 0029). Their size is legitimately that of the evidence, so
  they do not count against the budget.
- Both kinds stop when the free space of the temp folder would drop below a reserve:
  `FLOWN6_TEMP_RESERVE`, default 2 GiB (queried at most every 64 MiB per lease).
- A refused write is an I/O error ("temp space budget of the run exceeded …" / "temp space low
  …", kind `io` in `errors.jsonl`); the artifact or container ends with it, partial copies are
  deleted, the run continues.

## Addendum 2026-11-26 (2): orphaned workers, one run per target, cancel while finishing

- The Processing child of FLOW (`FLOWN6_WORKER=processing`) treats EOF on stdin as "parent gone"
  like the lifeline of `flowN6 run`: it cancels, and after 20 s ends hard (exit 3), removing
  `<case>.partial` and an exhibit it had not yet added to its case. Before, it only set the cancel
  flag; a run already in the finishing step computed on for minutes and wrote a complete case file
  nobody was waiting for, while FLOW listed the run as interrupted.
- Finishing the case file (indexes, derived tables, full-text and content index, `VACUUM`) honours
  the cancel signal: the running SQLite statement is interrupted (`InterruptHandle`) and the steps
  check it in between. Cancelling there took up to the 60 s watchdog before.
- `flowN6 run` and every run of FLOW hold an exclusive lock on `<out>.lock` for the whole run
  (`std::fs::File::try_lock`; removed at the end, released by the operating system on a crash). A
  second run into the same target – another CLI call, a second FLOW, a network node – fails at
  once instead of deleting the first one's `<out>.partial` or replacing its result. A run without
  `--overwrite` (FLOW: without "Replace") checks again under the lock, right before the rename,
  that no case file appeared meanwhile.
- Copying media into the media store stops on cancel (it used to copy to the end).
- Mail containers (PST/OST) are walked with progress ("Mail container …: n item(s) read …", about
  once a second) and stop on cancel; before, a 1.4 GB PST took 10–20 s to cancel.
- Image access notices (`image.warnings`: unreadable ranges read as zeros, incomplete segment
  series, partitions or file systems left out, unsupported format) are part of `--strict` (exit 2),
  are printed as a warning at the end of `flowN6 run`, appear in FLOW Process (detection and the
  run summary, "complete – with warnings") and always in the banner of FLOW Explore
  (`problems.imageWarnings`), not only with the optional error display.

## Addendum 2026-11-26: truncated images and destroyed roots are reported

Damage that loses files without an I/O error was silent:

- **Truncated image.** For each file system the volume layer compares the size in the header (ext,
  NTFS, FAT, exFAT, XFS, F2FS, HFS+/HFSX, APFS container, single-device Btrfs) with the device and
  reports "... N MiB according to its header, but only M MiB in the image – truncated image". F2FS
  no longer turns block addresses beyond the end of the image into holes for allocated files: the
  block stays in the list and reading fails ("data block outside the device"), so the file is an
  error instead of reading zeros under its name and size. Deleted files there stay "content not
  recoverable" (size 0, recorded size kept).
- **Unreadable child inodes.** XFS, F2FS, ext2/3/4 and UDF count directory entries whose inode or
  file entry cannot be read ("N directory entries skipped whose inode is not readable (files or
  directories missing)"); F2FS also counts directories with unreadable dentry blocks.
- **Destroyed roots.** exFAT: a root without allocation bitmap and up-case table entries;
  FAT: a FAT32 root cluster that is invalid or free in the FAT, an unreadable root chain, or an
  empty root while the FAT still lists allocated clusters; NTFS: MFT records that are neither
  `FILE` records nor empty ("records overwritten or damaged (no FILE signature) – files are
  missing").
- **Containers.** A truncated Ex01 (EWF2 descriptors after the data, chain linked backwards from
  the end) lost its whole chain; the sections before the cut are now found by searching forwards
  for descriptors with a valid Adler-32, like the E01 recovery. An AFF4 volume whose zip central
  directory is missing reads its members from their local headers (CRC-32 checked); a cut further
  into the data also loses `information.turtle`, which writers put last.

Tests: `fs_deleted_f2fs::truncated_image_is_reported_and_missing_blocks_are_errors`,
`fs_xfs::truncated_xfs_is_reported`, `fs_damage_core::{exfat_zeroed_root_is_reported,
fat16_zeroed_root_is_reported, ntfs_overwritten_record_is_reported}`,
`container_damage::{ex01_truncated_opens_and_reads, aff4_truncated_opens_from_local_headers}`.

## Addendum 2026-11-27: run reports per case file, build identity, stored-hash check

- **Run report per case file.** `run.json` and `errors.jsonl` belonged to the folder: a second
  case file in the same folder (`flowN6 run --out b.db` next to `a.db`) overwrote the report of the
  first, and readers then attached the image and the SHA-256 of `b.db` to `a.db`. A case file named
  `case.db` (FLOW Process, exhibits) keeps `run.json`/`errors.jsonl`; any other name gets
  `<stem>.run.json`/`<stem>.errors.jsonl` (`flown6_case::store::default_run_report`,
  `default_errors_log`). Readers (`run_report_of`: portable case, `Fall::wrap_case`, case list,
  `fall_api`, the viewer's integrity check and error summary, `flowN6 extract`) take the report under
  the case file's own name; a folder-wide `run.json` of an older run only if its `case.path` names
  the case file and, where the reader knows the case file's hash, its `case.sha256` is that hash
  (`recorded_sha256_for`) – otherwise it is treated as no report instead of "changed after
  processing". A portable package copies only the case file's own report (under the name readers of
  the copy look for) and warns about a foreign one.
- **Canonical paths.** `image.path` and `case.path` of a CLI run are canonical absolute paths
  (`flown6_case::store::canonical_path`, without the Windows `\\?\` prefix); a relative path named a
  folder nobody knows later.
- **Build identity.** `engine_build` (git commit, 12 hex digits, `+dirty` for a modified tree,
  `unknown` without git; `FLOWN6_BUILD_COMMIT` at build time overrides) from a build script in
  `flown6-engine`, shared by `flown6-acquire`. It is in the run report, `meta.engine_build` of the
  case file, acquisition and memory reports (`Build:` line) and `flowN6 version --json`, so that
  case files of different builds of one version can be told apart. The script reruns on commits,
  checkouts and index changes, not on every edit (that would rebuild the engine and all above it).
- **Stored-hash check (optional).** `flowN6 run --verify-stored-hashes`, in FLOW Process
  **Verify the hashes stored in the image (E01/AFF4)**, default off: after reading, the media data of
  an E01/Ex01 or AFF4 container is hashed once more (readers in parallel, hashed in order) and
  compared with the hashes the acquisition stored. Result in `image.stored_hashes_check`
  (`verified`, `mismatch`, `damaged`, `not_applicable`) and in the run summary; `mismatch` and
  `damaged` become a notice of the image access (`image.warnings`, `errors.jsonl`, `--strict`). A full
  image hash for other formats was not added: they store nothing to compare with, and the
  acquisition already hashed them.

Tests: `flown6-case` `store::tests::{run_report_names, run_report_lookup,
legacy_report_needs_path_and_hash, canonical_paths_are_absolute}`, `flown6-engine`
`stored_verify::tests::*`, CLI `core_commands::{version_json, run_reports_are_named_after_the_case_file,
run_on_a_different_image_needs_confirmation}`, `flown6-view` `portable::foreign_run_report_is_not_copied`,
`launcher::run_open_close_and_overwrite_protection`.
## Addendum 2026-11-27: damage per file, unsafe archive entries

**Damage per file.** The image notes said how many container ranges were read as zeros or fail
their stored checksum, but not which files that hit: a file read partly as zeros got a different
hash and looked intact in the viewer. Now every container device opened through the volume layer
is wrapped in `damage::DamageTracking`. While a file is hashed (`damage::track`, handed on to
the read-ahead threads of `prefetch`), each read asks the container which damaged ranges it
touched (`BlockDevice::damage_in`: unreadable ranges as `zeroed`, EWF chunks with a wrong Adler-32
as `checksum`) and adds them to the file. Offsets are those of the container, so partitions,
volume managers, encryption and nested images in between do not matter. The runner writes
the files with damage to `run.json` (`damaged_files`: `path`, `ranges` [{`device`, `kind`,
`offset`, `len`}, at most 64, further ones counted in `more`], `zeroed_bytes`,
`checksum_bytes`; `totals.damaged_files`) and one `errors.jsonl` line each (stage `image`, kind
`damaged`, the usual grouping: 20 lines per pattern, then counted). No schema change: the viewer
shows them through its banner of image notes. A schema flag on `source_files` can follow if
the viewer is to filter on it.
Limits: only hashed files are checked (the ones the run touches); data served from a cache above
the container (a decompressed block of a compressed file system shared by small files) is
attributed to the file that loaded it; the file system metadata read for a file counts with it.

**Unsafe archive entries.** Tar (also tgz, adb backups), zip and AFF4-L dropped entries whose
name climbs out of the archive (`../x`), symbolic links leaving the archive and hard links to
targets not in the archive, without a word. Name and content are evidence, so they are kept
under `[unsafe]/` (`unsafe_path`: `..` becomes `[..]`, so the path can never climb out of a
folder it is exported to); a link there holds its target as content. One counted note per
archive: "tar: 3 unsafe entries kept under [unsafe]/ (1 name climbing out of the archive (..),
1 symbolic link …, 1 hard link …; links hold their target as content); first: "../evil.txt"".
Absolute names (`/x`) stay at their path without the leading `/` and are counted in the same
note. Symbolic links inside the archive are still left out, as in file systems. Zip archives
read from local headers only (no central directory) carry no file type, so only `..` names are
recognised there.

Tests: `damage::tests`, `container::util::damage_tests::damage_ranges_merge`,
`ewf::tests::uncompressed_chunk_checksum_is_verified`,
`prefetch::tests::readers_report_damage_to_the_callers_scope`,
`containers::damage_per_file_e01_truncated`, engine `damaged_image`;
`containers::aff4_logical_unsafe_name_kept`,
`archive::tests::{tar_unsafe_entries_kept, zip_recovered_unsafe_name_kept,
link_targets_leaving_the_archive}`, `containers::{tar_and_tgz, zip_archive, adb_backups}`,
`lib::tests::unsafe_paths_never_climb`.

## Addendum 2026-12-26: records without source file are kept

Until now a rescue deleted readable records whose row in `source_files` was lost, and only counted
them. They are now kept:

- **Placeholder**: each lost source file gets one row under its old ID with the path
  `[source file unknown]/<ID>`, size 0, no hashes, no times, and `hash_note` "source file unknown: its
  entry was lost through damage to the case file" (`derived::keep_without_source`). One per lost file
  and not one per exhibit: records of one file stay together, and records of two files with the same
  `source_ref` do not get the same key. The path states a fact about the damage, not a place in the evidence.
  `is_unknown_source` recognises it by path **and** missing hash, so that a real, hashed file of that name
  is none. The schema does not change; older readers show the path.
- **Where**: rescue of an exhibit for the case index, the rescued copy the viewer opens, merging
  (which read such records and skipped them without a word), the exporters and the HTML export
  (placeholder in memory only; the exported case file stays byte-identical).
- **Shown**: path in lists and CSV; detail, source tab, file view and report name the reason and show
  neither size nor hash; JSONL has `source_file_unknown`; CASE has a file without facets whose IRI
  includes the exhibit, so that the same placeholder in two cases is not taken for one file. In a
  duplicate group a copy with a known source file represents the group.
- **Keys**: in the exhibit itself the stored `record_key` is kept. In a case index and a merged case it is
  computed from the placeholder path: stable for every rebuild from the same case file, but not the
  key from before the damage. Annotations made in the case before stay in the sidecar under the
  old key and are reported as not matched; they are not assigned by guessing.
- **Still removed and counted**: records whose description is lost or whose reference to a source
  file is not a number, and links between records and media of which one side is lost. Media lose the
  reference to a lost source file.
- The note of the exhibit says "Kept without source file: n records". Such a rescue does not count as
  lossless. Existing case indexes change only when they are rebuilt.
