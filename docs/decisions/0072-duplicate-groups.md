# ADR 0072: Duplicate groups – each record once, duplicates open below it

Status: accepted, implemented (2026-11-17) · extends: 0041 (duplicates precomputed, schema 8)

## Context

"Merge duplicates" (schema 8) only merged records of one description with byte-identical
`data`, e.g. the same row from the main file and the WAL. The same document at two paths has
different `data` (path, times) and therefore appeared twice, as did every picture in a cache, a
download folder and a backup. Investigators asked for every record to appear once by default,
with a way to open the duplicates of a row and an option to show all of them.

## Decision

**Groups (schema 10, `dup_groups`).** At the end of the run every record gets a group key within
its description:

- records that are the file itself (`source.kind: file`): the SHA-256 of the medium (else the
  field `sha256`), regardless of path;
- all other records: identical `data` (first 128 bits of SHA-256 over the JSON, to keep the sort
  small). A chat message is therefore only a duplicate with the same conversation, sender,
  recipient, time and text – the same text at another time, from another sender or in another
  chat stays separate. Fuzzy matching across apps ("same message from several stores") is not
  done.

Groups never span descriptions, and in a case index never span exhibits (the same file on two
devices stays two findings; the "Copies" tab shows the other locations).

`dup_groups(artifact_id, rep, ord, n, by_hash)` holds every record of a group with more than one
member. The rank `ord` orders: not deleted before deleted; regular file before shadow copy or
earlier state, before cache/temporary folders, before deleted (`[deleted]/…`), before carved;
then the earliest time; then the ID. `duplicates` (schema 8) holds all records with `ord > 0`, so
every precomputed counter, the tree, "Each file once" and the media counts keep working
unchanged.

**Representative per filter.** Without filters (or only with clauses that hold for the whole
group: scope, file kind, exhibit, conversation) the precomputed `duplicates` decide. With other
filters a record stays if no better-ranked record of its group matches the same filters
(`query::dedupe_per_filter`, same clause in `web/src/adapter/sql.ts`). A search for a path in
"Downloads" thus shows the copy there; no hit is lost.

**Timeline.** Copies of a file at other paths have their own times (a copy to a USB stick is an
event). The timeline therefore only merges groups with identical content (`by_hash = 0`,
`query::DEDUPE_EVENTS`).

**Viewer.**
- The menu entry "Merge duplicates" becomes "Show all duplicates" (off by default).
- Rows with duplicates carry `duplicateCount`. The table shows a column "Duplicates" with a
  toggle (`▸ +n`): it loads `GET /api/artifacts/:id/duplicates` and shows the other records of
  the group indented below the row. With "Show all duplicates" the column shows `×n`.
- Tags on a merged (collapsed) row apply to the whole group by default (`POST /api/tags` with
  `duplicates: true`); the tag dialog can switch it off. Keyboard shortcuts, the context menu and
  "Tag selected" do the same. Comments stay on the single record.
- The tree counts merged rows; its tooltip names the merged duplicates.
- CSV export follows the view and adds the column "Duplicates"; "As CSV with all duplicates"
  writes every record.
- "Near-identical" (similarity) stays a gallery-only review aid; the table merges exact
  duplicates only.

Entries whose content is unknown (bare names from journals and directory remnants, deleted files
whose data was overwritten; ADR 0064) carry no hash and therefore group only by identical `data`,
never by the hash of zero bytes with real empty files. Case files written before 2026-11-26 keep
such groups until they are processed again.

## Consequences

- Schema 10. Single case files from before stay readable: the viewer uses their `duplicates`
  (content rule) without groups, so rows carry no count and cannot be opened. A case index computes the groups for older exhibits while copying them (the index is
  rebuilt anyway because of the schema version), so existing cases get hash groups without a new
  run of their exhibits.
- Filters other than the scope make "Merge duplicates" a correlated check per record in a group
  (one primary-key lookup for records without duplicates).
- The JSON languages (web/public/i18n) do not yet have the new texts; they fall back to English.
