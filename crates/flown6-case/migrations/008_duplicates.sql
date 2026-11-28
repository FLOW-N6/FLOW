-- Schema version 8: duplicates precomputed ("Merge duplicates", `dedupe=1`).
--
-- Per description and identical content (`data`) one record remains: a non-deleted one before a
-- recovered one, otherwise the smallest ID. The others are in `duplicates`. The viewer hides
-- them by default; without the table (older case files) it computes the same live.
-- In a case index this applies per exhibit (the same row on two devices is two findings).
CREATE TABLE duplicates (artifact_id INTEGER PRIMARY KEY);
ALTER TABLE description_stats ADD COLUMN duplicates INTEGER NOT NULL DEFAULT 0;
ALTER TABLE description_stats ADD COLUMN duplicates_deleted INTEGER NOT NULL DEFAULT 0;
