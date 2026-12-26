# ADR 0064: File versions in the tree

Status: accepted (2026-11-14)

## Context

Since ADR 0026/0028, deleted files and files from earlier states (shadow copies, sessions of a CD,
generations) are stored under `[deleted]/<state>/<path>`. This keeps every path unique, but in the
Imager tree and the Viewer they appeared as a technical folder `[deleted]` (or `[vss]` in the
Imager, ADR 0061) instead of at their location. An investigator asks "what existed under this path,
and what did it look like when?". In addition, shadow copies only provided files that are missing
today, not earlier versions of files that exist today.

## Decision

**Unique paths stay; the display groups by original path.** `flown6_image::versions` splits
`[deleted]/<state>/<path>` (also below a prefix such as `p2/[deleted]/…`) into state and original
path and assigns the state to a kind:

| Kind (`state`) | States | Meaning |
|---|---|---|
| `current` | – | present today |
| `snapshot` | `vss-<n>` | version from shadow copy n (1 = oldest) |
| `earlier` | `session-*`, `gen-*`, `checkpoint-*` | earlier state of a versioning file system |
| `deleted` | `mft`, `unalloc`, `dirent` (FAT) … | deleted, content from the metadata (may be overwritten) |
| `name-only` | `usn`, `i30`, `logfile`, `mft`/`dirent`/`xid-*` (APFS) without data | deleted, name only |
| `carved` | `carved`, `carved-fragment` | without path; shown under `[carved]/` |

The Imager (Rust), the Viewer (Rust, `files.rs`) and the HTML export (`web/src/versions.ts`) use the
same logic.

**Content unknown** (2026-11-26). A bare name, or a deleted file whose data is lost while the file
system still names its size (`Entry::recorded_size`: NTFS, FAT, exFAT, F2FS, ext4, APFS), reads as
zero bytes but is no empty file. Processing stores no hash for it (`sha256`/`md5` empty in
`source_files`, `null` in the record), so it is never grouped with real empty files as a duplicate
(ADR 0072), never matches a hash list and is never "same as today". The viewer shows "content
unknown" instead of a hash, also for case files written before (which carry the SHA-256 of zero
bytes), offers only the details of such a file, and a recorded size makes a name-only entry
"deleted, content overwritten (size)". An APFS `xid-*` entry without content is either the earlier
name of a file that still exists (renamed or moved) or a deleted file whose extents are gone (then
with its recorded size).

**Stacking.** All versions of a path are one row. The current one is shown, otherwise the most
recent (order: current, shadow copies newest → oldest, earlier states, deleted, name only). The row
carries `versions` (further versions) and `differs` (how many of them differ from the current
state); when expanded, the versions appear individually with a comparison
`same`/`differs`/`no-current`/`unknown`. Comparison uses SHA-256 if both versions are hashed in the
case, otherwise size and modification time. Folders without a file present today are marked as
deleted.

**Shadow copies provide versions** (`fs::VersionDiff`): a file from a shadow copy if it does not
exist today or differs from the next more recent known state (size or modification time). Identical
versions in several shadow copies thus appear only once. Left out: deleted files within a shadow
copy, NTFS metadata files of the root (`$MFT` …), `System Volume Information/`. Applies to images
(Processing) as well as to the Imager.

**Imager.** The tree immediately shows the current state including deleted files from the MFT;
the server then reads a device's shadow copies in the background (`Browser::load_snapshots`,
progress in `snapshots` of the browse response), after which the tree reloads. Versions of a file:
`POST /api/launcher/image/versions`. **A checked folder or file takes all versions by default**
(without bare names and carved files); configurable via "With all versions" (`versions: false` in
the job, CLI `--only-current`). Individual versions can be selected via their unique path. If an
acquisition waits for shadow copies that are currently being read in the background, it does not
read them twice but waits.

**Containers.** Versions keep their unique path in AFF4-L and ZIP; in AFF4-L additionally
`flown6:state` and `flown6:originalPath`, in the file list (CSV) the columns `state` and
`original_path`. The Viewer stacks them again when displaying.

**Viewer.** `GET /api/files` stacks by default (`stack=0`: each version separately); rows carry
`orig` (displayed path), `state`, `versions`, `differs`, folders `deleted`. `path` remains the
unique path (content, case file). `GET /api/files/versions?path=<original path>` returns the
versions. Table: column "State", versions expandable by click; tree: folders without a current
file in italics.

**Copies at other paths** (same hash) are not pulled into the stack – the tree remains the file
system; for that there is the copies section of the records and `fileOnce`/`dedupe` in search.

**Canonical data layer:** unchanged. `is_deleted` of records (from `source_ref` `recovered:…`)
stays; the file view is not part of the canonical layer. No new schema.

## Consequences and limits

- More files from shadow copies in Processing (earlier versions of files that exist today).
- A change of the same size within the same second counts as identical without a hash.
- Collision names (`.mft-slack`) of some readers form their own paths, not a stack. (Duplicate
  deleted names: see the addendum of 2026-11-27.)
- Imager: the opened shadow copies stay in memory (as for images since ADR 0028).
- The quick preview (ADR 0061) does not load shadow copies later.

## Check

Rust tests: splitting and kinds (`versions.rs`), versions from `ntfs-vss1/2` (`fs_vss.rs`), stack,
selection with and without versions, background loading of a device's shadow copies (`browse.rs`),
stack and comparison via hash in the Viewer (`files.rs`), API with acquisition of both variants
(`tests/launcher.rs`). **Not** checked: real Windows shadow copies (test script
`tools/windows-live-test.ps1`, steps 2b–2d).

## Addendum 2026-11-26: duplicate paths in archives and containers

A path can occur more than once in a tar (a file appended again), a zip, an AFF4-L or AD1 image or
an iTunes backup (two rows mapping to the same device path). Before, only one copy was listed and
the others were dropped with a note. Now **every copy is kept**: the effective one stays at the path
(tar and zip: the last one, as when unpacking; AFF4-L, AD1, iTunes backup: the first one, as
before), every other copy goes to `[deleted]/copy-<n>/<path>` with state `copy-<n>` (`n` = its
occurrence in the container, 1 = first). State `copy-*` is of kind `earlier`, so the Imager, the
Viewer and the HTML export stack the copies as versions of the path with comparison by hash or
size and time. The run report keeps a note ("… further copies … kept under
[deleted]/copy-<n>/"). Records parsed from such a copy carry `recovered:file-copy-<n>:…` like those
from other earlier states.

**File systems** are different: two directory entries with the same name in one folder are damaged
or crafted structures, not earlier versions, so they are not moved under `[deleted]/`. The shared
file system index keeps the first one as before, but the number of dropped entries (with the first
path) is now reported as a note of that file system ("<fs>: N entries with a path that occurs more
than once … not listed"). Folder sources report the same when two host names normalise to one path.

## Addendum 2026-11-27: duplicate deleted names keep their path

Two deleted files of one file system can have the same path (a file deleted, created again and
deleted again; two journal entries of the same name). The readers used to tell them apart by a
suffix on the **name**: `twice.txt.81` (NTFS: MFT record), `report.txt.83-41` (NTFS journals:
record-sequence), `a.txt.<inode>` (ext2/3/4, APFS, F2FS, HFS+: inode or catalog ID),
`a.txt.<cluster>[.<k>]` (FAT, exFAT: start cluster, then a counter). Such a name never existed on
the volume, yet it appeared in the tree, the table, the records and the exports as a file name, and
the entry did not stack with the other versions of `twice.txt`.

From 2026-11-27 on the discriminator goes into the **state segment**:
`[deleted]/mft#81/twice.txt`, `[deleted]/usn#83-41/docs/report.txt`, `[deleted]/dirent#4711.2/a.txt`
(`flown6_image::Entry::deleted_in`, separator `#`, `flown6_image::STATE_DISC`). `split_state`
therefore yields the true original path and the entries stack as versions; the state of the entry
(`Entry.deleted`, `recovered:file-<state>:…`) stays the plain one (`mft`), and `state_kind`
ignores the discriminator. ReiserFS used to drop the name of such a file altogether (`<dirid>-<objid>`);
it keeps it now too (`[deleted]/unalloc#<dirid>-<objid>/<path>`).

**Case files of earlier runs** keep their paths and record keys (nothing is rewritten). The viewer
(`files.rs`, and the HTML export's `sqljs.ts`) shows such an entry stacked under the name without
the suffix (`.<digits>`, `.<digits>-<digits>`, `.<digits>.<digits>`) **only if** that path exists in
the same state of the same case file; a real name such as `v.2024` stays as it is. The unique path
(content, records, source panel) stays the stored one, and the unstacked view shows the stored
names. An image read by the current reader names such a file in the new encoding; the viewer finds
its row in an older case file through the old encoding (`versions::legacy_dup_path`).

A **re-run** of an older case writes the new paths, so the record keys of records from such files
change; the run moves their annotations once (ADR 0012 addendum 2026-11-27: matched by the
re-encoded path and the unchanged `source_ref`).

Tests: `versions.rs` (`duplicate_names_keep_their_path`), `fs_deleted_ntfs.rs`,
`fs_ntfs_journals.rs`, `fs_deleted_fat.rs`, viewer `files.rs` (`duplicate_deleted_names_stack`),
`web/scripts/adapter-check.ts`, engine `tests/key_moves.rs` (both re-encodings agree).
## Addendum 2026-11-27: large folders and sorting the file table (files-04)

- **Jump to any position:** the file table loads pages of 2,000 files where it is scrolled to (a
  sparse page cache like the records table, pages far from the view are dropped, requests for
  pages scrolled away are aborted) instead of appending page after page. The end of a folder with
  150,000 files is one request away, not 73.
- **Sorting a folder on request:** `/api/files?dir=…&sort=name|size|mtime|btime[.asc|.desc]`
  orders the files of that folder (by the displayed version; name case-insensitive; empty times
  last in both directions; ties by name). The order is computed in memory when asked for and
  kept for the last 8 folders, so paging through a sorted folder sorts once; there is no
  persistent index. Folders stay first; flat lists (all files below, search) keep the path
  order. The HTML export sorts the same way.

## Addendum 2026-12-26: real files and folders called `[deleted]`

`[deleted]/<state>/<path>` is FLOW's own tree. A real folder of that name on a source was taken for
it: its files counted as deleted, and `[deleted]/mft/x` even lost the first two folders of its path.

- **A real name `[deleted]` is written `[[deleted]]`**, `[[deleted]]` becomes `[[[deleted]]]` and so on
  (`versions::real_name`, `source_name`; reversible). This is done where names enter FLOW: file system
  readers, folders, archives, AD1, iTunes backups and the live view. `[deleted]` as a path segment
  therefore always means FLOW's tree. A note names the number of such files and the first path.
- **Containers of FLOW** say per file whether it was deleted (AFF4-L `flown6:deleted`, zip list column
  `deleted`). The readers use that, so containers from before this date open correctly, too, and still
  verify against their hash list and overall hash. New containers record the original name as for other
  escaped names (ADR 0061).
- **Existing cases** are not rewritten. Their paths open the file in the image, the viewer finds
  their row, and a new run moves the annotations to the new path (`notes/keymove.rs`).
- **Not resolvable:** a case from before shows such a file as deleted until it is processed again, as
  only the path is stored. Folders called `[deleted]` inside mail stores and OneNote are not covered.
