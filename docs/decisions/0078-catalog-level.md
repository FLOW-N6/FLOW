# ADR 0078: Catalog level – what a description needs from the engine

Status: accepted, implemented (2026-11-21) · extends: 0001 (description format), 0060 (local
descriptions), 0062 (portable defaults)

## Context

Description files (`catalog/descriptions/**/*.yaml`) and the engine change at different speeds.
Most new descriptions only use what the engine already offers (610 of 908 are plain `sqlite`);
some use a capability that was added at the same time (a new `source.kind`, a new `decode` step,
a new option).

Two things were missing:

1. **Nothing in a file said what it needs.** All files carry `schema: 1`, and that number never
   moved although the schema gained many capabilities since.
2. **One unknown file broke the whole catalog.** `Catalog::load` is all-or-nothing. An older FLOW
   that meets a single newer description (portable copy with a newer catalog, a case passed on,
   a proposal from FLOW Identify, a description shared by another lab) refused to run at all.

A per-file engine version was rejected: it would have to be raised in every file on every engine
release, and engine releases are mostly bug fixes that change nothing for descriptions.

## Decision

### Catalog level

- The engine supports one **catalog level**, a whole number (`flown6_catalog::CATALOG_LEVEL`).
  It starts at **1** = everything the schema offers on 2026-11-21.
- The level rises **only** when the description schema gains a capability that a description can
  use (new source kind, decode step, cipher, option, field property …). Bug fixes, performance
  work and changes in the viewer do not change it.
- A description file declares the level it needs with the optional top-level field
  **`requires: <n>`**. Without the field the file needs level 1. All 908 existing files stay as
  they are.
- `requires` is a **minimum**: a file written for level 2 runs on every engine with level 2 or
  higher. A new engine level therefore never touches an existing file.

### The level is computed, not estimated

- `flown6_catalog::level::FEATURES` lists every capability added after level 1: name, level since
  which it exists, and a function that tells whether a description uses it.
  `required_level(description)` is the highest level of all capabilities it uses (at least 1).
- `flowN6 validate` (and with it the catalog CI) checks that `requires` is exactly that level:
  - too low or missing → error (an older FLOW would fail on the file instead of skipping it);
  - higher than needed → error (an older FLOW would skip a file it could read);
  - `requires: 1` → error (redundant, leave the field out);
  - higher than the level of this FLOW → error ("update FLOW").
- `flowN6 validate --fix-requires` writes the computed level into the files (inserts, changes or
  removes the line `requires:` below `schema:`; the rest of the file stays byte for byte).
- The field still has to be in the file: an older engine does not know the newer capabilities
  and cannot compute the level itself.

### Guard against forgetting

A unit test hashes `catalog/schema/description.v1.json` (line endings normalized) and compares it
with the hash recorded for the current level (`level::SCHEMA_SHA256`). When the schema changes the
test fails with the instruction: if the change adds something a description can use, raise
`CATALOG_LEVEL` and add an entry to `FEATURES`; otherwise only update the hash.

Changes of engine behaviour without a schema change (same option, new meaning) are not covered by
the guard. They must not happen silently anyway: a new meaning gets a new option.

### Loading: skip instead of abort

- The loader reads `schema` and `requires` from the raw YAML **before** the schema check and the
  typed parse, because a newer file may contain fields this engine does not know.
- A file with `requires` above `CATALOG_LEVEL`, or with `schema` above 1, is **skipped**:
  `Catalog::skipped` lists id, file, needed level and sha256. Everything else loads as before;
  a broken file (invalid YAML, wrong SQL, unknown field without `requires`) still aborts loading.
- Loading a single file (`load_file`, used by `validate`, `contribute`, `verify`, sharing) returns
  the new error `CatalogError::TooNew` with a clear message instead of a list of schema errors.
- Local descriptions (ADR 0060) are loaded the same way; their skipped files are added to the list.

### In the case

- `meta.catalog_level`: the level of the engine that ran.
- `meta.skipped_descriptions`: JSON list `[{id, requires, sha256}]`, only when something was
  skipped. The run log names them ("Skipped (need a newer FLOW): …").
- The case index of a fall carries the list per exhibit (`sources[].skippedDescriptions`).
- FLOW Explore shows a row **"Skipped descriptions"** in the case details (count, ids as tooltip)
  when the list is not empty, so that a missing artifact type is not mistaken for "not on the
  device".
- `flowN6 version` prints the catalog level.

### Breaking changes

`schema: 2` is reserved for changes that alter the meaning of existing fields. It needs a
migration tool and its own ADR. An engine that only knows schema 1 skips such files (see above).

## Consequences

- An older FLOW keeps working with a newer catalog and says what it left out.
- Moving the catalog into a separate repository later needs no paired pull requests: the catalog
  states what it needs, the engine states what it offers.
- Contributors do not maintain the field by hand; `--fix-requires` sets it, CI checks it.
- FLOW versions released before this ADR do not know `requires` and reject files that carry it
  (unknown field). Such files only appear from level 2 on and use a capability those versions do
  not have anyway, so nothing that worked stops working.

## Addendum 2026-11-27: level 5

Catalog level **5** ([ADR 0088](0088-raw-values-wal-origin-local-times.md) addendum, case schema
12) adds three field attributes: `tz: local` (zone-less local time, marked per record), `raw:
<column>` (the untouched source value as raw value) and `magnitude: <reason>` (documented
unit-by-magnitude exception). An engine of level 4 would read `tz: local` as the name of a zone
field and fail every row, and rejects the two unknown attributes, so descriptions using them
declare `requires: 5` (set with `flowN6 validate --fix-requires`).
## Addendum 2026-11-27: level 5 – whose positions a map shows (geo-rel G2)

`views.map.subject: device | other` (default `other`) says whether the points of a description
are positions of the device (its owner) – location history, fitness and track recordings,
visits, cached fixes – or something else: locations shared by other people, searches, saved or
labelled places, cell towers, access points, Find My items. Tracks, daily routes, stops,
meetings, exported tracks and the device ↔ place facts of the relations are built only from
`device` points; all points stay on the map. The field is a new capability (an older engine
rejects the unknown field), so `CATALOG_LEVEL` is **5** with the feature `views.map.subject`;
the 14 descriptions that set `subject: device` carry `requires: 5`.
