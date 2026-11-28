# ADR 0025 – Deleted SQLite rows from unallocated space, key files next to the image

- Status: accepted
- Date: 2026-11-10

## Context

Reviewing a run over an iOS 18 full file system image revealed three gaps in the engine (the
others were missing description files):

1. **Keychain next to the archive.** Extractions often place the keychain as a separate file next
   to the file archive (`…_files_full.zip` + `…_keychain.plist`). Passed with `--keychain`, it was
   only used for decryption; the descriptions of the keychain entries (`*keychain.plist`) did not
   find it because it is not in the image. Result: not a single keychain entry in the case.
2. **Deleted rows without WAL.** Deleted data came only from earlier WAL states (ADR 0016). Many
   databases have an empty WAL; their deleted rows, however, often still exist as complete cells
   in the unallocated space of the pages.
3. **Text of recently deleted messages.** iOS keeps deleted messages for 30 days under "Recently
   Deleted"; the text is stored there only as `typedstream` (archived NSAttributedString).

Investigating 2. showed: most cells in the unallocated space of interior B-tree pages are
**byte-identical copies of still existing rows**. When a leaf page becomes an interior page as the
table grows, SQLite copies the cells into new children; the old bytes remain. Reporting them as
"deleted" yields duplicates.

## Decision

- **Key files as files of the image** (`crate::keyfiles`): passed key files whose name does not
  occur in the image appear under `_key_files/<file name>`; they are read from the host. They thus
  go through the same descriptions, hashes and timestamps as any other file.
- **Carving intact cells** (`extract::sqlite_carve`, state `carved`): in all pages of a
  table B-tree (leaf and interior pages), the gap before the cell content and the freeblocks
  are searched for intact table leaf cells (payload length, rowid, record header, values; column
  count at most that of the table, `INTEGER PRIMARY KEY` as NULL, text valid). The page determines
  the table. Only rows whose rowid **no longer** exists in the table are taken. The rows are written
  into an in-memory copy of the database (triggers and foreign keys off, `INSERT OR IGNORE`); the
  description's query runs on it as on a WAL state. Reported is what is missing in the current state
  and in the WAL states: `recovered:carved:rowid:<n>`, `deleted: true`, `recovered_from: carved`.
  The source panel rebuilds the state for a row (`open_state("carved")`).
- **Not** taken: cells whose start was overwritten by a freeblock header (rowid and length
  are missing, the assignment would be a guess), cells with overflow pages, freelist pages (without
  a B-tree no reliable table), tables without rowid.
- **Decoder `typedstream`:** returns the text of the NSString of a typedstream archive (without
  attributes); like `url`/`html` a text step without `<column>_raw`.

## Consequences

- Cases contain more deleted records (e.g. cell and Wi-Fi locations from `cache_encryptedB.db`), all
  marked as deleted and traceable through their state.
- Per description and database the unallocated space is searched once; a copy of the database
  is created only if there are hits. Limit as for the WAL history: files up to 512 MiB.
- Keychain entries from a keychain lying next to the image appear in the case under `_key_files/…`.
