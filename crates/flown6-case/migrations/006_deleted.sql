-- Schema version 6: counters of deleted records per description (Q3 of the canonical data layer).
--
-- Deleted is an artifact the engine recovered from an earlier state of the source
-- (`artifacts.source_ref` starts with `recovered:`, ADR 0016). The viewer shows the number in the
-- navigation; for older case files it counts live.
ALTER TABLE description_stats ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;
