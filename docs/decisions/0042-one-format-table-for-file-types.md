# 0042 – One format table for file types (content instead of extension)

Date: 2026-11-12 · Status: accepted · extends: 0037 (wrong extensions)

## Context

The real file type was already detected from the content, but in three places with separate tables:
`thumb::sniff_mime` (MIME for previews and blobs), `filetype::detect` (kind for gallery, type filter,
viewer) and `signature` (extension matching, ADR 0037). The tables did not agree: HEIC, KTX, AMR, CAF
and AIFF were known only to `sniff_mime`, PE, EVTX, LNK, PST, PSD, FLAC, AVI and the archives only to
`signature`. Office files in ZIP or OLE2 and plain text were assigned by extension, ICO only with the
extension `.ico`. Only the first 512 bytes were read.

## Decision

- **One table** `flown6_case::magic`: per format a short name, MIME type, kind (`preview_kind` of
  the canonical data layer, or `office`), usual extensions and two flags. `weak` stands for a weak
  signature (`BM`, MP3 frame sync): it suffices for the preview, not as a finding. `mismatch` stands
  for "counts in extension matching"; it is off for SQLite, binary plist and texture caches.
  `sniff_mime`, `detect` and `signature` only read from it now. A new format is entered in one place.
- **Office by content:** OOXML by the names of the ZIP entries (`word/`, `xl/`, `ppt/`),
  OpenDocument by the entry `mimetype`, OLE2 by the directory names (`WordDocument`,
  `Workbook`/`Book`, `PowerPoint Document`, Outlook `__substg1.0_`). Content beats extension; an
  Outlook message named `.doc` is not a Word document. Only if the beginning that was read reveals
  nothing (OLE2 directory further back, unusual order of the ZIP entries, iWork) does the extension
  still decide.
- **ICO** is detected by content (plausible first directory entry), without extension.
- **Text:** UTF-8 with BOM counts as text regardless of the extension; otherwise `.txt`, `.md`,
  `.csv` and, new, `.log` count, each only with text-like content.
- **File head 4096 instead of 512 bytes** (one cluster size, hardly more read effort). Signatures
  beyond that (ISO 9660 at 32 KiB) stay out; TAR is not detected.
- `detected_type`/`detected_mime` of the file list show every unambiguous signature, also SQLite and
  plist. ISO-BMFF yields the exact MIME type (`image/heic`, `audio/mp4`, `video/quicktime`); the
  label stays "MP4/QuickTime/HEIF (ISO-BMFF)".

## Consequences

- Newly with a kind: AVI (`video`), FLAC (`audio`), ICO without extension (`image`), renamed OOXML
  files (`office`), `.log` and text with BOM (`text`). PSD stays without a kind (no preview).
- New in extension matching: AMR, CAF, AIFF, ICO. A blob becomes a medium according to the kind from
  the table, no longer by the MIME prefix.
- A ZIP file with an uncompressed (stored) PDF at the beginning counts as ZIP, no longer as PDF.
- `preview_kind` stays within the value range of the canonical data layer; no new kind is added.
- Existing cases see the new kinds only after reprocessing.
