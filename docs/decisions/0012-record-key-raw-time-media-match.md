# 0012 – Stable `record_key`, raw time value, media match method (schema 4)

Date: 2026-11-04 · Status: accepted

## Context

Three gaps relative to `canonical-data-layer.md`:

- **Q1, §3.5, §4.1, acceptance test 7.** Tags, comments and bookmarks in the sidecar `case.notes.db` pointed
  to `a:<artifacts.id>`, i.e. to a row number. That shifts with every rerun using a different
  catalog (one more description, a variant that now applies). Processing offers "Replace (notes
  are kept)": the sidecar was kept, but afterwards silently pointed to different artifacts.
- **Q2.** For `datetime` fields only the converted ISO text was stored in `data`. What the source delivered
  (epoch, Cocoa seconds, text without a zone) was gone; a wrong `format` or `tz` setting could
  no longer be detected in the case.
- **Media.** A `media_ref` path is matched to a file exactly, relative to an ancestor of the source file, or only via the
  file name (suffix; with several hits, the longest common prefix). Which
  way applied was recorded nowhere. Matching by name is the weakest and can be wrong.

## Decision

- **`artifacts.record_key`**: the first 128 bits of SHA-256 over `buddler-record-key/1`, description ID,
  path of the source file in the image and `source_ref`, each prefixed with its length (u64, big-endian), as
  32 hex characters (`flown6_case::record_key`). These are exactly the details that already make an artifact
  admissible as evidence today (Q4). The content (`data`) is deliberately not included: a new engine or
  catalog version that types a value differently should not lose annotations.
- **Identical inputs** (same description, file and `source_ref`) are rare but possible. The first
  artifact in ID order keeps the key, further ones get `.2`, `.3`, … To do this the writer first creates
  the unique index `artifacts_record_key` without numbering and numbers only if that
  fails. Since ADR 0008 the row ID order is independent of the thread count, so the case file
  stays byte-identical (`tests/determinism.sh`).
- **Annotations point to `r:<record_key>`.** `t:<description>|<thread>` for conversations stays;
  it is already content-based. Viewer, filters (`query.rs`, `sql.ts`), reports (with the key in the
  provenance line), `notes.json` of the HTML export and the sql.js adapter follow. The API delivers
  `recordKey` on every artifact; the provenance view in the Viewer shows it. Write calls with `a:<id>`
  (old clients) are rewritten to `r:` by the server before saving.
- **Converting old sidecars without guessing.** Row numbers are valid only for the case file they
  belong to. The sidecar remembers its hash (`meta.case_sha256`; after a rerun with remaining
  `a:` targets, `meta.legacy_case_sha256`).
  - If the Viewer opens a sidecar with `a:` targets against the matching case file, it rewrites them once to `r:`
    (one transaction; existing identical tags and bookmarks on the target are kept once).
  - If a run (CLI or Processing) replaces the case file the sidecar is bound to, the
    runner first converts the `a:` targets against the old case file and then binds the sidecar to the new one.
    Annotations thus survive the rerun without a warning.
  - If the sidecar belongs to a different case file, everything stays unchanged. The known warning additionally
    states the number of annotations that still point to row numbers and remain unassigned.
- **`artifacts.time_raw`**: JSON object {field: raw value} of all `datetime` fields with a value, in
  declaration order, NULL if there are no such values. Numbers stay numbers, text stays text, bytes become
  UTF-8 text or `0x…` (at most 64 bytes), already typed plist dates become ISO text. A separate
  column instead of a field in `data`: `data` remains exactly what `fields` describes, and thus
  ground truth, typed views and exports stay unchanged. The Viewer shows the raw values in the provenance
  ("Time fields"). JSONL and Parquet carry `record_key` and `time_raw`, JSONL additionally the
  media match.
- **`artifact_media.match_method`** (`exact`, `ancestor`, `name`) and **`match_candidates`** (number of
  matching files), NULL for embedded blobs. The Viewer writes it on every medium, e.g. "matched via
  file name (3 candidates)". The column name `match` would be a keyword in SQLite.
- **Path of a medium.** `media` keeps one location per hash (`source_file_id`, where the bytes are
  read from). The path the viewer shows for a record's medium is the record's own copy: the
  `media_ref` value resolved like the matching does (exactly, then relative to the ancestors of the
  record's source file; `flown6_engine::runner::media_ref_paths`) to a source file with the same
  SHA-256. Only when that finds none (name match, embedded or carved media) the stored location is
  shown. Otherwise an attachment in a mail store would show the path of an identical file elsewhere
  (wrong provenance, file name and format check).
- **Schema 4, migration `004_record_keys.sql`.** New Viewers read older case files: for schema < 4
  `open_read_only` creates temporary views `artifacts` and `artifact_media` that shadow the tables.
  There `record_key` is computed by an SQL function using the same Rust function and the same numbering;
  `time_raw` and the media match are NULL. The case file stays unchanged, and the content hash reads
  without views. The HTML export copies the file as before; sql.js adds the columns in memory on load
  (`web/src/adapter/recordkey.ts`, same computation; the check value in the Rust test
  `record_key_is_fixed` has been matched against the TypeScript version).
  `scripts/compare.mjs` agrees for a new demo case and one rolled back to schema 3.

## Consequences

- Older Viewers reject schema 4 (as with schema 3). New case files carry 32 more hex characters
  per artifact and an entry in the unique index.
- A tag is attached to the path of the source file. If an image delivers the same file under a different path (different
  container format, different partition naming) or a description changes its `source_ref` scheme,
  it is a different record. This is intended: a tag should not jump to something that is merely
  similar.
- For old case files a tag filter costs one SHA-256 per artifact; opening searches once for identical
  inputs (`GROUP BY`). For the time until the next run this is acceptable.
- Integration test `flown6-view/tests/rerun.rs` (acceptance test 7): tag and comment on an artifact,
  rerun into the same folder with an additional description before it and 8 instead of 1 thread; the
  row ID changes, tag and comment remain. Plus an old `a:` target that the runner converts,
  and a sidecar of a different case file that stays unchanged.

## Open

- The CASE/UCO export does not yet carry `record_key`, `time_raw` and the media match; the
  Parquet media struct lacks the media match.
- The format reference under `docs/` does not yet describe the new columns.
- A sidecar with its own path (`--notes`) is not rebound on a rerun, only the
  default sidecar next to the case file.

## Addendum 2026-11-27: SQLite provenance by the grain table, and moving annotations once

**Provenance.** The engine decided whether a query aggregates from SQLite's compiled program
(`EXPLAIN`: any `Agg*`/`Count` opcode). A scalar subquery such as
`(SELECT group_concat(id) FROM handle WHERE …) AS participants` aggregates in that program, although
it yields one value per outer row; about 54 descriptions (most of them messaging: SMS, Telegram,
Signal, Viber, LINE, Instagram, Messenger, Skype, …, plus contacts, interactions and the MediaStore
views) therefore got positional `row:<n>` references. Their record keys followed the position, not
the record (deleting message 2 gave message 3 the key of message 2), and no deleted rows were
recovered from the WAL or by carving. Joins 1:N took the rowid of the first table after `FROM`
(`raw_contacts` for each of its `data` rows): two records shared one reference, numbered `.2` in ID
order, so a tag could move to a sibling record.

Now (`flown6_engine::extract::sqlite`, no change of the description format, no catalog level):

- Aggregation is decided from the **outer SELECT** only (`DISTINCT`, `GROUP BY`, `HAVING`, set
  operators, `WITH`, aggregate or window calls outside a `(SELECT …)`); scalar subqueries keep the
  cardinality. Where SQLite's program still aggregates (e.g. an aggregate the word list does not
  know), a **row-count check** decides: the query must return as many rows as its `FROM … WHERE`
  part alone; otherwise no rowid.
- The rowid comes from the **grain table**: the table of the column of the `key: true` field
  (`data._id AS id` → `data`; a bare column that exactly one table of the FROM clause has; `*`),
  otherwise the first table as before. The source panel and the WAL/carving recovery read the row
  from the same table (`rowid_table`).
- Where a result still has no rowid (a view, `WITH`, `GROUP BY`, `WITHOUT ROWID`), the value of the
  `key: true` field is the reference: **`source_ref = key:<value>`** (text as is, integers in
  decimal, blobs `0x<hex>`; NULL or empty: `row:<n>` as before). Record key, WAL history and
  carving match deleted rows by that value (`recovered:wal2:key:17`), so a view-based description
  (MediaStore `images`) recovers deleted rows too.

**Existing cases.** Their record keys stay; a re-run with this engine gives the affected records
other keys. The annotations of the sidecar follow them **once and automatically**
(`flown6_case::notes::plan_key_moves` / `Notes::apply_key_moves`), decided on the old case file like
the conversion of `a:` targets above:

- Where: the run that replaces a case file bound to its sidecar plans the move while the old file
  still exists (both files only read) and applies it once the new one is in place; the rebuild of a
  case index (ADR 0033) does the same against the previous index for the exhibits whose case file
  changed (`caseSha256` in `meta.sources`), before swapping it. A failed replacement changes nothing.
- What: every key the sidecar refers to – tags, comments, bookmarks, list hits, text references of
  transcripts and translations, relation curation of contact entities (`kontakt:<key>`) and the
  undo items of bulk runs.
- How: same key, same description, path and content (`data`) → unchanged. Otherwise the record with
  the same content among the new records of the same description and file; identical contents are
  paired in ID order and only when both cases hold the same number of them. An older duplicate
  deleted name (ADR 0064 addendum 2026-11-27) is also looked up under its new path, there by its
  unchanged `source_ref`. Moves are applied through placeholders, so chains and swaps of keys never
  collide; a tag or bookmark that already exists at the new key stays once and the other is
  dropped with a log entry naming it (`tag.migrate.drop`, `bookmark.migrate.drop`,
  `relation.migrate.drop`).
- Logged: every moved key (`key.migrate`, target the old key, detail the new key and whether it was
  found by content or path), every key that stays (`key.migrate.unmatched`: not found;
  `key.migrate.kept`: the key still exists with another content) and a summary
  (`key.migrate.summary`). Nothing is deleted: what is not found stays on its old key and is reported
  (run progress, warnings of the index build).
- Once: `meta.key_migration:<old case SHA-256>` (for a case index: of its `sources`) marks the old
  case as done. Without it a later plan could take the new keys for keys of the old case (a new key
  can equal the old key of another record, as in the swap above). A run where every key stayed logs
  nothing.

A sidecar that the run does not hand over (own `--notes` path, bound to another case file) stays
as it is, as for `a:` targets.

Tests: `extract::sqlite` (`scalar_subquery_aggregates_keep_the_rowid`,
`row_count_check_catches_unknown_outer_aggregates`, `rowid_comes_from_the_table_of_the_key_column`,
`rows_without_rowid_are_referenced_by_their_key`), `sqlite_history`
(`rows_without_rowid_are_recovered_by_key`), `notes::keymove` (moves incl. swap, duplicates, relation
curation, list hits, unmatched/kept, run once; equal contents; renamed paths), engine
`tests/key_moves.rs` (re-run of a case written with old keys), viewer `tests/fall.rs`
(`annotations_follow_a_reprocessed_exhibit`).
## Addendum 2026-11-27: replacing a case file with a run on a different image

Tags and comments hang on `record_key`, which does not depend on the image: a rerun into the same
folder from a *different* image kept them silently, now attached to another device's records.
Before the sidecar is handed over (`notes::before_replace`), the old run report's image identity is
compared with the new run (`flown6_engine::image_identity_differs`): the hashes an E01/AFF4 stores
decide when both sides have them (a copy of the same container elsewhere is the same image);
otherwise the canonical path and, where known, the image kind.

- CLI: `flowN6 run --overwrite` refuses such a replacement before anything is read (exit 1);
  `--replace-different-image` confirms it. The engine checks again with the kind once the image is
  open (`RunOptions::allow_different_image`).
- FLOW Process answers `409` with code `different_image` and asks **Replace with a different image –
  keep tags and comments?**; only then the run is submitted with `replaceDifferentImage`.
- Every replacement of a case file with a sidecar writes the activity entry `case.replace` (target:
  the case file; detail: case-file SHA-256 old → new, image old → new, prefixed "different image" when
  it applies).

Tests: `flown6-engine` `image_identity::same_or_different_image`, CLI
`core_commands::run_on_a_different_image_needs_confirmation`, `flown6-view`
`launcher::run_open_close_and_overwrite_protection`.
