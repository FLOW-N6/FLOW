-- Schema version 11 (ADR 0088): raw values, WAL origin, local file-system times.
--
-- `artifacts.raw_values`: JSON object {field: raw value} of the non-datetime fields whose stored
-- value in `data` differs from what the source held: a conversion that failed (`data` holds
-- `null`, `error` names the field), a code mapped through `values:` and a `zero_null`
-- placeholder. NULL if there is no such field. Datetime fields keep their raw value in
-- `time_raw` (schema 4) and never appear here.
-- `artifacts.origin`: where the record's content was read from, if not simply from the file:
-- `wal` = the content exists only in the SQLite WAL next to the database (committed but not
-- yet checkpointed into the main file); NULL otherwise. `source_ref` and `record_key` are
-- unchanged by it.
-- `source_files.local_times`: comma-separated names (`mtime`, `ctime`, `atime`, `btime`) of the
-- file-system times that are local wall-clock time of the writing computer with an unknown zone,
-- stored as if they were UTC (FAT, exFAT entries without the UTC-offset flag, classic HFS).
-- NULL if all times are UTC or absent.

ALTER TABLE artifacts ADD COLUMN raw_values TEXT;
ALTER TABLE artifacts ADD COLUMN origin TEXT;
ALTER TABLE source_files ADD COLUMN local_times TEXT;
