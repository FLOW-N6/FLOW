# ADR 0069: Folder filter in "Data", file system view stays

Status: accepted, implemented (2026-11-16)

## Context

The Viewer has two separate worlds:

- **Data** (rail button "Data"): records, filtered by the filter panel (categories, sources,
  tags, comments, deleted/carved, list matching, column filters). Timeline, map, relations and
  reports use the same filter parameters (`flown6-view/src/query.rs`, mirrored in the sql.js
  adapter).
- **File system** (rail button "File system", `DirTreePanel` + `views/FilesView.tsx`): an
  explorer over the file list (`flown6-view/src/files.rs`, versions stacked per ADR 0064). It
  ignores every data filter; its only filter is "path contains …" below the current folder.

Investigators therefore cannot ask "all images below `DCIM/` that are tagged relevant", "all
messages read from files below the WhatsApp container", or "everything except `Windows/WinSxS/`".
The only bridge is "Show in file system" (record → folder), not the other way round.

Two UI options were considered:

1. **Tabs in the filter panel** ("Categories | Filter | File system"), combinable with each other.
2. **The file system as a further collapsible section** of the filter panel, like "Tags" or
   "Deleted".

Tabs hide state: a folder filter set in a tab that is not visible is easily forgotten, and the
investigator sees 200 hits without noticing why. For forensic work every active restriction must
stay visible. The explorer is also a different task (browsing a folder: subfolders as rows, files
without records, versions, slack) from filtering records, and investigators expect it as its own
view.

## Decision

### 1. UI

- **The rail button "File system" stays** as the explorer (unchanged). Folder rows in the tree and
  in the table get a context menu entry **"Filter data by this folder"**: sets the folder filter
  (below) to this folder and switches to "Data". The existing "Show in file system" remains the
  opposite direction.
- **No tabs.** The filter panel gets a new section **"Folder"** between "Sources" and "Tags",
  built like the other sections (`Section` in `FilterPanel.tsx`: title, summary, active dot,
  reset). Its body reuses the `DirTree` component in a *select* mode:
  - a click on a folder name selects it (filter), Ctrl/Cmd+click adds or removes further folders
    (OR);
  - switch **"Include subfolders"** (default on);
  - switch **"Include / Exclude"** (default include): exclude = "everything except below these
    folders";
  - when open, the section takes the remaining height of the panel with its own scroll; when
    closed, its summary shows the chosen folder(s) (last path segment, full path as tooltip,
    "+2" for more).
- The folder filter appears in **"Active filters"** like every other filter, each folder as its
  own removable entry. The header of the data table shows the folder as a chip next to the scope
  title, so a set folder filter is visible even with the panel closed.
- **Counts in the tree of the section, two numbers:**
  - the static **file count** of the explorer (computed once in memory by `files.rs`), shown
    immediately and at no cost;
  - when other filters are active, the **number of matching records** per folder. It needs a
    grouping query over the filtered records on every filter change (thousands of rows are cheap,
    "all media" in a large case means millions of rows). Therefore it is only fetched for the
    expanded level that is currently visible
    (`GET /api/folders/counts?parent=…&<filters>`: group the matching records by
    `source_file_id`, map to the child folders in memory), in the background, with a time budget
    of 1.5 s per request (then "…"), capped at 100 000 ("100 000+", like the filtered counts of
    the canonical data layer), and aborted when a filter changes. Folders without a hit are greyed
    out, not hidden, so the tree does not jump while filtering. Until the new number arrives, the
    previous one stays visible but greyed out.
- The category counts (`navigation-counts`) respect the folder filter, like every other filter.

### 2. Semantics

A record matches the folder filter if **the file it was read from** (`artifacts.source_file_id` →
`source_files.path`) lies in the folder (direct) or below it (with subfolders).

- **Databases and logs:** a chat message read from `…/msgstore.db` lies in the folder of
  `msgstore.db`. An attachment record lies in the folder of the attachment file. "Messages whose
  attachment comes from folder X" is not covered (open point 2).
- **Versions (ADR 0064):** the filter works on the *displayed* (original) path. A folder includes
  its deleted files, shadow-copy versions and earlier states (`[deleted]/<state>/<path>`, also with
  a prefix like `p2/[deleted]/…`), as the folder in the Imager takes all versions by default.
  Narrowing to current or deleted is done by the existing "Deleted" section; both combine with AND.
- **Carved files** have no original path; they match only the pseudo-folder `[carved]/` as shown
  in the tree.
- **Records without a source file** never match an include filter and always match an exclude
  filter.
- **Several exhibits** (`fall.index.db`, merged cases): paths start with the exhibit prefix, the
  tree's top level is the exhibits. Folder filter and "Sources" combine with AND.
- Combination with all other filters: AND. Several folders among each other: OR (include) or
  "none of them" (exclude).

### 3. API (Viewer and canonical data layer)

New optional list parameters, valid wherever record filters are valid (list, category counts,
timeline, map, conversations, relations, CSV export, agent search):

| Parameter | Value | Default |
|---|---|---|
| `folders` | JSON array of displayed folder paths, e.g. `["p1/Users/anna/DCIM"]` | – (no filter) |
| `foldersMode` | `include` \| `exclude` | `include` |
| `foldersRecursive` | `1` \| `0` | `1` |

JSON because paths may contain commas. This is an **additive extension**: records and their fields
do not change, so data in the Viewer stays compatible with `canonical-data-layer.md`. That
document gets a new row in the parameter table under "Umfang" (scope). Its record field `path`
(absolute file on the host, section 4.6) is a different thing and is not used by this filter.

The folder filter is part of the shared filter state (`baseQuery`) like the other filters, so
every view and the CSV export of the table apply it. Reports are built from tags, not from
filters, and are not affected. (The viewer has no URL state or saved views; the proposal assumed
otherwise.)

### 4. Query and performance

Target: a folder filter must not make a list query slower than the current filters at 26.7 M
records (large case, ADR 0067).

**No new index.** The proposal was an index `artifacts_file ON artifacts(source_file_id, ts)`
(schema 10). The derived table `segments` (schema 5) already holds, per description and source
file, the gapless ID range of its records (`min_id..max_id`, `n`). A folder therefore becomes record
ID ranges, which drive the query like the exhibit ranges of the "Sources" filter. No schema change,
no extra build time or disk space, and older cases (schema ≥ 5) get the fast path too.

`crate::folders` (`flown6-view/src/folders.rs`):

- **Folder → rows:** the file index of the file system view (`files::CaseIndex`, already in memory
  for the tree) gives the rows of the displayed folder: with subfolders one contiguous row range
  (rows are in the order of the stacked view), without subfolders the rows of its direct files.
  This is exactly what the explorer shows, including versions (ADR 0064) and `[carved]/`.
- **Rows → record ranges:** one pass over `segments` (source file → row via a lazily built inverse,
  O(1)); ranges sorted and merged. Kept per selection (16 selections).
- **SQL by size:** one range or more than 1/20 of the case: `a.id BETWEEN …` (with `+a.id` for
  the large share, as for `sources`); several ranges and at most 500 000 records, or the timeline
  with at most 50 000: the ID list as `a.id IN (SELECT value FROM json_each(?))` – literally the
  clause of the content hits, so it drives the query and the sparse event path applies (with
  several `BETWEEN … OR …` SQLite walks the time index instead: 11 s for 28 hits on the large
  case); otherwise up to 64 `BETWEEN` terms, beyond that the SQL function
  `flown6_folder(set, a.id)` (registered on every pool connection, binary search over the kept
  ranges, looked up once per statement). Exclude uses `NOT` of the same.
- **Split queries** (`scan_plan`) only cover the folder's ID ranges (or what lies outside them);
  large spread selections (> 500 000 records) read pages in parallel sections over them.
- **"Each file once"** stays precomputed (`file_once`): a folder, like an exhibit of "Sources",
  holds for all views of a file alike, so both clauses come after it. Counts: jobs in the ranges
  (`segments`) minus the duplicates and hidden views there.
- **Without `segments`** (schema < 5) or with a job that has gaps: `+a.source_file_id IN
  (json_each(<source file IDs>))`.
- **Conversations:** via `t.first_id` (the first message's record ID).
- **Errors** (index cancelled by the time budget, case not ready) make the query fail with a
  message (`flown6_fail`) instead of returning an empty result.
- **Counts per folder** (`GET /api/folders/counts`): streams the source file ID of every matching
  record below `parent` and maps it to the subfolder via the row ranges (no grouping query);
  interrupted after 1.5 s (`complete: false`).
- `FLOWN6_FOLDER_SQL=ids|function|files` forces one SQL variant (tests, measurements).

The sql.js adapter (HTML export) compares the source file IDs of the stacked file list directly
(`Catalog.folderFiles`); `web/scripts/compare.mjs` checks both adapters for identical results.

## Consequences

- Folder, category and filters combine freely; the explorer stays for browsing.
- No new index, no schema change: case files from schema 5 on are fast without rebuilding.
- The first folder filter of a session waits for the file index of the file system view (built in
  the background; 12.5 M files about 10 s on the large case) if it is not built yet.
- New strings in all 25 languages plus a help entry (ADR 0066).

## Open points

1. Measured on the large case (26.7 M records, 2026-11-17, warm, with "Merge duplicates" and
   "Each file once"): folder of 28 records 0.26 s, 132 k 0.5 s, 265 k 0.7 s, 1 M 1.6 s, exclude
   0.2 s, with full text 0.3 s, categories 0.9–1.8 s, events of 132 k records 4 s; 1 M records
   0.85 s and three exhibits as folders 1.4 s with the parallel sections. Folder counts with a
   selective filter 0.05–0.4 s; with "only deleted" over a 650 k folder the 1.5 s budget runs out
   ("…"). "Sources" after "Each file once": one exhibit 7.3 → 0.8 s, two 1.3 s (before: time
   limit). Open: events of large folders (> 50 000 records); an exhibit without an ID range in
   "Sources" is matched by path (15 s, also without "Each file once").
2. Option "records whose attachments come from this folder" (via `ParentRecordKey`).
3. Folder filter as a tool parameter of the agent search (ADR 0045).
4. "Filter data by this folder" keeps the current category scope (decided); the chip in the top
   bar shows the folder.
