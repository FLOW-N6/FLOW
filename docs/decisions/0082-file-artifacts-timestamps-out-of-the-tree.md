# ADR 0082: "File artifacts" – the file system timestamps leave the data tree

Status: accepted, implemented (2026-11-25) · extends: 0018 (media and documents in their groups),
0022 (file system view), 0031 (subcategories)

## Context

The data tree had "Technical › File system". It held three different things under one name:

1. `<platform>/filesystem/timestamps`: one row per file of the image (path, size, MACB times).
2. Journals and traces of the file system: USN journal, FSEvents, recycle bin.
3. File lists kept by apps and cloud services (Google Drive, iCloud Drive, OneDrive, backup
   snapshots, file managers, vault apps) – files that are often not in the image at all.

The first repeats the file system view (rail button "File system"), which shows the same files
as a tree with the same times. With one row per file it also outnumbered everything else in the
category by orders of magnitude, so the journals and app file lists were hard to find. The name
"File system" twice in the UI, for a view and for a category, added to the confusion.

## Decision

- The category keeps its key `filesystem` (description files, case files and the canonical layer
  are unchanged). Its label is **"File artifacts"** (German "Datei Artefakte").
- The descriptions over all files with the category `filesystem` (`app.package: filesystem`,
  i.e. the timestamps) are **hidden** (`Description::hidden`, `hidden` in `/api/meta`):
  - not listed in the data tree, the command palette or the report's display settings;
  - not part of a category scope (`category=filesystem`) or group scope (`group=technical`), so
    the counters of "File artifacts" and "Technical" match the lists behind them.
- Their records are still written and stay reachable: in "All" (and with that in the search and
  in "Each file once", where they stand for files that no other collection shows), in the
  timeline, by a direct selection of the description (`description=…`, links, agent results)
  and in "Show in file system".
- The rule is the same in the server (`flown6-query`) and in the sql.js adapter of the HTML
  export (`scopeIds`).

## Relation to the canonical data layer

The canonical layer knows `hidden` for a collection (§3.1): still queryable, not in the rail and
in no category list; the timeline contains it. A projection sets `hidden` for the timestamp
collections. One difference is deliberate: the viewer keeps them in "All" (the canonical list
does that with `hiddenCollections=include`), because the search over file names would otherwise
miss every file that has no other record.

## Consequences

- "Technical" and "File artifacts" show far smaller numbers than before; no data is lost and no
  case has to be processed again (the rule is applied when reading).
- An HTML export made before this change keeps the old behaviour (its page is frozen).
- A timestamp record that carries a tag appears in the report under "File artifacts".
