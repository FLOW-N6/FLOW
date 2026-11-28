# 0011 – Multiple app versions: `source.variants`

Date: 2026-10-30 · Status: accepted, not yet checked against real files

## Context

A description ran against every file its `path_glob` matched. `app.versions` controls nothing and was empty in
317 of 318 descriptions. If the query did not fit, there was a generic file error and no
artifacts; in the report this looked like a corrupted file. Older structures existed only as a comment in
the file. One case is `assets`: the query used `ZIMPORTEDBYBUNDLEIDENTIFIER`, which according to iLEAPP only
appears from iOS 15 on, although the description named iOS 14.

## Decision

- **One file per artifact, with variants inside.** The first matching one applies. A second file per structure would
  have produced false alarms on every run, and duplicate artifacts when both queries matched.
- **Selection by content, not by version.** The app version often cannot be determined, and not every
  update changes the structure. `versions` on a variant only documents evidence.
- **SQLite:** `requires` (table → columns) and the query must fit the schema. A look at the schema
  suffices, no buffering.
- **Tree and binary sources:** `requires` are paths as in `from`; each must occur in at least one row,
  because Protobuf fields and keys are optional. Whether it fits only shows in the rows, so they are
  buffered. The files are in memory anyway (except LevelDB, which stays small in practice).
- **`map` instead of `from` per variant.** Like `AS` in SQL: the row gets the name, `fields` stay the same for all
  variants, and with them Viewer, export and ground truth. The source panel shows the file without `map`.
- **Separate state "structure not covered"**, also without variants on `no such column/table`. For SQLite
  with tables and columns, so that FLOW Identify can build the variant. Names only, no content. The rule
  corresponds to Q5 of the canonical data layer: gaps are reported, never silently skipped.
- **New table `description_files` (schema 3)** instead of a column on `artifacts`: a file that is not covered
  has no artifacts, and `artifacts.data` stays unchanged. Rows exist only for a variant or a gap,
  not for millions of files from the file-system descriptions.
- **`validate`** requires one fixture per variant and, for SQLite, checks that every field gets its column.
  Otherwise a `nullable` field would silently be NULL everywhere.

## Consequences

Descriptions without variants remain valid. Older Viewers reject schema 3, new ones read older cases. If
no variant yields a row, the file counts as empty; a `path` that no longer matches anything after a change
therefore goes unnoticed. `assets` is the first converted description, others follow step by step.
