# 0021 – Creating disk images (E01, AFF4, raw) with automatic repair and pipeline

Date: 2026-11-08 · Status: accepted · extends: 0002 (libraries), 0009/0014/0020 (programs) ·
extended by: 0023 (encrypted disks, decrypted images)

## Context

Until now FLOW only read finished images. For the workflow from exhibit to case, the acquisition
itself was missing: acquiring a disk as E01, AFF4 or raw, with hashes and verification, even when the
disk is damaged, and then chaining Processing and FLOW Identify directly afterwards. Like the rest of
FLOW, everything must also work via the CLI.

## Decision

**New crate `flown6-acquire`**, pure Rust like the readers (ADR 0002), no FFI library:

- **Sources:** disks (`/dev/sdX`, `\\.\PhysicalDriveN`), partitions, files and existing images
  (E01, AFF4, VMDK, … via `flown6-image`, i.e. also conversion). Opened read-only. Device list with
  model, serial number, bus, size, sector sizes, write protection (OS), system disk and access
  (Linux `/sys/block`, Windows `DeviceIoControl`). Under WSL a notice that Windows disks are not
  visible there.
- **Writers:**
  - **E01** (EWF1 with `header2`): `header2`/`header` with case data, `volume`/`data`,
    `sectors`/`table`/`table2`, `error2` (unreadable sectors), `digest` (MD5 + SHA-1), `hash`, `done`.
    Segments E01…E99, EAA… (default 1.5 GiB; selectable up to 64 GiB or without segmentation). Tables
    use the base offset (EWF-E01 from format version 6); their 31-bit entries are relative to the
    `sectors` section, which makes segments over 2 GiB possible. Chunks of 32 KiB, zlib-compressed in
    parallel (none/fast/best).
  - **AFF4** (standard v1.0): Zip64 volume with `aff4:ImageStream` (bevies + index), `aff4:Map`
    (unreadable ranges → `aff4:Zero`, see addendum 2026-11-26), `information.turtle` with hashes, disk and
    case data. Compression snappy (default), lz4, deflate or none.
  - **raw**, as one file or in segments `.001`, `.002`, ….
- **Hashes:** SHA-256 always, MD5 and SHA-1 optional, computed during acquisition (in parallel).
- **Verification** (on by default): re-read the finished image completely with the readers from
  `flown6-image` and compare the hashes. Optionally re-read the source. Media that are not a multiple
  of the sector size are padded with zeros for E01 (noted in the report; hashes over the medium).
- **Repair, chosen automatically (`auto`):**
  0. normal in 1 MiB blocks;
  1. *sector-wise*: a faulty block is retried after reopening, then read in 64 KiB pieces and
     sector by sector, each sector several times (default 3 retries); devices that disappear are
     reopened for up to about 60 s;
  2. *rescue*: if errors accumulate (more than 8 faulty among the last 64 blocks, an error zone
     of 128 sectors or more, 1024 or more unreadable sectors) or the device becomes very slow, `auto`
     switches to the GNU ddrescue method: copy forwards with growing skip size over error zones,
     then backwards, then without skips; trim the edges of faulty blocks; scrape the rest sector by
     sector; retry unreadable sectors in passes of alternating direction. Reading bypasses the
     page cache (Linux `O_DIRECT`). The state is kept in a map file in ddrescue format
     (resumable with `--resume`, readable with `ddrescueview`). E01 and AFF4 are produced via a
     raw intermediate image that is converted at the end and (by default) deleted;
  3. *intensive*: if more than 4096 sectors remain unreadable after the rescue, more retries
     automatically; as a mode additionally smaller blocks and finer skipping.

  Also selectable are `off` (first error aborts), `sector`, `rescue`, `intensive`. Unreadable sectors
  are filled with zeros and noted in the image (E01 `error2`, AFF4 map) and in the report.
- **Report:** `<name>.acquire.json` and `<name>.acquire.txt` next to the image (source with device data,
  target, hashes, verification, read errors, stage changes with reason, unreadable ranges, case data,
  duration, pipeline). Run status for FLOW as a status file (`program: image`, ADR 0014).

**CLI `flowN6 image`:** `devices`, `create <source> -o <target> [--format e01|aff4|raw] [--compression …]
[--hash md5,sha1] [--segment-size …] [--repair …] [--retries n] [--no-verify] [--verify-source] [--resume]
[--keep-rescue-image] [--strict] [--case-number … --evidence-number … --examiner … --description … --notes …]
[--then-run <case folder> [--catalog …] [--platform …]] [--then-agent]`, `verify <image> [--report …]
[--md5/--sha1/--sha256 …]`. Exit codes per the CLI contract: verification mismatch or `--strict` with
unreadable sectors = 2, abort = 3.

**Pipeline:** `--then-run` invokes the same command as `flowN6 run` on the new image, `--then-agent`
the same as `flowN6 contribute` (FLOW Identify finds data sources the catalog does not read yet:
completeness check). In the UI the server starts Processing itself (platforms after
detection); FLOW Identify needs a model and key and is opened pre-filled with the image.

**Programs:** "Create disk image" is a program of its own (`flow-acquire`, feature `imager`,
`flowN6 view --app imager`) and the first of four areas in FLOW (feature `flow` pulls in
`imager`). On Windows, access to disks requires administrator rights; the UI offers
"Restart as administrator" (`ShellExecuteW` with `runas`).

## Verified

- Every format byte for byte against the readers from `flown6-image`, E01 additionally with `ewfverify`
  and `ewfinfo` (libewf): hashes, case data including umlauts, segments, `error2`.
- Repair with a simulated source: single and temporarily faulty sectors (stage 1),
  a 300-sector zone (switch to rescue, E01/AFF4 via intermediate image), abort and resume.
- Pipeline: GPT test disk → E01 → Processing → case.

## Consequences

- New dependencies of `flown6-acquire`: `libc` (Unix, `statvfs`, `O_DIRECT`) and `windows-sys`
  (Windows, disk queries) – both MIT OR Apache-2.0; otherwise only crates that `flown6-image` already
  uses (`zip`, `flate2`, `snap`, `lz4_flex`, `sha1`, `sha2`, `md-5`). `flown6-view` uses `windows-sys`
  for the restart as administrator.
- Ex01 (EWF2), AFF4-L and logical acquisitions (L01) are not written.
- The source is never written to; a hardware write blocker is still recommended (notice if the
  OS reports no write protection). Optional software write block: ADR 0035. A running system does not
  yield a self-consistent image (notice for system disks).
- Aborting with Ctrl+C in the CLI ends the process; a rescue can be resumed via the map,
  a normal acquisition starts from the beginning (since 2026-11-17 resumable from checkpoints, see addendum).

## Addendum 2026-11-17: periodic checkpoints (resume after a crash)

Before, a resume state (`<name>.resume.json`, ADR 0065) existed only after a handled error
(target full, disk gone); after SIGKILL or a power failure an E01/AFF4/raw acquisition had to start
over. Now the normal pass writes a checkpoint every 30 s or 4 GiB, whichever comes first
(`FLOWN6_CHECKPOINT_SECS`, `0` = off): the writer makes its last saved state durable (fsync of the
open segment/file; E01 state = last closed group or new segment, AFF4 = last closed bevy, raw = all
written bytes), then the state is written as temp file + fsync + atomic rename + directory fsync –
E01/AFF4 as `<name>.resume.json`, raw (one file) as map `<name>.map`. So the checkpoint never
claims more than is on disk. `--resume` uses the existing paths: E01/AFF4 validate segments/zip
entries against the state, read the saved chunks back (re-hash; hash state is not serialized),
remove later segments and truncate data written after the checkpoint; raw continues as a rescue
from the map and hashes the whole image afterwards. The checkpoint is removed on success, on
cancel and when the partial image is discarded. Cost: one fsync per interval (not measurable on
1 GiB runs); at most the data since the last checkpoint (≤ 64 MiB group/bevy + interval) is read
again. Tested by `tests/crash_resume.rs` (child process killed with SIGKILL after a checkpoint,
torn data appended, resume; E01 also with `ewfverify`).

## Addendum 2026-11-25: evidence integrity

- **Verification also checks the hashes stored in the container** (E01 `digest`/`hash`, AFF4
  `aff4:hash`) against the acquisition hashes, and the size of the image against the media size.
  `flowN6 image verify` compares the content with the report/given values *and separately* with
  the hashes stored in the image (before, stored hashes only filled in missing values, so a report
  and an image that disagree went unnoticed).
- **Resuming checks the disk's identity:** the resume state records the serial number of the
  source; resuming with a disk of the same size but another serial number is refused (before only
  the size was compared). A resumed acquisition notes in the report which bytes come from the
  partial image of the earlier run (re-hashed from the partial image, not re-read from the source).
- **E01 `error2` limits:** entries are 32-bit (first sector, count). Long ranges are split into
  several entries; unreadable sectors from sector 2^32 on (beyond 2 TiB with 512-byte sectors)
  cannot be listed there and are named in a report note (they are in the report, error log and map).

## Addendum 2026-11-26: forensic follow-ups

- **AFF4 unreadable ranges map to `aff4:Zero`.** The AFF4 Standard v1.0 (section 4.4) defines
  `aff4:UnreadableData` and `aff4:UnknownData` as Repeated String Streams: a reader returns the
  ASCII strings `UNREADABLEDATA` / `UNKNOWN`, repeated in 1 MiB tiles (cut off at the end of each
  tile); the reference implementation (pyaff4) does the same, and `aff4:hash` is the linear hash of
  what the map yields. FLOW mapped unreadable sectors to `aff4:UnreadableData` but hashed them as
  zeros, so any standard reader computed a different hash than the one stored. Decision: the writer
  maps unreadable ranges to `aff4:Zero` – the stored hash, the acquisition hash in the report and
  the hashes of an E01/raw image of the same source stay identical (zeros, as `error2` in E01).
  The ranges remain recognisable in the image itself (map entries with target `aff4:Zero`,
  `aff4:acquisitionCompletionState aff4:PartialRecovery`) and are listed in the report, the error
  log and the `.map` file. The **reader** now follows the standard: `aff4:UnreadableData` and
  `aff4:UnknownData` read as the repeated strings, with a note giving the number of bytes so marked.
  Exception: volumes written by FLOW (`aff4:tool "FLOW …"`) before this change read
  `aff4:UnreadableData` as zeros, so their stored hash still verifies.
- **Ctrl+C during the verification** (`verify`, `verify-source`) no longer ends as a plain success:
  the image is complete (state `done`), `verification.cancelled` is `true`, the pipeline steps are
  skipped, `flowN6 image create` ends with exit 5 and FLOW Acquire shows "Image created –
  verification cancelled".
- **Host and operating system are always recorded** in the report (`host`: host name, OS and
  version, tool version), also for file and image sources (before only for disks).
- **LUKS2 re-encryption in progress** (more than one `crypt` segment): the image reader decrypts
  with the first segment only, as before, but now says so in a warning (data in the other
  segments may read wrong).

## Addendum 2026-11-26 (2): review of the acquisition in use

Findings from running the Imager (CLI and FLOW Acquire) against damaged, colliding and interrupted
targets; each changes what happens, so it is recorded here.

- **Nothing of another image is ever overwritten.** All formats of one base name share the report
  and working files (`A1.E01` and `A1.aff4` both write `A1.acquire.json`). A start is now refused
  (exit 1, before the source is read) while the image, a later segment (`.E02…`, `.002…`; only the
  segments the image can have) or any file next to it exists: `.acquire.json`, `.acquire.txt`,
  `.errors.jsonl`, `.map`, `.rescue.map`, `.rescue.raw`, `.resume.json`, `.files.csv`. `--resume`
  continues only its own files of the same format (a report of another format is refused). Before,
  an AFF4 written after an E01 of the same name replaced its report and `image verify` of the
  intact E01 failed. FLOW Acquire checks the name while it is typed
  (`POST /api/launcher/image/check-target`), shows which file exists and moves an untouched
  suggested name on to the first free one (`-2`, `-3`, …); the start API refuses a taken name
  before a job exists. Resuming an E01 removes later segments only if they are EWF segments with
  that number; a foreign file under such a name stops the resume instead of being deleted.
- **Raw names:** an unsegmented raw image keeps only a raw extension (`.raw`, `.dd`, `.img`,
  `.bin`); another format's extension is replaced (`A1.E01` → `A1.raw`) and a dotted name gets
  `.raw` (`Case.2026.0815` → `Case.2026.0815.raw`; before the raw file had no extension).
- **The report exists from the start.** It is written (atomically: temp file + rename) with state
  `running` once the source is open – a report that cannot be written stops the acquisition
  before anything is read – and again with the acquisition hashes and state `verifying` before
  the verification; only then is the resume state given up. A process killed during the
  (possibly hours long) verification leaves the hashes, source, case data and host next to the
  image, and `image verify` can check it. A final report that cannot be written is an error
  (exit 1, no `Report:` line, `reportFile` absent, FLOW Acquire shows the warning) – the image stays.
- **Converting an image checks the source's own hashes.** For an E01/AFF4 source (read as it
  is, not a decrypted view) the data read is compared with the hashes stored in it; a mismatch
  (damaged or altered source) fails the verification (`verification.sourceStored: false`, exit 2)
  instead of producing a "verified" copy of corrupt data. Bytes a damaged source only delivered as
  zeros (`repair.damagedBytes`) count for `--strict` like unreadable sectors.
- **Effective settings in the report:** `target.compression` is what is written (AFF4 `fast` →
  `snappy`, `best` → `deflate`); compressions a format does not have are refused (E01 only
  none/fast/best, raw only none). An E01 segment size below the 16 MiB minimum is recorded as
  written, with a note.
- **Absolute paths:** source, target files and the AFF4 device name are recorded as absolute
  paths; the start API refuses relative paths.
- **Earlier runs survive a resume:** the report of the interrupted run (start, end, state, error,
  host, examiner) is kept in `previousRuns` of the resumed report.
- **Logical acquisition:** a selected path that does not exist is listed under "Not acquired"
  (`not found on the source`) with a warning; a selection of only such paths names them in the
  error. Turtle escapes (`\n`, `\t`, `\uXXXX`, …) in AFF4 literals are decoded when reading, so a
  file named with a newline verifies and lists with its real name; control characters are shown
  escaped in the text report. The Turtle parser no longer holds all tokens at once and shares
  predicate strings, which halves the memory for reading large AFF4-L containers (100 000 files:
  ~710 → ~345 MB).
- **`image verify`** trims expected hashes, accepts upper case and refuses values that are not
  hex of the right length (exit 1) instead of reporting a mismatch.

## Addendum 2026-12-26: hidden disk areas

FLOW takes the size of a disk from the operating system. A Host Protected Area (HPA) or a Device
Configuration Overlay (DCO) makes a disk report less than it holds; FLOW neither detects nor
unlocks such areas. The report of a whole physical disk (not of a partition, file, image, folder,
logical acquisition, nor of loop, device-mapper or RAID devices) says so in its notes: the size is the one
the operating system reports, HPA and DCO were not checked. Where that matters, check the disk with
a tool or write blocker that reads HPA/DCO before the acquisition.
