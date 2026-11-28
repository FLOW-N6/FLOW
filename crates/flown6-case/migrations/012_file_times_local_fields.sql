-- Schema version 12 (ADR 0088 addendum 2026-11-27): local times of record fields, the field of
-- the primary time, file times in milliseconds, NTFS $FILE_NAME times, unhashed files.
--
-- `artifacts.local_times`: comma-separated names of the record's datetime fields (description
-- attribute `tz: local`) whose value is local wall-clock time of the writing device with an
-- unknown zone, stored as if it were UTC (in `data` and `ts`). NULL if there is none.
-- `artifacts.ts_field`: the field `ts` was taken from when it is not the primary time field
-- (the first timeline field was empty, `ts` fell back to the next one with a value). NULL when
-- `ts` is NULL or comes from the primary field.
-- `source_files.mtime_ms`, `ctime_ms`, `atime_ms`, `btime_ms`: the same times in Unix
-- milliseconds, only where the file system keeps sub-second precision (NTFS, ext4 with large
-- inodes, XFS, Btrfs, APFS, F2FS, exFAT/FAT 10 ms increments, folders of the host); NULL
-- otherwise. The integer columns (Unix seconds, rounded down) stay as they were.
-- `source_files.fn_mtime`, `fn_ctime`, `fn_atime`, `fn_btime`: NTFS `$FILE_NAME` times in Unix
-- milliseconds, next to the `$STANDARD_INFORMATION` times above; NULL for other file systems.
-- `source_files.hash_note`: why the hashes do not cover the whole recorded size: `not hashed: …`
-- (`sha256` and `md5` are empty) or `partial: …` (the hashes cover the first `hashed_bytes`
-- bytes). NULL when the whole file was hashed.
-- `source_files.hashed_bytes`: bytes the hashes cover when that is not `size` (0 = not hashed);
-- NULL when the whole file was hashed.

ALTER TABLE artifacts ADD COLUMN local_times TEXT;
ALTER TABLE artifacts ADD COLUMN ts_field TEXT;
ALTER TABLE source_files ADD COLUMN mtime_ms INTEGER;
ALTER TABLE source_files ADD COLUMN ctime_ms INTEGER;
ALTER TABLE source_files ADD COLUMN atime_ms INTEGER;
ALTER TABLE source_files ADD COLUMN btime_ms INTEGER;
ALTER TABLE source_files ADD COLUMN fn_mtime INTEGER;
ALTER TABLE source_files ADD COLUMN fn_ctime INTEGER;
ALTER TABLE source_files ADD COLUMN fn_atime INTEGER;
ALTER TABLE source_files ADD COLUMN fn_btime INTEGER;
ALTER TABLE source_files ADD COLUMN hash_note TEXT;
ALTER TABLE source_files ADD COLUMN hashed_bytes INTEGER;
