-- FLOW case file, schema version 1 (section 5 of the implementation guide).
-- Migrations only go forward; each file is numbered and applied exactly once.

CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- schema_version, engine_version, catalog_commit, image_hash, image_kind, created_at

CREATE TABLE source_files (
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,          -- path in the image
  size INTEGER NOT NULL,
  sha256 TEXT NOT NULL,
  md5 TEXT NOT NULL,
  mtime INTEGER, ctime INTEGER, atime INTEGER, btime INTEGER,   -- unix_s, from the file system
  inode TEXT
);

CREATE TABLE descriptions (
  id TEXT PRIMARY KEY,                -- android/com.example.chat/messages
  version INTEGER NOT NULL,
  sha256 TEXT NOT NULL,               -- of the YAML file
  yaml TEXT NOT NULL                  -- full copy, so the case file alone is admissible as evidence
);

CREATE TABLE artifacts (
  id INTEGER PRIMARY KEY,
  description_id TEXT NOT NULL REFERENCES descriptions(id),
  source_file_id INTEGER NOT NULL REFERENCES source_files(id),
  source_ref TEXT NOT NULL,           -- rowid | json-path | leveldb-key | offset:len
  ts INTEGER,                         -- primary datetime in unix_ns UTC, NULL if none
  data TEXT NOT NULL,                 -- JSON of all typed fields
  error TEXT                          -- NULL if converted cleanly
);
CREATE INDEX artifacts_ts ON artifacts(ts);
CREATE INDEX artifacts_desc ON artifacts(description_id);

CREATE TABLE media (
  sha256 TEXT PRIMARY KEY,
  md5 TEXT NOT NULL,
  mime TEXT, size INTEGER NOT NULL,
  source_file_id INTEGER REFERENCES source_files(id),
  offset INTEGER, length INTEGER,     -- only for carved/embedded media
  thumb BLOB                          -- JPEG ≤ 32 KB, generated deterministically, NULL if not image-like
);
CREATE TABLE artifact_media (artifact_id INTEGER REFERENCES artifacts(id), media_sha256 TEXT REFERENCES media(sha256), field TEXT NOT NULL);
CREATE INDEX artifact_media_artifact ON artifact_media(artifact_id);
CREATE INDEX artifact_media_sha ON artifact_media(media_sha256);

CREATE VIRTUAL TABLE artifacts_fts USING fts5(data, content='artifacts', content_rowid='id');
