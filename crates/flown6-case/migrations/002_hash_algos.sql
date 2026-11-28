-- Schema version 2: selectable hash algorithms. SHA-256 stays mandatory (identity of files and
-- media); MD5 is empty ('') if it was not selected; SHA-1 is NULL if it was not selected.
-- The selected algorithms are in meta.hash_algos (e.g. `sha256,md5,sha1`).

ALTER TABLE source_files ADD COLUMN sha1 TEXT;
ALTER TABLE media ADD COLUMN sha1 TEXT;
