# ADR 0088: Raw values, WAL history and origin, local file-system times, incomplete files

Status: accepted, implemented (2026-11-26) · extends: 0012 (record_key, time_raw), 0016 and 0025
(recovered rows), 0059 (optional columns), 0065 (hardening) · case file schema 11

## Context

A review of FLOW found four places where the case file loses or hides something an
examiner needs to judge a record:

1. **Local file-system times stored as UTC.** FAT, exFAT entries without the UTC-offset flag and
   classic HFS store the local wall-clock time of the writing computer without a zone. FLOW
   converted them as if they were UTC; nothing in the case file said so, and the viewer showed
   them converted into the display zone as if the instant were known.
2. **Raw values only for times.** `time_raw` (ADR 0012) keeps the raw value of every datetime
   field. For other fields a failed conversion kept only an excerpt of at most 24 characters in
   `error` (it also ends up in `run.json`), and a code mapped through `values:` lost the code.
3. **WAL history only for deleted rows.** `sqlite_history` recovered rows whose rowid is gone.
   Earlier contents of rows that still exist (an edited message) were dropped, nothing told rows
   that exist only in the WAL from rows in the main file, and the limits of the history (512 MiB
   per file, 2,000 states / 4 GiB, older WAL generations, broken commits) were applied silently.
4. **Incomplete files only in `run.json`.** A file whose reading failed or timed out after some
   rows kept those rows, but only `run.json` said the file was incomplete; a case opened without
   it (portable case, case index) could not show it.

## Decision

Case file **schema 11**, additive (`migrations/011_raw_values.sql`, `RAW_VALUES_SCHEMA`):

| Column | Meaning |
| --- | --- |
| `source_files.local_times` | Comma-separated names (`mtime`, `ctime`, `atime`, `btime`) of the times that are local wall-clock time with an unknown zone, stored as if UTC. NULL if all are UTC. |
| `artifacts.raw_values` | JSON `{field: raw value}` of the non-datetime fields whose value in `data` differs from the source: failed conversion (full raw value; text up to 4,096 characters, bytes up to 1,024 as `0x…`), code mapped through `values:`, `zero_null` placeholder. NULL otherwise. |
| `artifacts.origin` | `wal`: the record's content exists only in the SQLite WAL next to the database, not in its main file. NULL otherwise. |
| `description_files.detail` | (existing column, new keys) `error`: the error that ended the reading of the file – the rows up to then are in the case, the file is incomplete; `notes`: limits of the reading. A row is now also written for a file with an error or notes. |

- **Local times.** `flown6_image::Entry::local_times` (bit mask `LOCAL_MTIME` …) is set by the FAT,
  exFAT (per timestamp, from the OffsetValid bit of its UTC-offset byte) and HFS readers and only
  for times that are present. The values themselves are unchanged (still "as if UTC"): changing
  them would change every existing case and there is no correct zone to change them to. The
  viewer shows a flagged time as its wall-clock time, not converted, with the mark "local time,
  zone unknown" (record detail: provenance, source tab, MACB block of file records). The record
  lists and the timeline do the same for records that are a file itself (`source.kind: file`):
  each such row carries `localTimes` (the flagged names of its source file), and a time column
  whose field (the event's field, or the description's primary time) is flagged shows the
  wall-clock time in the table's date layout with the mark "local" instead of a display-zone
  instant. Records read from inside a file (database rows) never carry it: their times are the
  app's, not the file system's.
- **Raw values.** Filled only where raw and stored value differ, so the column is NULL for almost
  every row (case size, determinism: same input, same JSON in declaration order). Datetime fields
  keep using `time_raw` and never appear in `raw_values`. `record_key` is unchanged (it does not
  read `data`).
- **WAL history.**
  - Earlier contents of rows whose rowid still exists are recovered records like deleted rows:
    `source_ref` `recovered:<state>:rowid:<n>`, `<state>` the most recent state that held that
    version, `deleted: true` and `recovered_from` in `data` (Q3, the existing rule). Every
    distinct earlier version is one record; a version equal to current content or to a version
    already delivered is not repeated (the existing content rule). Deleted rows keep their rule
    (only the most recent version).
  - `origin = 'wal'` marks current rows whose rowid and content are not in the main file's state,
    and recovered versions from WAL states that are not in the main file. It is a column, not part
    of `source_ref`: changing `source_ref` would change `record_key` and orphan annotations.
    Without the main file's state (state cap reached, query does not run on it) nothing is
    marked rather than everything.
  - Limits are notes (`run.json` › `results[].files[].notes`, `description_files.detail.notes`):
    database or WAL larger than 512 MiB, more states than 2,000 / 4 GiB (the most recent are
    read), a commit naming an impossible page, frames after the last valid one (older WAL
    generation by salt, or a broken checksum chain; a zero-filled rest is not reported), frames of
    a transaction without commit, an invalid WAL header, a main file that does not fit the WAL
    page size.
- **Incomplete files.** The runner writes `description_files` for a file with a failure (also a
  time limit or a crash of the extractor) or notes; the viewer's record detail returns it as
  `extraction` (`variant`, `uncovered`, `error`, `notes`) and shows "Incomplete file" and the
  reading limits.

Readers check the columns (`flown6_case::has_column`): the viewer detail, `merge` and the case
index (`fall.index.db` bulk copy) read them when present and use NULL for older case files; the
HTML export's sql.js adapter adds them empty in its in-memory copy. Schema 11 case files open
in older viewers in restricted mode (newer schema, only additions).

## Consequences

- An edited message now yields one record per earlier version. They count as deleted (Q3) and in
  the deleted counters; an examiner sees them next to the current record via the same inner
  `rowid:<n>`.
- Cases written before schema 11 lack all four; a re-run fills them. The values of existing time
  columns are unchanged, so timelines of old and new cases agree.
- Not covered: other formats with local times (ZIP/DOS times in archives, ISO 9660 without
  offset, AD1 from FAT sources) and the file system view's own file list (it shows source times
  without the mark). These are follow-ups.

## Addendum 2026-11-27: case file schema 12 – local field times, fallback time, file times, hashing limits

Six follow-up points were decided together:
Case file **schema 12**, additive (`migrations/012_file_times_local_fields.sql`,
`FILE_TIMES_SCHEMA`):

| Column | Meaning |
| --- | --- |
| `artifacts.local_times` | Comma-separated datetime fields of the record declared `tz: local` whose value had no offset of its own: local wall-clock time of the writing device, zone unknown, stored as if UTC. NULL if there is none. |
| `artifacts.ts_field` | The field `ts` came from when the primary time field was empty and `ts` fell back to the next timeline field with a value. NULL otherwise. |
| `source_files.mtime_ms` … `btime_ms` | The file-system times in Unix milliseconds where the file system keeps sub-second precision; the integer second columns stay as they were. |
| `source_files.fn_mtime` … `fn_btime` | NTFS `$FILE_NAME` times in Unix milliseconds (of the first Win32/POSIX name, else the DOS name). |
| `source_files.hash_note`, `hashed_bytes` | Why the hashes do not cover the recorded size: `not hashed: …` (hashes empty, 0 bytes) or `partial: …` (the first `hashed_bytes` bytes). NULL when the whole file was hashed. |

- **Zone-less local times of records (decision engine-F5).** A datetime field may declare
  `tz: local` (catalog level 5). The value is converted as if UTC – the same rule as the local
  file-system times above – and the record lists the field in `local_times`; a value with its own
  offset (ISO `Z`/`+01:00`, a pattern with `%z`, CLF, a plist date) is not local. The records stay
  on the timeline. The viewer merges these names into the existing `localTimes` of a row, so lists,
  the timeline and the detail show the wall-clock time with "local time, zone unknown" instead of
  converting it. Applied to: syslog `auth_log` and `usb_devices` (RFC 3164 time without zone; an ISO
  time with offset stays exact), the WhatsApp export, the Freedesktop trash (`DeletionDate`),
  TeamViewer incoming connections (new datetime fields `start_time`, `end_time` from the text, on
  the timeline; `start`/`end` keep the text), the iOS MobileInstallation log (new `timestamp`) and
  the EXIF capture time of the six `filesystem/media` descriptions: `taken` now reads the new file
  field `exif_taken_time` (ISO with `OffsetTimeOriginal` when present – exact – else without zone,
  marked) and is on their timeline; `taken_local`/`taken_offset` keep the text.
- **Fallback of `ts` (decision engine-F8).** `ts` is the primary time field (first timeline field)
  or, when that is empty, the next timeline field with a value; `ts_field` names it and the detail
  view shows "record time … from field …". This matches the canonical
  `coalesce(event_at, time_start, time_end)`. Records with only a secondary time are no longer
  undated, so they appear in time filters, the map slider and time sorting. Older Google Takeout
  location records with only `timestampMs` now get `time` (the primary field) from it.
- **Raw value of computed fields, unit by magnitude (decision engine-F11).** A field may name the
  query column with the untouched source value (`raw: <column>`, level 5); that value becomes its
  raw value (`time_raw`, `raw_values`) instead of the computed one. Choosing a unit or epoch by the
  size of the value contradicts the canonical layer (4.2); it stays allowed only as a documented
  exception (`magnitude: <reason>`, level 5) where no schema signal exists. `flowN6 validate` warns
  (check `magnitude`, passes) for every `CASE` that compares with a magnitude threshold (≥ 1e8),
  computes the result and feeds a datetime field without both attributes
  (`flown6_catalog::magnitude`). The 13 catalog descriptions with such `CASE`s (Firefox cookies on
  four platforms, Safari history/searches/tabs, MobileSMS, CloudDocs, App Store events/storage,
  Siri intents) now document the exception and pass the untouched column; a catalog test keeps
  the catalog free of undocumented ones.
- **File times (decision image-F12).** `Entry` keeps the sub-second part per time (milliseconds)
  and, for NTFS, the `$FILE_NAME` times; NTFS, ext4 (extra fields), XFS (v5), Btrfs, APFS, F2FS,
  exFAT (10 ms increments), FAT (creation time, 10 ms) and host folders fill them (not yet: AD1, HFS+, ISO 9660, archives). The
  `file` extractor hands the exact point in time to `mtime` … `btime` (so `data` keeps the
  milliseconds; their `time_raw` is then that exact time as ISO text instead of whole seconds) and
  offers `fn_mtime` … `fn_btime`, which `windows/filesystem/timestamps` now reads. The viewer shows milliseconds and the `$FILE_NAME` times in the source panel and the
  provenance, and marks a `$FILE_NAME` time that differs from its `$STANDARD_INFORMATION` time by
  a second or more (a timestomping hint). Memory: about +120 bytes per file at the peak of an NTFS
  enumeration and +56 bytes retained (packed as varint differences; measured in
  `tests/fs_memory.rs`).
- **Unhashed and implausible files (decisions image-F11, image-F5).** A fully sparse file of 1 GiB or
  more is no longer dropped from `source_files` (it was an error before): it keeps its row with empty
  hashes and `not hashed: …`. A file whose recorded size is larger than its allocated bytes plus the
  size of its volume keeps the recorded size, is warned about and only its allocated bytes are
  hashed (`partial: …`, `hashed_bytes`). Such hashes stay in `source_files` but are not written
  into the record's `sha256`, so they never match duplicates or hash lists, and the file is not
  stored as a medium by content hash. Both notes are run warnings (`run.json` notes,
  `errors.jsonl` stage `hash`). The guard's time budget of reading a file (ADR 0065) is based on
  its allocated bytes (holes count 1/16) instead of the recorded size, nothing for a file that is
  not hashed.

Readers check the columns as before: viewer list and detail, `merge`, the case index bulk copy
and the HTML export's sql.js adapter (adds them empty in its in-memory copy). Cases before schema
12 show none of it until re-run; existing time columns keep their values. Not covered: zone-less
times in descriptions not named above (a catalog sweep can add `tz: local` where the source is
known to write local time).
