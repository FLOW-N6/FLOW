-- Schema version 3: which structure of a file was read. A row exists only if there is something
-- to record: the selected variant or a structure that no description covers.
-- `detail` is JSON ({"reason": …, "tables": {table: [columns]}}) and names only names, no contents.

CREATE TABLE description_files (
  description_id TEXT NOT NULL REFERENCES descriptions(id),
  source_file_id INTEGER NOT NULL REFERENCES source_files(id),
  variant TEXT,                       -- NULL if no variant applied
  uncovered INTEGER NOT NULL DEFAULT 0,
  detail TEXT,
  PRIMARY KEY (description_id, source_file_id)
);
