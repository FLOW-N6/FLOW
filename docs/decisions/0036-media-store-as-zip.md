# 0036 – Media store as an uncompressed ZIP

Date: 2026-11-11 · Status: accepted · extends: 0032 (Portable case), 0033 (Case with exhibits),
0013 (Viewer performance)

## Context

The media store is a folder `case.media/<aa>/<sha256>`, one file per medium. A case easily has
hundreds of thousands to millions of media. Copying, moving and checking files, however, costs per
file: Explorer, virus scanners, SMB shares, USB disks and NTFS are many times slower with many small
files than with one large one. This matters especially when handing over (ADR 0032).

Question (2026-11-11): can media live in an uncompressed ZIP instead of a folder, so that the case
can be moved easily without the viewer getting slower?

## Decision

### Format

```text
case.media.zip   ZIP, all entries method 0 ("stored"), names <aa>/<sha256>, ZIP64 when needed
case.media.idx   index: SHA-256 → offset of the local header and size, sorted by SHA-256
```

- **Uncompressed:** The bytes of a medium are contiguous in the ZIP. Reading means: offset of the
  entry plus the requested range, as with a separate file. Compressing gains hardly anything for
  pictures and videos anyway.
- **Own writer** (`flown6_case::media_zip`) instead of the `zip` crate: it writes in one pass,
  without seeking back. That way the SHA-256 and size of the ZIP for `SHA256SUMS.txt` are known
  without reading the file again. CRC-32 and the SHA-256 check must be known before the data: media
  up to 64 MB are read once and written from the buffer, larger ones twice.
- No data descriptor (bit 3), fixed time 1980-01-01, ZIP64 fields only when needed (entry ≥ 4 GB,
  offset ≥ 4 GB, more than 65 535 entries). Checked with `unzip -t`, `7z t` and Python `zipfile`,
  also with 70 000 entries and one entry above 4 GB.
- **Index** (little endian): `FLOWMIDX` · version 1 · reserved · count · size of the ZIP, then per
  medium 32 bytes SHA-256, header offset (u64) and size (u64). 48 bytes per medium, 48 MB for a
  million media.

### Reading in the viewer

- The viewer does not load the index. It binary-searches directly in the file: about 20 reads of
  48 bytes each for a million media, without a shared file position (`pread`), so parallel access is
  possible. Opening the case does not get slower because of this.
- Every access checks the local header at the offset: signature, method "stored", name =
  `<aa>/<sha256>`. A wrong index therefore never returns foreign bytes.
- If the index is missing or names a different ZIP size (e.g. repacked by hand), the viewer reads the
  ZIP's central directory once (fallback, a few seconds with millions of entries). Only uncompressed,
  unencrypted entries `<aa>/<sha256>` count, also inside a subfolder.
- HTTP range (seeking in videos), file view, similarity index and HTML export read through the same
  location (`MediaLoc`: file, offset, length). Gallery and lists are not affected: thumbnails live in
  the case file.
- **Folder takes precedence over ZIP:** If both exist, the viewer looks in the folder first. That way
  media can be added to a packed case with `flowN6 extract` without rewriting the ZIP.
- The data layer (canonical-data-layer.md) does not change. `store_path` in the JSONL export
  (`<aa>/<sha256>`) is at the same time the name of the entry in the ZIP.

### Writing

- **Handing over (ADR 0032):** The default is the ZIP ("Media as a single ZIP file (uncompressed)" in
  FLOW, `--media-folder` for the folder in `flowN6 portable`, `mediaZip` in the API). Media from the
  media store go straight into the ZIP. Media from the image go through a temporary folder and are
  deleted right after being added. `SHA256SUMS.txt` lists ZIP and index, not every medium.
- The source may itself be a ZIP: a handed-over case can be handed over again, as ZIP or as folder.
- **Processing "portable only":** After the run, every media store folder is packed
  (`media_zip::pack_dir`). Every file is re-hashed and deleted right afterwards; so space is needed
  only once plus one file. If packing fails, the writer writes the already packed media back into the
  folder and deletes the half-finished ZIP.
- **The working case stays a folder:** `flowN6 run`/`extract` keep writing incrementally with an
  atomic rename per file. A ZIP would have to be finalised again for every addition.

## Consequences

- A package with millions of media consists of a few large files and can be copied and checked
  correspondingly fast.
- Any ZIP program can extract the media (README.txt explains this); the names are the SHA-256.
- **FAT32:** at most 4 GB per file. A larger media ZIP cannot be written there. The message names the
  reason and the way out (exFAT/NTFS or media as a folder); FLOW points this out next to the checkbox.
  Multi-part ZIPs were not built.
- Large media (> 64 MB) are read twice when packing.
- An interrupted copy of a large ZIP cannot be partially resumed.

## Open

- A real case with millions of media and GB-sized videos on a second Windows machine (open in
  Explorer, seek in a video in the viewer from the ZIP).
- Multi-part ZIP for FAT32, if that is needed.
