-- Schema version 10: duplicate groups (ADR 0072, "Show all duplicates").
--
-- One row per record that has at least one duplicate in the same description:
-- * files (`source.kind: file`): same file content (SHA-256 of the medium), any path;
-- * all other records (rows of a database, chat messages, …): identical content (`data`) —
--   a chat message thus only with the same conversation, sender, recipient, time and text.
-- `rep` is the representative (the record the viewer shows by default), `ord` the rank in the
-- group (0 = representative): not deleted before deleted, regular file before shadow copy /
-- earlier state, before cache/temporary folders, before deleted, before carved; then the
-- earliest time, then the smallest ID. `n` is the size of the group, `by_hash` 1 for groups of
-- files with the same content (their times differ, the timeline keeps them).
-- `duplicates` (schema 8) holds all records with `ord > 0`. In a case index per exhibit.
CREATE TABLE dup_groups (
  artifact_id INTEGER PRIMARY KEY,
  rep INTEGER NOT NULL,
  ord INTEGER NOT NULL,
  n INTEGER NOT NULL,
  by_hash INTEGER NOT NULL
);
CREATE INDEX dup_groups_rep ON dup_groups(rep, ord);
