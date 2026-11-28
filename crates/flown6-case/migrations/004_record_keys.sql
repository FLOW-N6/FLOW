-- Schema version 4 (ADR 0012): stable record keys, raw values of the time fields, kind of
-- media match.
--
-- `record_key`: 32 hex characters (128 bits) from SHA-256 over description, path of the source file and
-- `source_ref` (see `flown6_case::record_key`); identical inputs get `.2`, `.3`, … from the second
-- artifact on, in ID order. Annotations in the sidecar point to `r:<record_key>`,
-- so they survive a re-run (Q1 of the canonical data layer).
-- `time_raw`: JSON object {field: raw value} of the datetime fields before conversion, NULL without
-- a datetime value (Q2: raw text of the time).
-- `match_method`: how a `media_ref` path was matched: `exact` (path in the image), `ancestor`
-- (relative to an ancestor of the source file) or `name` (only via the file name, suffix);
-- NULL for embedded blobs. `match_candidates`: number of matching files (for `name`, > 1
-- means: the one with the longest common prefix with the source file was chosen).

ALTER TABLE artifacts ADD COLUMN record_key TEXT;
ALTER TABLE artifacts ADD COLUMN time_raw TEXT;
CREATE UNIQUE INDEX artifacts_record_key ON artifacts(record_key);
ALTER TABLE artifact_media ADD COLUMN match_method TEXT;
ALTER TABLE artifact_media ADD COLUMN match_candidates INTEGER;
