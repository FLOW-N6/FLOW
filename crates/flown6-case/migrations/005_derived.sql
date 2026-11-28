-- Schema version 5 (ADR 0013): derived structures for large cases.
--
-- Everything here is computed at the end of the run (`CaseWriter::finish`) from `artifacts`, `artifact_media`
-- and the description files, deterministically and in fixed order. It is no new
-- information, only precomputed answers to the viewer's frequent questions: conversations,
-- timeline events, map points, counters and time series. A reader that does not know the tables
-- loses nothing; for older case files the viewer computes the same live.

-- Default sort order of the lists (time descending, then ID descending) via the index instead of
-- sorting all rows; `description_id` is included so the scope (category,
-- group) is checked without table access. `artifacts_desc_ts` yields one description in
-- time order and replaces `artifacts_desc`.
DROP INDEX artifacts_ts;
DROP INDEX artifacts_desc;
CREATE INDEX artifacts_ts ON artifacts(ts, id, description_id);
CREATE INDEX artifacts_desc_ts ON artifacts(description_id, ts);

-- Per description: number (order of the IDs), counters and time span (nanoseconds UTC).
-- Corresponds to `artifact_collection_stats` of the canonical data layer (§3.4).
CREATE TABLE description_stats (
  id INTEGER PRIMARY KEY,
  description_id TEXT NOT NULL UNIQUE,
  n INTEGER NOT NULL,
  timed INTEGER NOT NULL,             -- artifacts with `ts`
  errors INTEGER NOT NULL,            -- artifacts with `error`
  min_ts INTEGER,
  max_ts INTEGER
);

-- Per (description, source file): one job of the run. Its artifacts have consecutive
-- IDs (`min_id`..`max_id`); sorting by type or path thus becomes arithmetic.
CREATE TABLE segments (
  description_id TEXT NOT NULL,
  source_file_id INTEGER NOT NULL,
  n INTEGER NOT NULL,
  min_id INTEGER NOT NULL,
  max_id INTEGER NOT NULL,
  PRIMARY KEY (description_id, source_file_id)
) WITHOUT ROWID;

-- Timeline time fields per description (`views.timeline`, otherwise all datetime fields). `id` in
-- the order (description, field); `label` is the displayed name (label or name).
CREATE TABLE event_fields (
  id INTEGER PRIMARY KEY,
  description_id TEXT NOT NULL,
  field TEXT NOT NULL,
  label TEXT NOT NULL,
  is_primary INTEGER NOT NULL,        -- the field behind `artifacts.ts`
  n INTEGER NOT NULL,
  min_id INTEGER,                     -- smallest and largest artifact ID with this field
  max_id INTEGER,
  UNIQUE (description_id, field)
);

-- One event per artifact and time field; `t` in milliseconds UTC. The primary key is the
-- timeline order (read backwards: time descending, ID descending, field ascending).
CREATE TABLE events (
  t INTEGER NOT NULL,
  artifact_id INTEGER NOT NULL,
  f INTEGER NOT NULL,                 -- event_fields.id
  PRIMARY KEY (t, artifact_id, f DESC)
) WITHOUT ROWID;
CREATE INDEX events_field ON events(f, artifact_id);

-- Time series in hours and days: `kind` 0 = artifacts.ts (series = description_stats.id),
-- 1 = events (series = event_fields.id); `slot` = floor(milliseconds / level).
CREATE TABLE time_counts (
  kind INTEGER NOT NULL,
  level INTEGER NOT NULL,
  slot INTEGER NOT NULL,
  series INTEGER NOT NULL,
  n INTEGER NOT NULL,
  PRIMARY KEY (kind, level, slot, series)
) WITHOUT ROWID;

-- Conversations (`views.chat`): one row per description × thread value, `id` in the order
-- (description, thread). `participants` is the participant line of the list (per field the first 50
-- names), `ps`/`ps2`/`pr`/`pr2` smallest and largest sender or recipient (sorting).
CREATE TABLE threads (
  id INTEGER PRIMARY KEY,
  description_id TEXT NOT NULL,
  thread TEXT NOT NULL,
  last_ts INTEGER,
  n INTEGER NOT NULL,
  att INTEGER NOT NULL,
  first_id INTEGER NOT NULL,
  path TEXT,
  sha256 TEXT,
  ps TEXT, ps2 TEXT, pr TEXT, pr2 TEXT,
  participants TEXT NOT NULL,
  UNIQUE (description_id, thread)
);
CREATE INDEX threads_last ON threads(last_ts DESC, description_id, thread);
CREATE TABLE thread_messages (
  artifact_id INTEGER PRIMARY KEY,
  thread_id INTEGER NOT NULL
);
CREATE INDEX thread_messages_thread ON thread_messages(thread_id);
-- All senders and recipients per conversation (filter "participants").
CREATE TABLE thread_participants (
  thread_id INTEGER NOT NULL,
  name TEXT NOT NULL,
  PRIMARY KEY (thread_id, name)
) WITHOUT ROWID;

-- Map points (`views.map`): only numeric coordinates in the valid range.
CREATE TABLE locations (
  artifact_id INTEGER PRIMARY KEY,
  description_id TEXT NOT NULL,
  lat REAL NOT NULL,
  lon REAL NOT NULL,
  t INTEGER,                          -- milliseconds UTC (artifacts.ts)
  label TEXT
);
CREATE INDEX locations_t ON locations(t IS NULL, t, artifact_id);
