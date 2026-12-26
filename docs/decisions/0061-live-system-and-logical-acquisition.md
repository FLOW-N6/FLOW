# 0061 – Live system and logical acquisition: source as a tree, AFF4-L

Date: 2026-11-14 · Status: accepted · extends: 0021 (creating disk images), 0035 (software write
block), 0020 (FLOW sections)

## Context

FLOW acquires whole storage media (E01, AFF4, raw). It should also acquire, process and
view the disks, volumes and individual files **of the computer FLOW is running on**. This raised
the question of whether the split into programs (FLOW with Imager/Processor/Agent, FLOW Explore)
fits this.

On a running system, different things apply than for an attached exhibit:

- The source changes while it is read; a second pass yields different data.
- Windows locks registry hives, `NTUSER.DAT`, `$MFT`, `pagefile.sys`; they cannot be read via the
  file system API.
- With BitLocker/FileVault/LUKS the physical disk is encrypted; the mounted volume delivers
  plaintext.
- The system disk cannot be write-blocked; a target on it overwrites free space in which deleted
  data lies.

## Decision

### Programs stay separate

The running system is another **source**, not another activity. It goes into the existing
sections, not a new program. The FLOW Explore remains a pure case viewer without access to raw
sources (can be handed on, no administrator rights).

### Source as a tree

In the Imager (its own program and the "Create disk image" section in FLOW), the source is a tree:

```text
Volumes spanning several disks            ← RAID, LVM across several devices, spanned volumes, Fusion
  ◉ md0 (raid1) – consists of /dev/sda1, /dev/sdb1
      Files and folders …
Disks
  ◉ Samsung SSD …  /dev/nvme0n1           ← radio: whole disk (physical image)
    ◉ Partition 3  /dev/nvme0n1p3 → /     ← radio: whole volume
      ◉ cryptroot (unlocked)              ← volume on exactly this device (LUKS, LVM, APFS container)
      Files and folders …                 ← expand
        ☑ home/                           ← checkbox: logical acquisition
          ☐ tmp/
```

- A holder on **exactly one** device (LUKS, LVM LV on one PV, APFS container on one physical
  store) hangs under that device (`SourceInfo.children`). A holder on **several** devices is listed
  one level higher as a combined volume (`Storage.groups`, `members`).
- Radio = whole device or volume as an image (as before). Checkboxes = logical acquisition; several
  volumes plus additionally chosen folders or images ("Choose folder …", "Choose file or image …")
  can go into one container. A checked folder includes everything below it; deselecting part of it
  resolves it into its siblings (tri-state).
- Platforms: Linux via `/sys/block` (holders/slaves), `/proc/self/mountinfo`, udev database;
  Windows via `FindFirstVolumeW` and `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` (query handles without
  read access: sizes and models even without administrator), system disk via the Windows
  directory; macOS via `diskutil list -plist`/`diskutil info -plist` (APFS container with one
  physical store below it, Fusion as combined volume). AppleRAID and CoreStorage still appear
  without members.

### Browsing: raw, otherwise via the operating system

`flown6-acquire::browse`: A volume is read **raw** (sector-aligned, own file system readers from
`flown6-image`): including locked files, deleted ones under `[deleted]/`. If that is not possible
(no rights, unknown file system), it is read via the mount point; the UI says which path applies.
Images (E01, AFF4, AFF4-L, AD1, zip …) can be browsed the same way and logically acquired from.
The server keeps up to four opened volumes so that expanding responds immediately.

### Logical container: AFF4-L

Suitable formats for selected files:

| Format | open | metadata | read by tools | assessment |
|---|---|---|---|---|
| **AFF4-L** (AFF4 Logical, standard 1.1) | yes | path, times, hashes per file (RDF) | pyaff4, commercial suites | **chosen** |
| L01/Lx01 (EWF Logical) | no (reverse-engineered) | extensive | widespread | writing is costly, only reading makes sense |
| AD1 | no | extensive | commercial tools, FLOW reads it (ADR 0047) | do not write |
| ZIP + hash list | yes | weak (DOS time) | everywhere | conceivable as fallback |
| tar (pax) | yes | Unix times | everywhere | no hashes in the format |

AFF4-L: zip (Zip64), `version.txt` with `minor=1`, one **uncompressed** member per file (directly
readable, also with zip tools; name = percent-encoded path), `information.turtle` with, per
`aff4:FileImage`, `aff4:originalFileName`, `aff4:size`, `aff4:lastWritten`/`lastAccessed`/
`recordChanged`/`birthTime`, `aff4:hash` (MD5, SHA-1, SHA-256), plus `aff4:CaseDetails` and per
source an entry with device, file system, read mode and selection (namespace
`https://flow-n6.github.io/ns/flow#`, also `flown6:deleted`, `flown6:attributes`). Several sources each
get a prefix (`C/…`, `src/…`). Alongside: `<target>.files.csv` and the report.

- **Sparse files** (from 16 MiB, less than half allocated, e.g. VM disks): as `aff4:ImageStream`
  with snappy-compressed 32 KiB chunks instead of an uncompressed member. Gaps thus cost hardly any
  space; the full logical content is hashed.
- **Deleted files** (`[deleted]/…` with raw reading) are only included if the selection itself is
  in `[deleted]` – a checked folder does not silently include them.
- **ZIP as fallback** (`--format zip` or toggle in the UI): uncompressed zip with DOS modification
  time per file and the hash list as `$FLOW/files.csv` in the container. Readable by any tool; less
  metadata than AFF4-L.
- **Overall hash** = SHA-256 over the lines `path sha256` sorted by path (as for folders in
  Processing), recomputable from the hash list; the lines are sorted explicitly, since several parts
  or escaped names can leave the acquisition order unsorted.
- **Verification**: open the container with our own reader, re-hash every file.
- Working files only in the target folder (never in the system's temp folder, which may be on the
  source).
- The reader (`flown6-image`, `Aff4LogicalSource`) also reads third-party AFF4-L: zip segments and
  `aff4:ImageStream` per file, member names relative to the volume URN, unquoted numbers, names in
  pyaff4's `b'…'` form under Python 3. Processing handles AFF4-L like any image.

### Live system

- **Target never on the source:** `live::backing_disks` determines the physical disks of a path or
  device (Linux `/sys/dev/block` + slaves, Windows volume extents, macOS `statfs` + `diskutil`). If
  the target is on a disk that is being acquired raw → abort; for folders a note in the report.
- **Log:** For devices of this computer and folders, the report contains "Running system": computer,
  user, rights, operating system, system disk yes/no, mount points, shadow copy, program path, and
  – if the source was in use (system disk, mounted, folder, shadow copy) – that it could change
  during the acquisition; an attached disk that was not mounted is reported as such.
- **Shadow copy (Windows):** option "Read from a shadow copy (VSS)" for volumes with drive letters,
  for volume images and logical acquisitions. Created via `Win32_ShadowCopy.Create`
  (PowerShell/CIM), read via `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`, deleted afterwards.
- Software write block is greyed out for the system disk; in logical mode it does not apply.
- **Browsing a device reads only the current state** (`OpenOptions::skip_snapshots`,
  `fs::probe_current`): no shadow copies and no NTFS journals (`$UsnJrnl`, `$LogFile`, `$I30`
  slack) on opening. On a running system disk, reading all shadow copies took several minutes before
  the tree showed anything. Files marked as deleted in the MFT remain under
  `[deleted]/`. Image files still open completely.
- **Existing shadow copies** are read by the Imager in the background after opening; their versions
  then appear in the tree at their original location (ADR 0064). On opening, only the catalog
  (`flown6_image::fs::Snapshots`) is read.

### Quick preview

"Preview without acquisition" in the Imager processes a volume or the selection **directly**
(Processing with `preview` in the job, `flown6-acquire::preview::PreviewSource` via the same opened
volumes as browsing) to `<target>/<name>-vorschau/case.db`. The case has `image_kind`
`vorschau+…` and no image hash; the Viewer permanently shows "Preview: … not acquired and not
reproducible". Only in FLOW and FLOW Acquire (programs with Imager code).

### Further

- "Search again" also discards the opened volumes (disk changed).
- Report: read mode per source (`logical.sources`), `mode` `raw`/`host`/`mixed`.
- macOS: AppleRAID sets and CoreStorage volumes by the same rule (one device → below it, several →
  combined volume), from `diskutil appleRAID list` or `diskutil cs list`.
- Test scripts for real computers: `tools/windows-live-test.ps1` (administrator, target on another
  disk) and `tools/linux-live-test.sh` (root, loop devices with MD RAID, LVM across two devices,
  LUKS).
- Volatile data and memory: [ADR 0063](0063-volatile-data-and-memory.md).

## Addendum 2026-11-17: file names that are not valid UTF-8 or contain `\`

On Linux, names with a backslash or with bytes that are not valid UTF-8 were reported as "invalid
path" or "not found" and not acquired (the walk converted names lossily to `String`, and `\` was
rejected as a separator). Forensically every file must be acquired. Now:

- The host walk (`browse.rs`, `walk_host`) reads names as `OsString` and keeps the raw path
  (`FileMeta::raw_path`, `/`-separated bytes; Windows: WTF-8) when a name had to be escaped; the
  file is opened via that raw path (`Browser::open_meta`), never via the escaped string.
- The path in the view and the container stays UTF-8 with `/`. A name that is not valid UTF-8 or
  contains `\` is percent-escaped: invalid bytes `%XX`, `\` → `%5C`, `%` → `%25`; other names are
  unchanged, also with `%` (no change for normal names). The escaping is reversible
  (`unescape_name`). Paths read raw from a file system (ext4/HFS+) with `\` are escaped the same way.
  A selected or browsed path is resolved literally first, then percent-decoded per segment; on
  Unix a literal `\` in a selection is an ordinary name character.
- An escaped name that equals a literal name in the same folder (`a%5Cb.txt` next to `a\b.txt`)
  gets the suffix `~2` (`~3` …); both files are acquired.
- Recorded per file whose stored path is escaped or renamed: AFF4-L `flown6:nameEscaped true`,
  `flown6:originalNameBytes` (hex of the original relative path) and `flown6:originalName` (lossy
  text); CSV columns `escaped_from_hex`, `escaped_from` (appended, existing columns unchanged);
  report `logical.escaped`/`escapedTotal` with lines `<stored>  <- ORIGINAL NAME "<name>" (bytes hex
  …)`, a warning with the count, and a log line per file.
- Readers (flown6-image AFF4-L/zip, `flowN6 list/extract`) need no change: they see the escaped
  name in both formats (AFF4-L member `a%255Cb.txt`, `aff4:originalFileName` `a%5Cb.txt`; zip member
  `a%5Cb.txt`), so verification, Processing and the list hash agree. Restoring the raw name on
  extraction is left to the examiner via the recorded bytes.
- Test: `logical::tests::odd_host_names_are_acquired_escaped` (AFF4-L and zip, nested folder,
  collision, hashes, metadata, selection by escaped and literal name).

## Not implemented

- LVM snapshots on Linux as the counterpart to VSS.

## Check

- Rust tests: tree from sorted entries, mounted and raw (ext4/FAT fixtures), logical acquisition
  from a folder and from a raw FAT image with two sources, rejection of a target inside the acquired
  folder, percent encoding; macOS tree from sample plists; AFF4-L from pyaff4 0.34 (fixture
  `aff4/pyaff4_logical.aff4`).
- Cross-check with pyaff4: our container is recognised as `LogicalImageContainer`, all SHA-256
  match; a pyaff4 container (with ImageStream) is read by us and logically re-acquired.
- UI in a headless browser: folder and AFF4-L image added, folder checked, one file deselected,
  selection from both sources acquired, verification ok; Processing on the container.
- **Not** checked: Windows and macOS at runtime (cross-compile only), real RAID/LVM sets, VSS, raw
  reading of a mounted system volume (needs root/administrator). The VSS reader itself has only been
  checked against our own generator (ADR 0028).

## Addendum 2026-11-26: access times when reading via the operating system

Files of the running system (host mode) are opened so that the read does not change their
last-access time, where the system allows it: Linux with `O_NOATIME` (own files or root),
Windows with `FILE_WRITE_ATTRIBUTES` access plus `SetFileTime` with last-access
`0xFFFFFFFF/0xFFFFFFFF` on the handle (the documented way to stop operations on that handle from
updating it; no timestamp is written). Where that is not possible – Linux without permission,
Windows without attribute access (ACL, read-only medium) or a failing call, macOS (no per-file
switch; the mount options decide) – the file is still read and the report gets a warning per
source: "N file(s) read via the operating system without protection of the last-access time", with
the first reason. Raw reading of the file system is unaffected (it never opens files). The Windows
path is cross-compiled only, not run on a real system yet.

The report also always records the computer that made the acquisition (`host`: host name,
operating system with version, architecture, tool version), for every kind of source (ADR 0021
addendum 2026-11-26).


## Addendum 2026-11-26: re-verification, inode numbers, bare names

- `image verify` accepts logical containers (AFF4-L, zip): every file is re-hashed and compared with
  the hash list (`<name>.files.csv`, for zip otherwise `$FLOW/files.csv` inside), the overall hash
  with the report or `--sha256` (`logical::verify_logical_container`). Before, it failed with "no
  block image".
- AFF4-L records per file the inode / MFT record number of the source file system
  (`flown6:inode`) and a recorded size that differs from the content (`flown6:recordedSize`); the
  reader returns them as the entry's inode and recorded size, so a re-run keeps the provenance.
- Deleted entries with a name only (no content) are not acquired with a folder (as before), but
  each is listed under "Not acquired" ("deleted, name only without content, recorded size N bytes
  (not acquired)") instead of being left out without a word. Selected individually they are
  acquired as before.

## Addendum 2026-11-27: verifying an existing image or logical acquisition (IMG-5)

A logical acquisition could not be checked again after copying or transport. Now:

- `flowN6 image verify` takes AFF4-L and ZIP containers too: every file is re-hashed and compared
  with the hash list (`<name>.files.csv` next to the container, `$FLOW/files.csv` inside a ZIP),
  for AFF4-L also with the hashes stored per file in the container (`aff4:hash`, every algorithm
  present) – so a container whose `.files.csv` stayed behind can still be checked file by file –
  and the overall hash with the acquisition report. Missing, extra (not listed), differing and
  unreadable files are named; any of them fails (exit 2).
- **FLOW Acquire: "Verify an existing image"** runs the same check (`flown6_acquire::reverify`,
  shared with the CLI; block images through `verify_image` with report, stored and given
  hashes, damage fails) as a job of the acquisition list: `POST /api/launcher/image/verify
  {image, report?}`, progress, log and cancel like an acquisition, the result (`verify`) in the
  job status. In network mode it needs the role Imager and paths inside the shares.

## Addendum 2026-12-26: alternate data streams and empty folders of live folders

Reading via the operating system left out alternate data streams and empty folders; the report only
said so. Now they are acquired.

- **Streams (Windows).** Every file and folder is asked for its named streams
  (`GetFileInformationByHandleEx`, `FileStreamInfo`, handle with attribute access only). Each is
  acquired like a file as `<path>:<stream>`, the form raw NTFS reading already uses, with size, hashes
  and the times of its file. `Zone.Identifier` is a stream like any other. AFF4-L records the name as
  `flown6:stream`, the CSV list in the new last column `stream`; the readers return it as
  `Entry.stream`. A selected file takes its streams along; one stream can be selected as
  `<path>:<stream>`. A stream that cannot be listed or read is reported under "Not acquired".
  File systems without streams have none.
- **Empty folders (all systems).** AFF4-L: an `aff4:Folder` object with name, times and attributes (the
  class pyaff4 uses); zip: an ordinary directory entry. In the hash list and the overall hash an empty
  folder is the line `<path>/` with the SHA-256 of zero bytes, so a missing one is found by
  verification. A folder with anything in it is not listed, even if its content could not be acquired
  (that is reported). FLOW returns them through `ImageSource::empty_folders`, not as files; browsing
  shows them, a case lists only files and gets a note.
- **Containers from before** open and verify unchanged. Earlier versions of FLOW open new containers,
  but report an empty folder as missing when verifying, and do not open an AFF4-L container that holds
  nothing but empty folders.
- **Other tools** (checked on Windows): `tar`, 7-Zip and Python unpack all files and streams of both
  containers; a stream becomes `<file>_<stream>` (zip) or `<file>%3A<stream>` (AFF4-L). Empty folders
  are created from the zip; in AFF4-L they exist only in `information.turtle`. `Expand-Archive` of
  PowerShell 5.1 refuses names with `:` in the zip container and unpacks the rest; this already
  applied to zip containers from raw NTFS reading. AFF4-L is not affected. Not checked with pyaff4.
- **Still missing** when reading via the operating system: extended attributes, and the times and
  attributes of folders that are not empty.

Tests: `logical::tests::alternate_data_streams_are_acquired` (NTFS folder), `empty_folders_are_acquired`,
`ads::tests`.
