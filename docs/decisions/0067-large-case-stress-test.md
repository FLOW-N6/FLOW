# 0067 – Very large falls: optional derived tables, faster fall index

Date: 2026-11-15 · Status: accepted

## Context

A large multi-exhibit fall (~77 exhibits, 26.7 M records, 44 M timeline events, 12.5 M source files, 1.2 M
media; 43 GB index on a USB SSD, viewer running on Windows) showed
defects that synthetic benchmarks (`tools/perfgen`) never reached: opening took 49 s, the category
tree 65 s, full-text search with the default filters (`dedupe`, `fileOnce`) 80–120 s, sorting by path
36–45 s on every request, and the file view never finished while the process grew to 65 GB. Building
the index took 41 min. Measurements and the full list are in `docs/performance.md`.

The canonical data layer (§5) allows precomputed derived structures as long as the UI works without
them.

## Decision

New **optional** derived structures, written by `CaseWriter::finish` (`flown6_case::derived::build`)
and by the fall index (per exhibit, appended indexes recompute them for kept exhibits). No schema
version bump: the viewer checks for their presence and falls back to live queries.

| Structure | Content | Used for |
|---|---|---|
| `media_sets(source, description_id, dup, mimes, n)` | records with linked media per set of MIME types | kind/group counts of the tree without filters |
| `file_once(artifact_id, mask, t)` | records hidden by "each file once" without other filters (bit 1 plain, bit 2 with `dedupe`), time in ms | default list as a key lookup; exact `total` and histogram |
| `meta.source_files_count`, `meta.media_count` | counts at write time | `meta` without counting millions of rows |
| index `media_files` (partial) | media that are whole source files | file view without reading thumbnails |
| `path_ranks(id, rank)`, `meta.path_empty_from` | rank of each source file in path order | sort by path without sorting all paths in the viewer |

The rank rule of "each file once" moved to `flown6_catalog::Description::file_rank` so writer and
viewer share it.

Fall index build: one hashing thread (instead of one per exhibit), memory-mapped reads, 16 KiB pages
(`FLOWN6_FALL_PAGE_SIZE` overrides), timeline events staged and inserted once in key order.

Viewer: request timing (`FLOWN6_TIMING`) and slow-SQL tracing (`FLOWN6_SQL_TRACE`), the file view as an
in-memory folder tree with per-folder totals, path sort via precomputed ranks warmed up in the
background, several query-plan fixes (see `docs/performance.md`).

Deep pages of time-sorted lists use seek anchors (`flown6_view::anchors`): one background pass per
large list (≥ 200 000 rows) keeps the sort key of every 8192nd row in memory; a page starts at the
nearest anchor instead of `OFFSET` over millions of index entries. Nothing is stored in the case.

File view of a fall shows first what the user sees: the exhibits at once, an exhibit from the case
index at once (`pending: true` in `/api/files`), while the case index or the exhibit's image is
read in the background; the UI polls and replaces preliminary listings. Only the opened exhibit's
image is enumerated.

## Consequences

- Index build 41 → 26 min, peak memory 3.0 → 4.6 GB (event sort).
- Older case files and fall indexes keep working; they get the fast paths after reprocessing or
  `flowN6 fall index --rebuild`.
- With the table present, `total` and the histogram of the default list no longer count records that
  "each file once" hides (before: empty pages at the end of the list). Without it the old behaviour
  stays, because counting live would take minutes on large cases.
- Deep pages of the default list: 46–56 s → 30–190 ms once the anchors exist (the first page of a
  large list starts them).
- A preliminary exhibit listing lacks files that no description read; it is replaced once the
  image is read (42 s for 525 k entries from an E01).
- First calls on cold storage: the record detail defers the raw source in a fall (it needs the
  exhibit's image); "merge duplicates" in timeline, lanes and histogram subtracts the duplicates'
  events and times (read once) from precomputed counts; background work waits until no slow
  request ran for a moment. `flowN6 fall index` adds `path_ranks` to an up-to-date older index.
- Content index (optional, off by default): an FTS5 trigram index `artifacts_trigram`
  (`detail=none`, external content `artifacts`) with `meta.content_index_upto`. The switch is
  `contentIndex` in `fall.json`, set in FLOW or with `flowN6 fall index --content-index on|off`;
  the index is added in chunks to an existing case index (resumable, a reading viewer waits at
  most one chunk), appended with new exhibits and removed (plus `VACUUM`) when switched off. The
  viewer uses it only when complete: the trigrams of the value as `MATCH` (a superset, also for
  case beyond ASCII), then the usual `LIKE`, so results are identical (test against the scan).
  It is not part of the content hash. Cost on the 26.7 M record case: 64 min, +8.6 GB; the
  content filter's first call drops from 27 s to 0.2–1.7 s; the checked hit IDs are kept per
  value in the viewer, so repeated calls stay at ~0.2 s, and the timeline starts from them (up
  to 50 000 hits; 2.4–5.6 s → 0.16–0.3 s).
- Raw data of single files in a fall come from a light opening of the exhibit's image (without
  shadow copies and images inside it: 5 s instead of 59 s on the largest E01); paths not found
  there open it fully. A record click starts the light opening in the background.

## Addendum 2026-11-17: content index by default for large cases

Without the content index the content filter's first call took about 1.3 s on a 3.7 M record
case (all record data read). The content index is therefore built by default from
1,000,000 records on (`flown6_case::derived::CONTENT_INDEX_AUTO_MIN`, counted as the highest
record ID); smaller cases keep the previous behaviour (no index).

- Setting, three states: explicitly on, explicitly off, automatic (default). In `fall.json`
  `contentIndex` is `true`, `false` or missing (automatic; older files without the field so
  become automatic, `true` stays on). `flowN6 fall index --content-index on|off|auto`; the
  launcher endpoint takes `on: true|false|null` and reports the effective `on` plus `auto`.
- Single cases: `flowN6 run --content-index on|off|auto` (default `auto`), FLOW Processing
  `contentIndex` (missing = automatic), engine `RunOptions::content_index`, written by
  `CaseWriter::finish` after the full-text index (deterministic: it depends only on the records).
- Where the decision is made: `Fall::content_index_wanted` (index build and
  `Fall::complete_index`) and `CaseWriter::finish_with`. An up-to-date index is not extended on
  merely opening it in the viewer; `flowN6 fall index` (or the switch in FLOW) completes it.
- Cost stays as measured above (roughly the record data again in space; about 2–3 min per million
  records to build).

## Addendum 2026-11-27: content index of runs into a case

A FLOW Process run into a case with exhibits no longer builds the content index of the exhibit's
case file (unless `contentIndex` is explicitly on): the case index builds its own content index from
the records of all exhibits, so the exhibit's one was work nobody read and made the run finish
later. Single case files keep the setting (automatic from 1,000,000 records, built in the run,
cancellable within about a second). The case index's content parts are still written in the same
parallel pass as its full-text index when the index is built after the run: deferring them would
force one more sequential pass over every record afterwards (see the append note above). Opening an
exhibit's case file on its own then uses the content filter without index (slower).

Test: `flown6-view` `processing::tests::content_index_of_runs_into_a_case`.
## Addendum 2026-11-27: content column on values; unsearchable searches

- **Values, not field names.** The filter of the column "Content" (`f.summary`) matched the raw
  JSON text of `artifacts.data`, so `message_type` hit every message that has such a field and
  `url` every browser record. It now matches only values: some atom of `json_tree(a.data)` (any
  depth; `true`/`false` as in the JSON text) contains the text (`LIKE`, case-insensitive for
  ASCII, wildcards literal). The cheap `LIKE` over the whole text and the trigram content index
  still narrow the candidates first where they are a superset, i.e. unless JSON escapes one of
  the characters (quote, backslash, control characters); then only the values are checked.
  Kept hits of the content index (`content_hits`) are checked the same way. No format change;
  the sql.js adapter of the HTML export uses the same SQL (`SUMMARY_VALUES`).
- **Filter only.** "Content" shows a summary put together for display, while the stored form is
  the raw record (field order and names), so sorting on it was misleading. The column is no
  longer sortable (`sort=summary.*` keeps the default order, server and sql.js adapter; the
  header is no button and says why) until a stored summary column comes with a later schema.
- **Searches with nothing searchable.** The full text (FTS5 `unicode61`) indexes letters and
  digits; a search of emoji or punctuation alone produced no search clause, so the unfiltered
  list was shown as if it were the result. The viewer now tells such a search
  (`search.ts::searchable`, the same word rule as `query::fts_query`) and does not apply it: it
  is not sent, not counted as an active filter, not highlighted, and a one-line note under the
  search box says "Nothing searchable in “…”: the full text indexes letters and digits; use the
  Content column filter for symbols".
## Addendum 2026-11-27: checking the hits at the same time

The candidates of a content index kept in several files (case index, ADR 0083) are looked up in
each file at the same time, and from 4,096 candidates on they are checked with `LIKE` in
sections on up to 8 read-only connections (the case file mapped into memory). The hits are the
same, kept as before up to 500,000 per value; past that limit every section stops at once and
the query checks the candidates itself as before. A viewer opened with `ViewOptions.live` (the
reference of the equivalence tests) no longer uses the content index, so the tests compare the
indexed filter with a `LIKE` scan over every record, also on a case index with several content
files. Numbers in [performance](../performance.md#status-27-november-2026-first-clicks-on-a-large-case).
