# 0047 – Reading AD1 (logical image)

Date: 2026-11-12 · Status: accepted · extends: 0021 (imager formats), 0044

## Context

**AD1** is a proprietary logical image format of a commercial acquisition tool. FLOW did not
know AD1 and tried to read such a file as a raw image ("no file system found"). AD1 is common in
practice (logical acquisitions, partial acquisitions of folders, deliveries from other agencies),
so FLOW needs a reader for it.

The vendor never published the format. There are open-source readers based on
reverse engineering, among them dissect.evidence (Fox-IT, AGPL-3.0).

## Decision

A reader of our own, `crates/flown6-image/src/container/ad1.rs`, that opens an AD1 as a file-based
source (`ImageSource`, kind `ad1`) – like a directory or archive, not as a block device.

### Format (AD1 v3/v4)

- Every segment (`.ad1`, `.ad2`, …) starts with a 512-byte header `ADSEGMENTEDFILE`
  (segment number, segment count, offset of the logical header); all offsets in the image are counted
  globally over the payload of all segments (file offset = 512 + global offset within the segment).
- Logical header `ADLOGICALIMAGE`: version, chunk size (64 KiB), offset of the first entry.
- Entries: `next`, `child`, `meta`, `zlib_meta`, `size`, `type` (file, deleted, directory), name.
- Metadata as linked records (`next, category, type, len, data`): times
  (`YYYYMMDDThhmmss[.ffffff]`, UTC), DOS attributes, MFT number, MD5/SHA-1 of the acquisition, among others.
- Content: chunk table, every chunk its own zlib stream; the last one reaches up to the
  entry's metadata.

### Mapping onto FLOW

- A volume entry (`E:\:OS [NTFS]`) and its `[root]` are transparent: as with a storage medium, the
  paths start with `Windows/…`, `Users/…`, so that all Windows descriptions apply. With
  several sources in the image, the drive letter or name is prepended as a prefix.
- Children of a file are its named NTFS data streams (`datei:Zone.Identifier`,
  `$UsnJrnl:$J`); internal NTFS attributes (`$I30`, `$TXF_DATA` …) do not appear, so that they are not
  counted as hidden data (ADR 0037).
- Times: created/modified/accessed from the AD1 metadata, "modified (MFT)" if present.
  Attributes (hidden, system, read-only, archive) and MFT number as with NTFS.
- Deleted entries (type 2) are placed under `[deleted]/ad1/…`.
- Images within the image (e.g. a WSL `ext4.vhdx`) are opened as with other sources (ADR 0038).
- `Ad1Source::acquisition_md5` returns the MD5 stored in the image during acquisition.
- Encrypted AD1 (`ADCRYPT`) are recognised and rejected with a clear message.

### Origin and licence

The structure was first worked out by ourselves on a real AD1v4 (segment and logical header,
metadata records, location of the data) and then cross-checked against dissect.evidence as a **format
reference** (linking of entries, global offsets, zlib chunks). The code is an independent
implementation; no code was taken from dissect. A file format as such is not
protected; moreover dissect.evidence is, like FLOW, under AGPL-3.0, so even derived code
would cause no licence conflict (unlike AFFLIB, ADR 0002).

## Consequences

- AD1 images go through the normal pipeline; `flowN6 run/list/detect` and FLOW Process
  accept `.ad1`.
- No carving and no deleted files from unallocated space: a logical image only contains
  what the acquisition tool acquired.
- Reading the tree needs a few small reads per entry (block cache 16 KiB); on
  a slow network drive, opening large AD1 takes minutes.

## Checked

- Unit tests with a synthetic AD1v4 (volume/`[root]`/folder, content across two chunks, seek,
  data stream `Zone.Identifier`, internal attribute, times, attributes, MFT number), time parser,
  segment names, encrypted AD1.
- A real AD1v4 image: every 25th file read and checked against the MD5 stored in the image – no
  deviation. Paths, Zone.Identifier streams and images within the image (`.vhd`, `.vhdx`) appear
  as expected.
- Not checked: AD1 v3 and multi-part segments on real data, deleted entries (type 2) on
  real data, encrypted AD1 (not supported).
