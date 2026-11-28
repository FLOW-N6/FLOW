# 0037 – Hidden data, wrong file extensions, platform for data volumes

Date: 2026-11-11 · Status: accepted · extends: 0018 (Deleted items in the viewer), 0026 (more
file systems), 0028 (deleted files and carving)

## Context

On an NTFS data volume with deliberately hidden data, four gaps showed up:

1. **Platform:** A volume without an operating system (USB stick, data partition) resulted in
   "Detected: nothing". For the file system descriptions (`<platform>/filesystem/*`, glob `**/*`) the
   first group in the catalog then ran, i.e. Android/iOS instead of Windows.
2. **Wrong extension:** A ZIP archive with the extension `.jpg` appeared only as "binary", nowhere as
   suspicious.
3. **MFT slack:** Text behind the end of the attributes of an allocated MFT record (remainder of a
   formerly resident data stream) was not evaluated.
4. **Attributes:** "Hidden" and "System" did not end up in the case; alternate data streams (ADS)
   were only recognisable by the `:` in the path.

Scope (2026-11-11): implement all four; files with a wrong extension in a **category of
their own**.

## Decision

### 1. Platform from the file system

If `detect_systems` finds no operating system, the platform of the file systems in the format chain
applies (`ImageSource::kind`, last link): NTFS, FAT, exFAT → `windows`; HFS, HFS+, APFS → `macos`;
ext2/3/4, XFS, btrfs, F2FS, EROFS, SquashFS, JFS, ReiserFS, UFS, YAFFS2 → `linux`
(`flown6_engine::systems::fallback_platforms`). The run reports "no operating system, by file system
windows". As soon as a system is detected, only the detection applies, as before.

### 2. Wrong file extension (category `extension_mismatch`)

`flown6_case::signature` knows unambiguous signatures at the start of a file (JPEG, PNG, GIF, WebP,
TIFF and RAW formats, ISO-BMFF, PDF, ZIP and all ZIP containers, 7z, RAR, gzip, bzip2, xz, OLE2, RTF,
PE, Ogg, ID3, WAVE, AVI, Matroska, FLAC, EVTX, LNK, PST, PSD) with the usual extensions. A file is
misnamed if

- the content carries a known signature but the extension is not one of its extensions, or
- the extension strictly requires a signature (`.jpg`, `.png`, `.pdf`, `.docx`, `.zip`, `.exe`,
  `.dll` …) and the content carries none or a different one.

No verdict: without an extension, for neutral extensions (`.bin`, `.dat`, `.tmp`, `.cache`, `.bak` …),
purely numeric extensions (`.1`, `.001`), empty files. Not checked are formats that apps store under
arbitrary extensions (SQLite, binary plist, registry hive), and weak signatures (MP3 frame sync,
`BM`); otherwise the category would drown in noise.

New pseudo kind `types: [extension_mismatch]` in the `file` extractor, new fields `detected_type`,
`detected_mime`, `claimed_type`, `expected_extensions`, `extension_mismatch`. Descriptions
`<platform>/filesystem/extension_mismatch`, category `extension_mismatch` ("Wrong file extension"),
group "Technical" (canonical `technical`).

### 3. MFT slack

During the MFT pass the NTFS reader checks every **allocated** record: if the area behind the used
length (offset 0x18, after the fixups) contains a readable string of at least 12 characters (ASCII
or UTF-16LE), it appears as the file `[deleted]/mft-slack/<path>.mft-slack` (state `mft-slack`,
content = the slack bytes). Shorter remainders (folder names, `$I30`) are in almost every record and
are not a finding. Free records continue to go through `mft` (ADR 0028). Not in views on shadow
copies. In the viewer the state is called "MFT record slack".

### 4. Attributes and ADS (category `hidden_data`)

`Entry` gets `attributes` (Windows `FILE_ATTRIBUTE_*`, from NTFS `$STANDARD_INFORMATION` or the
FAT/exFAT entry) and `stream` (name of the ADS). The `file` extractor yields `attributes`
(readable, e.g. `hidden, system, archive`), `hidden`, `system`, `stream`, `hidden_reason` and, for
MFT slack, `strings` (readable strings, searchable).

Pseudo kind `types: [hidden_data]`, descriptions `<platform>/filesystem/hidden_data`, category
`hidden_data` ("Hidden data"). `hidden_reason`:

| Value | Meaning |
|---|---|
| `mft_slack` | slack of an MFT record with text |
| `alternate_data_stream` | named data stream, also on folders |
| `hidden_attribute` | attribute "hidden" (NTFS, FAT, exFAT) |
| `dot_name` | name starting with a dot, only on file systems without Windows attributes |

The NTFS metadata files (`$MFT`, `$Secure:$SDS`, `$Extend/…`) do not count: hidden and system, but
file system management. For `dot_name` only the name itself counts, not every file under `.git/`.

### Tightened on a real Windows 10 system

The first run on a Windows 10 image produced thousands of "wrong extensions" and MFT slack
findings, almost all of it noise. Therefore:

- **MFT slack:** Not counted as text: UTF-16 sequences preceded by a `$FILE_NAME` header (length byte
  and namespace 0–3, also in remnants of index entries), ASCII sequences with an EA length byte three
  bytes before them (`$KERNEL.PURGE.…`), sequences without spaces/line breaks and those shaped like a
  file name (extension up to 16 characters). Result: a handful instead of thousands, among them real remnants of
  resident files.
- **Wrong extension:** no verdict for reparse points (WOF compression/CompactOS, cloud placeholders:
  the main stream reads as zeros), for deltas and compressed manifests of the component store
  (`PA30`/`PA19`, also after a 4-byte checksum; `DC?\x01`); backup names `file.dll_0d29dca9` count as
  `.dll`; PE also for `.so`, `.vdm`, `.rs`. Result: about 6 % of the previous hits remain, all genuine, mostly
  harmless mismatches (PNG as `.jpg`, prefix before gzip).
- **Hidden data:** `WofCompressedData` streams are compression internals (about 4 % of the previous hits remain).
- **Gap:** FLOW read WOF-compressed files as zeros (hash, preview, content wrong) – closed with
  ADR 0038; since then the extension check only skips reparse points without content.

## Consequences

- On Windows system images `hidden_data` is large (Zone.Identifier streams, `desktop.ini`, hidden
  system files). Filter via `hidden_reason`, `system` and `stream`.
- On Android/iOS `dot_name` produces many hits (`.nomedia`, container metadata).
- Deleted files with partially overwritten content may appear as misnamed.
- Signatures are read only from the first 512 bytes; for PE with `e_lfanew` beyond that, a plausible
  pointer suffices.
- Compatible with the canonical data layer: both categories are in `technical`.

## Checked

- Unit tests: signatures and matching, reasons, strings, selection, fallback platform.
- Real NTFS data volume (E01): fallback to `windows`; a ZIP named `.jpg` in an ADS appears under
  "Wrong file extension"; three ADS (two on folders), the MFT slack with text and the hidden
  `desktop.ini` appear under "Hidden data". Cross-checked with The Sleuth Kit.
- Not checked: FAT/exFAT attributes on real disks, large Windows system images (volume and run
  time), display in the viewer.
