# ADR 0089: Own importers – description files of the user, tables, time patterns

Status: accepted, implemented (2026-11-26) · extends: 0060 (local catalog), 0062 (files next to
the program), 0078 (catalog level), 0085 (exports)

## Context

Users of FLOW need data of their own organisation in a case: time tracking, door access, phone
system call records, ticket systems, ERP exports. These formats are not in the official catalog
and never will be. Until now the only way was the contribution flow of ADR 0060 (FLOW Identify,
local catalog with verification) or a change to the catalog. The goal: a user adds an importer
next to the program, without changing FLOW, and Process uses it.

Most such data are tables (CSV from Excel, `.xlsx`), JSON or XML, with dates in local layouts
(`19.10.2026 08:00`). JSON and XML were already readable; tables and free time layouts were not.

## Decision

1. **Importers are description files, not code.** The engine stays deterministic and description
   files are never executed (implementation guide, rule 7). Executable plugins (scripts, external
   programs, WASM) are not part of this step; if they are ever needed, as a separate decision with
   the program's hash in the case and the network guard.
2. **Folders, loaded for every run** (CLI `run`, FLOW Process): `importer/` next to the program,
   `importer/` in the configuration folder, the folders of `FLOWN6_IMPORTERS`. Every `*.yaml` /
   `*.yml` up to four levels deep, at most 2000 files, hidden folders and symlinks skipped.
   **Never from the evidence or the case** – a prepared exhibit must not bring an importer.
   `flowN6 run --no-importers` (or `FLOWN6_NO_IMPORTERS`) leaves them out.
3. **Less to write.** Missing fields get defaults (`schema`, `version`, `platform: windows`,
   `category: other`, `app.package: custom.<subfolder>`, empty `fixtures`/`ground_truth`, `id`
   from package and file name). The package must start with `custom.`, the id with
   `<platform>/<package>/`: own importers never collide with or replace official descriptions.
   Otherwise the same checks as for the catalog (schema, field rules). A file that does not load
   is reported (run log, `importer list`) and left out; the run goes on.
4. **Platform neutral**, like exports (ADR 0085): they run on every image and every platform
   choice in Process.
5. **Marked in the case.** As for local descriptions: full YAML copy and SHA-256 in
   `descriptions`, entry in `meta.local_descriptions` with status `custom`; the viewer shows
   "Own importer" (record badge, mark in the navigation).
6. **New source kind `table`**: CSV/TSV/XLSX. Format detected (ZIP = workbook; text: most frequent
   delimiter of the first line outside quotes) or forced with `layout`; encoding BOM → UTF-8 →
   Windows-1252; header row with unique names; `table` names the sheet, `rows: no_header`. The
   workbook reader is our own (zip + quick-xml, already in the tree) – `calamine` would have added
   a second zip version and zopfli. CSV via the `csv` crate (Unlicense/MIT).
7. **New time format `pattern`** with a field `pattern` (`%Y %y %m %d %H %I %M %S %f %p %b %z`),
   shared by catalog check and engine (`flown6_catalog::pattern`). Usable in every description.
8. **`flowN6 importer list`** (folders, loaded, errors) and **`flowN6 importer test <yaml> <file
   or folder>`** (rows, conversion errors, whether the glob matches) for trying an importer before
   a run.
9. **Catalog level 3** (ADR 0078): `kind: table` and `format: pattern`.

## Consequences

- An organisation can ship a portable FLOW with its importers in `importer/`.
- Records of own importers are ordinary records of the canonical data layer; their origin is
  visible (status `custom`, YAML in the case).
- Documentation: `docs/importer.md`, examples with data in `docs/examples/importer/`.

## Checked

- Unit tests: defaults and ids, invalid and foreign-package files reported, status `custom` in
  `local_descriptions`; time patterns (German, US 12-hour, offsets, month names, errors); tables
  (Windows-1252 semicolon CSV with quoted line breaks, BOM/TSV, header names, workbook with shared
  and rich strings, sheet by name, booleans, gaps).
- `flowN6 importer test` on the four examples (CSV, XLSX, JSON, XML) and a full `run` with the
  examples in an importer folder: all records, status `custom` in the case.
- Not checked: very large tables (read into memory up to 512 MiB), `.xls` (old binary Excel; not
  supported), formulas (the cached value is read), Excel date styles without `format: ole_date`.

## Open

- `.xls`, `.ods`; streaming for very large CSV files.
- An editor in the app that writes an importer from an example file (columns → fields).
- Executable importers (see decision 1).

## Addendum 2026-12-26: 1904 date system of Excel

Workbooks from older Excel for Mac count days from 1904-01-01 (`workbookPr/@date1904` in
`xl/workbook.xml`). FLOW ignored the flag, so their dates were 1462 days (four years and a day) too
early. The flag is now read, and `format: ole_date` counts such a workbook from 1904. The number in
the source row stays as it is in the file; the row carries `$date1904: true`, and the run report has a
note for the file. Only fields declared as `ole_date` are shifted, never amounts or other numbers.
`.xlsx`/`.xlsm` are the only workbooks `kind: table` reads; `.xls` (DATEMODE) and `.xlsb`, which have
the same flag, are still not supported.
