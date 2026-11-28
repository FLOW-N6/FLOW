# Large cases: measurement method and numbers

How fast FLOW Explore and FLOW Process are with millions of artifacts, how it is measured and what the
changes from [ADR 0013](decisions/0013-derived-structures-and-viewer-performance.md) have
achieved.

## Test case

`tools/perfgen/gen.py` generates a synthetic Android FFS directory that the real description files
of the catalog match (schemas from the fixtures, invented contents, deterministic):

```sh
python3 tools/perfgen/gen.py /tmp/perf/img            # --scale 0.1 for a small case
flowN6 run --image /tmp/perf/img --catalog catalog --out /tmp/perf/case.db --overwrite
```

| Source | Contents | Artifacts |
|---|---|---|
| WhatsApp `msgstore.db`, `wa.db` | 1.2 M messages in 6,000 chats (skewed distribution, largest 36,000), receive time as a second time field, 3,000 images in the image, 60,000 locations, 20,000 calls, 20,000 contacts | 1.32 M |
| Chrome `History` | 300,000 URLs, 1.5 M visits, 50,000 search terms, 2,000 downloads | 1.85 M |
| Example Chat | 200,000 messages in 500 chats | 0.2 M |
| File system descriptions | 3,000 media files | 6,000 |

In total 3,358,004 artifacts, 6,500 conversations, 4,105,430 timeline events; case file 2.2 GB
(schema 4) or 2.5 GB (schema 5).

## Method

- Machine: 32 cores, 46 GB RAM, Linux, data in the page cache (warm).
- `node tools/perfgen/bench.mjs http://127.0.0.1:<port>` measures each request three times: first run and
  median of the two others (caches and ETag do not apply then, `fetch` sends no
  `If-None-Match`, but the counts in the server's LRU do). 90 s time limit per request. At the end a
  concurrency probe: one query over all rows and ten small ones at the same time.
- Before (schema 4, old viewer) each request with a fresh server, because one slow query there held up
  all following ones.
- `node tools/perfgen/startup.mjs <flowN6> <case.db>`: time until the first API response and until the
  SHA-256 of the case file is known.
- Processing: `flowN6 run` with `SOURCE_DATE_EPOCH`, time and peak memory with `/usr/bin/time -v`;
  the run itself reports the finishing steps ("Indexes …", "Conversations, timeline …",
  "Full-text index …").

## Viewer: before and after

Times per request, "warm" = median of the repetitions. Target: ≤ 300 ms for lists, conversations,
timeline, tracks, histogram, map and tree (first and deep pages), ≤ 500 ms for sorts that an
index can serve.

| Request | before (warm) | after (first) | after (warm) | Result |
|---|---|---|---|---|
| `meta` | 1.4 s | 77 ms | 23 ms | 1.1 MB |
| Tree | 633 ms | 3 ms | 2 ms | 11 descriptions |
| Tree, full text | 709 ms | 375 ms | 2 ms | 7 |
| Tree, 30-day time range | 66 ms | 7 ms | 10 ms | 9 |
| List all, 1st page | 1.1 s | 6 ms | 5 ms | 3,358,004 |
| List all, offset 1 M | 15.6 s | 15 ms | 11 ms | |
| List all, offset 3.2 M | 18.0 s | 37 ms | 30 ms | |
| List WhatsApp, 1st page | 2.4 s | 8 ms | 7 ms | 1,200,000 |
| List WhatsApp, offset 1 M | 6.7 s | 46 ms | 40 ms | |
| List group Communication, offset 1 M | 8.5 s | 227 ms | 233 ms | 1,440,000 |
| List 30-day time range | 514 ms | 12 ms | 7 ms | 122,265 |
| List time ascending | 1.1 s | 10 ms | 10 ms | |
| Sort by type | 20.5 s | 8 ms | 6 ms | |
| Sort by type, offset 2 M | 34.2 s | 7 ms | 7 ms | |
| Sort by path | 7.3 s | 9 ms | 9 ms | |
| Sort WhatsApp by sender (`d.sender`) | 1.6 s | 1.6 s | 1.4 s | no index, see below |
| Content filter (`f.summary`) | 2.5 s | 1.7 s | 141 ms | no index, see below |
| Full text, frequent word | 740 ms | 93 ms | 72 ms | 367,837 |
| Full text, rare word | 6 ms | 5 ms | 2 ms | 1 |
| Without tag | 1.8 s | 220 ms | 7 ms | |
| Histogram all | 1.9 s | 9 ms | 2 ms | |
| Histogram WhatsApp | 787 ms | 7 ms | 1 ms | |
| Histogram full text | 866 ms | 347 ms | 2 ms | |
| Conversations | > 90 s (aborted) | 6 ms | 4 ms | 6,500 |
| Conversations by participants | > 90 s | 9 ms | 8 ms | |
| Conversations by path | > 90 s | 6 ms | 6 ms | |
| Conversations, full text | > 90 s | 489 ms | 193 ms | 6,491 |
| Conversations, participant filter | > 90 s | 42 ms | 15 ms | 3,534 |
| History: header | 2.2 s | 2 ms | 2 ms | |
| History: messages, 1st page (300 of 23,852) | 1.7 s (only 20,000, 15 MB) | 136 ms | 79 ms | paged |
| History: messages, page at 20,000 | – (not reachable) | 85 ms | 76 ms | |
| History: attachments | (included in history) | 38 ms | 33 ms | |
| Messages of one chat as a list | 2.3 s | 71 ms | 41 ms | 23,852 |
| Timeline, 1st page | 4.5 s | 8 ms | 8 ms | 4,105,430 |
| Timeline, offset 2 M | 29.5 s | 34 ms | 25 ms | |
| Timeline, time ascending | 4.7 s | 11 ms | 12 ms | |
| Timeline, sort by time field | 4.4 s | 9 ms | 8 ms | |
| Timeline, time field filter | 5.3 s | 8 ms | 9 ms | 719,424 |
| Timeline, one description (Chrome) | 5.2 s | 8 ms | 9 ms | 1,500,000 |
| Tracks | 7.1 s | 28 ms | 2 ms | |
| Tracks, 30 days | 2.7 s | 15 ms | 19 ms | |
| Map | 141 ms | 65 ms | 68 ms | 20,000 points |
| Single record | 3 ms | 4 ms | 2 ms | |
| Small requests alongside a 3 s query | waits until it ends | 14 ms | | |
| Start until first response | 2.1–5.2 s (SHA-256 of the whole file first) | 0.08 s | | SHA-256 known after 2.4 s in the background |

Cancellation: 14 concurrent queries over all rows, discarded by the client after 300 ms; a small
request 80 ms later takes 12 ms (the connections are free again immediately).

### Status 15 November 2026

Split queries (`Pool::scatter`: ID ranges from `segments`, up to 8 connections), SQLite
without global memory statistics and the new build of the relations. Measured on the same case
under load from other processes (± factor 2):

| Request | before (first / warm) | after (first / warm) |
|---|---|---|
| Sort WhatsApp by sender (`d.sender`) | 1.45 / 1.21 s | 0.16–0.43 / 0.17–0.54 s |
| the same, offset 6000 | 7 s | 0.85 s, then 11 ms |
| Sort all 3.3 M by `d.url` | 2.3–2.6 s | 0.35 s |
| Content filter (`f.summary`) | 1.84 / 0.11 s | 0.30 / 0.09 s |
| Content filter without hits | 2.9–3.2 s | 0.17 s / 2 ms |
| `deleted=only`, `errors=only` | 1.7–2.4 s | 1–2 ms |
| Tree with full text | 2.2–2.4 s | 0.19–0.66 / 0.08 s |
| `/api/files`, first call | 1.7 s | 12–18 ms |
| Timeline with content filter | 3.0 s | 0.32 s |
| Timeline, rare full-text term | 1.2–2.1 s | 2–4 ms |
| small requests alongside a slow one | 0.31 s | 13–18 ms |
| Relations, whole case, first build | 32.6 s | 1.2–2.8 s |
| Relations, time range of the view | 1.5 s | 87–131 ms |
| Relations, other range or global filter | 4–30 s | 0.4–2.5 s |
| Relations, evidence of one connection | 33–68 ms | 3–9 ms |

Sort by type or path with the default folding ("merge duplicates" and "each file once", on by
default): the ID runs of the scope minus the folded record IDs (a short precomputed list from
`duplicates` and `file_once`, paged with `ids_from_runs_without`) instead of a scan of all
records. Same 3.3 M case, release build: 1.9–3.1 s → 10–80 ms per click (also at offset
2 M). Before, "each file once" alone took the scope-only fast path and listed the folded
records although the total left them out; `scope_only` now counts it as a filter.

Still above 300 ms: first count for a frequent full-text term (0.3–0.7 s, then from the
cache), deep page of a `data` sort (0.85 s once), relations with a new
range or global filter (the rows are read again).

### Status 26 November 2026: click latency in the browser

Measured end to end in Chromium (Playwright) on the same 3.3 M case, old and new release build
alternating, machine under heavy load from other processes (load 70–100; absolute numbers high,
ratios meaningful):

| Action | before | after |
|---|---|---|
| Open the case until the first table rows show | 5.7–17.8 s | 1.4–1.7 s |
| `/api/launcher/status` on every page load | 2–15 s (catalog, recent cases with 50 MB `run.json`, drives) | `?light=1`: 9–38 ms |
| `/api/meta` | 3.5 MB, 0.4–1.5 s | 1.6 MB (no `excerpt`), 23–44 ms warm, 304 in 6 ms |
| Script loaded on every page | 4.6 MB in one bundle | 1.4 MB; map, Word/iWork/SQLite viewers and the other programs load on demand |
| Arrow key in the list until the next record shows | 47–60 ms | 6 ms (detail cache, neighbours prefetched) |
| CPU per arrow step | 34–45 ms | 16 ms (memoized table rows, fast time formatting) |
| Switch to a large conversation / reopen one | 1.3–3.6 s / 0.7–1 s | 0.1–1 s / 0.1–0.3 s, no requests |
| Folder counts (files view) | 1.5 s on every call | 0.2–0.4 s, then 3–5 ms |

Also: JSON responses are parsed without a reviver unless they contain an integer with 16+ digits
(3–5× faster); a tag or comment no longer reloads tree, histogram, column values and tracks
unless a filter reads annotations, and no longer clears the server's count and sort caches;
static assets are served gzip-compressed (prepared in the background), large JSON responses
too for clients that are not on the loopback interface (server mode). The standalone HTML export
uses a second, single-file build (`dist/export`).

### Status 26 November 2026: timeline as the viewer queries it

The table above was measured without `dedupe=1`, but the viewer always sends it ("Merge
duplicates"). Measured on the same 3.3 M case (4.1 M events), warm, release build, two runs each,
with `dedupe=1`:

| Request | before | after |
|---|---|---|
| Timeline, 1st page | 7–12 ms | 9–15 ms |
| Timeline, sort by time field | 3.2–3.4 s | 14–16 ms |
| Timeline, sort by time field, offset 1.5 M | 5.7–5.9 s | 7–11 ms |
| Timeline, offset 2 M | 0.89–0.95 s | 0.21–0.22 s |
| Timeline, sort by type | 3.0–3.5 s | 2.4–2.6 s |
| Timeline, sort by path | 6.6–6.7 s | 3.7–3.9 s |
| Timeline, sort by content | 2.5–2.7 s | 2.3 s |
| Conversation attachments, 1st page (biggest chat, 322) | 70–80 ms (all at once) | 6–55 ms (60 messages) |

What changed: "Merge duplicates" is checked on the event itself (`e.artifact_id NOT IN (…)`,
the duplicates read once per query) instead of joining every event with `artifacts`; the sort by
time field skips the duplicates' events while reading the index (their record IDs per field are
known) instead of falling back to a full sort. Still slow: sorting the timeline by type, path or
content (2.3–3.9 s), which sorts all events; an ordered index or a cached order for these keys
is not built yet.

### Status 27 November 2026: first clicks on a large case

The numbers above are mostly warm. On a real case index of 17.4 M records some first clicks
still took 0.5–2.5 s. Measured here with `tools/perfgen/bench-cold.mjs`: every request on a
freshly started viewer (nothing cached in the process, files in the page cache), release build,
old (`ba91e49`) and new alternately, first call / median of two repeats. "Case" is the 3.3 M
synthetic case, "index" a case index of two copies of it (6.7 M records, two exhibits, content
index in 4 files). Full-text term with ~5,000 hits per copy (`417900012`).

| Request | case before | case after | index before | index after |
|---|---|---|---|---|
| Timeline, full text | 212 ms | 86 ms | 167 ms | 122 ms |
| Lanes, full text | 117 ms | 99 ms | 186 ms | 136 ms |
| Histogram of one exhibit (`sources=A2&buckets=36`) | | | 411 ms | 13 ms |
| … with the defaults (`dedupe=1&fileOnce=1`) | | | 1,078 ms | 12 ms |
| List with the defaults, offset 25 % | 460 ms | 14 ms | 451 ms | 14 ms |
| List with the defaults, offset 50 % | 591 ms | 15 ms | 805 ms | 14 ms |
| List "Merge duplicates", offset 50 % | 169 ms | 10 ms | 281 ms | 11 ms |
| List largest description, offset 90 % | 86 ms | 8 ms | 106 ms | 31 ms |
| Timeline of one exhibit | | | 550 ms | 9 ms |
| … with the defaults | | | 655 ms | 14 ms |
| Content filter (`f.summary`, defaults; noisy) | 201–374 ms | 209–306 ms | 306–491 ms | 324–384 ms |
| Relations, first view (`dedupe=1`), right after opening | 2.6 s | 1.4 s | 4.0 s | 2.3 s |
| … 30 s after opening (background warm-up done) | 3.0 s | 13 ms | 4.9 s | 21 ms |

A frequent term (`kaffee`, 735,000 hits in the index): timeline 1.6 s → 0.5 s, lanes 1.75 s →
0.7 s; the content filter with that many hits stays at 2.2–2.8 s (see below).

What changed:

- **Per-exhibit counters of the case index.** `exhibit_stats` also holds the time span per
  exhibit and description, `exhibit_time_counts` the hour and day counts of each exhibit (its
  `time_counts`). The histogram filtered to exhibits sums them and counts only the partial
  buckets at the edges live; the duplicates and the files shown once (`file_once.t`) inside the
  exhibits' ID ranges are taken off. The timeline total of one exhibit comes from the time
  fields' sections (`event_field_parts`) inside the exhibit's ID range minus the duplicates'
  events. An index written before these columns gets them for exhibits appended later; its older
  exhibits are counted live until a rebuild.
- **Deep pages of the default list without a pass.** From offset 8,192 on, the page of a list in
  the default order (newest first) that is filtered only by a scope and the folding ("merge
  duplicates", "each file once") is found from the day counters (`time_counts` kind 0) minus the
  folded records per day (read once per revision from `duplicates` / `file_once`); only the rows
  of that one day are skipped with `OFFSET`. If the counters do not add up to the records with a
  time, the old way is taken.
- **Full text with many hits in the timeline.** Counting events and lanes split the hit list by
  sections of record IDs (`rowid BETWEEN` inside the full-text query) instead of by time
  sections, each of which built the whole hit set again. The first and the last event of the
  lanes are looked for at the same time.
- **Content filter.** The candidates of each file of a content index in several files are looked
  up at the same time; tens of thousands of candidates are checked with `LIKE` in sections on up
  to 8 connections. With more than 500,000 hits the list is not kept (as before) and the query
  checks the candidates itself; the sections stop as soon as that limit is passed, so this case
  costs about what it did. Keeping such hit lists would need another representation than a JSON
  array (`json_each` over 700,000 IDs alone takes 0.6–1.1 s per query).
- **Relations.** The facts of the view as it opens (`dedupe=1`, person level, focus) are built in
  the background after opening, once nobody waits for a request, and its graph again once the
  case hash is known (binding the sidecar raises the revision the graph is kept under). The map
  points of the facts are read with `locations` outer (`CROSS JOIN`): the planner walked every
  record of the case before (4.2 s on the 3.3 M case, now 0.25 s).
- A viewer opened with `ViewOptions.live` now also leaves out the content index, so the
  equivalence tests compare the content filter with a `LIKE` scan over every record.

Not reproducible on the synthetic case (it has no deleted records and few source files), so
not changed: "Deleted only" (0.54 s first click on the real case; the page walks the time index
checking `source_ref` per row: a precomputed list of deleted record IDs would need a new table
in the case file), the files view of one exhibit (0.57 s, builds the folder index of the
exhibit) and sorting by path before the background path order is done (0.4 s).

## Processing

| | before (schema 4) | after (schema 5) |
|---|---|---|
| `flowN6 run` total | 88–113 s | 65–68 s |
| of which finishing (indexes, derived structures, full text, VACUUM) | ≈ 74–99 s | ≈ 52 s |
| Peak memory | 4.4 GB | 2.8 GB |
| Case file | 2.18 GB | 2.55 GB |

Status 2026-11-15 (schema 9, more derived structures): 77–79 s, peak memory 3.2–3.4 GB.
The writer uses an in-memory journal instead of the WAL; in a direct comparison on the same
machine the same run with WAL took 88–101 s.

Steps after: extraction and writing of the artifacts 14 s, indexes 11 s, derived structures 13 s,
full-text index 27 s, finishing 3 s. What was changed:

- Full-text index with a 64 MiB buffer and without intermediate merges: fewer segments, no free pages
  (previously 48 s); `VACUUM` (previously 31 s) only if more than 2 % of the pages are free.
- The writer maintains the counters per description and job and the hourly series of `artifacts.ts` while
  inserting; conversations in one pass per chat description; the time series of the events
  in one pass over `events` (a first approach with SQL aggregates took 34 s).
- `PRAGMA threads`: helper threads for the large sorts (indexes, sorted inserts).

The "before" range comes from two runs at different times (load on the machine); in a direct
back-to-back comparison: 87.9 s versus 67.6 s.

Determinism: runs with 28 and 3 worker threads produce the same case file (SHA-256 `d85f6de9…`),
as does `tests/determinism.sh`.

### Overflow checks in release builds (2026-11-26)

Release builds check integer overflow in FLOW's own crates (`overflow-checks = true` in
`[profile.release]`, dependencies without). Same commit built twice, the second time with
`CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=false`; `flowN6 run` alternating, only runs on a quiet
machine (load average below 5):

| Run | with checks | without |
|---|---|---|
| This test case (3.36 M artifacts), 3 runs each | 80.5–83.6 s, mean 82.3 s | 80.4–82.7 s, mean 81.6 s |
| A real Android full file system extraction (20 GB directory), 2 runs each | 538.6 / 543.1 s | 548.8 / 565.2 s |

The difference is within the spread of repeated runs; peak memory is the same. Most of the time is
spent in SQLite (C code) and I/O, not in FLOW's arithmetic.

## Case with multiple exhibits (ADR 0033)

Test case: exhibit B = the test case above (3,358,004 records, `--scale 1.0 --seed 9`), exhibit A =
`--scale 0.3` (994,697 records); together 4,352,701. Machine as above, but under load from parallel
work (load 4–6); times therefore vary by up to ±30 %.

### Building the case index

Instead of rewriting every record and recomputing all derived structures (`flowN6 merge`),
the case index copies the tables of the case files block by block via SQL and only renumbers. The only
thing built anew is the full-text index, and only for the new records.

| Operation | Time |
|---|---|
| `flowN6 merge` B + A (previously) | 149 s |
| Create case index B + A from scratch | 46–76 s (copying 7–14 s, full text 19–31 s, indexes 23–28 s) |
| Case index B only | 33–53 s |
| Append A to the index of B | 17–25 s (taking over the file 2–3 s, rows 13 s, full text 8 s) |
| Append B to an index with 1 M | 58 s (more new than existing rows: indexes rebuilt) |

The result has the same content as that of `flowN6 merge` (all tables, IDs, derived structures
and full-text hits compared, both created from scratch and appended); `crates/flown6-view/tests/fall.rs` checks
the same on the demo case.

"Taking over the file" is a copy of the whole index and grows with the case (51 GB for the large
multi-exhibit case). Since ADR 0075 an append writes into the index directly when nobody has it
open, so that step is gone; with FLOW Explore open on the case the copy is still made. Several
exhibits processed as a batch build the index once at the end instead of after every exhibit.

Indexes: when creating from scratch (or when more rows are added than already exist) they are built once
at the end, sorted; otherwise they are maintained while inserting. Most of the cost is in the passes over the
wide `artifacts` table and the unique `record_key` (10.7 s at 4.35 M).

### Search indexes in files of their own (ADR 0083, 2026-11-25)

Test case: two synthetic exhibits (`--scale 1.0 --seed 9` and `--scale 0.5 --seed 5`), together
5,021,913 records, local SSD. `FLOWN6_TIMING=1` prints the steps of the build, the single
indexes and the threads of the search files.

| Step | before (one file, one thread) | after |
|---|---|---|
| Copying the exhibits | 18.5 s | 25.7 s |
| Timeline (sorted insert) | 4.3 s | 4.6 s |
| Full-text index | 44.7 s | in its own thread, done before the main thread |
| Indexes | 37.9 s | 37.5 s |
| Path order, views, meta, foreign-key check | 4.7 s | 2.9 s |
| **Total, content index off** | **111 s** (104 % CPU) | **71 s** (173 % CPU) |
| **Total, content index on** | about 360 s (not measured: 111 s + the content index) | **253 s** |

With the two later steps below (content index in four parts, indexes sorted on several cores),
on an idle machine: **34 s** with the content index off (main thread 23 s: copying 11 s,
timeline 2 s, indexes 8 s, check 2 s; full text 34 s in its thread, now the floor) and **42 s**
with it on (four parts of 25–26 s each; 463 % CPU, peak memory 6.8 GB including mapped files).
`flowN6 run` on the larger exhibit: **59 s** (164 s before all of this, 94 s with the duplicate
groups alone).

Copying is slower than before because the full-text thread reads the same case files at the
same time. With the content index on, the main thread is done after 72 s and the build waits
another 181 s for the content index thread alone: the trigram index (about 250 s for 5 M
records, one thread) is now the floor. Peak memory 4.9 GB (5.7–6.0 GB with the content index).

Three real exhibits (1.32 M records, much more text per record than the synthetic ones) on a
USB SSD under Windows, content index on; case files of schema 9, so the duplicate groups are
computed while building; case files warm in the file cache, the machine loaded by other work:

| State | Total | of which |
|---|---|---|
| before (one file, one thread) | 1366 s | |
| search indexes in files of their own, content index in one part | 1157 s | main thread 115 s, full text 34 s, content index 1156 s |
| content index in four parts, indexes sorted on several cores | 194–316 s (four runs) | main thread 105–140 s, content index parts 27–314 s |

On real data the content index decides: one thread needs 1156 s for it, everything else is done
after two minutes. In four parts (one thread each) it takes 190–314 s. The runs differ this
much because up to six threads now write to the same USB drive at once: its write rate, not the
processor, is the limit there (the changed pages of the index alone take 30–90 s to write out,
wherever in the build that happens). The parts are not equally
fast (one was done after 27 s): blocks of record IDs go to the parts in turn, and a few very
large records can make one part much more expensive than another. The hits of the content
filter are the same with one and with four parts (compared in the viewer, also the totals of
the full-text search).

The large case of the stress test below (77 exhibits, 26.7 M records, USB SSD, Windows native,
content index on, case files cold), rebuilt on the merged state (schema 11):

| | before | now |
|---|---|---|
| Total | about 90 min (26 min + 64 min content index) | **26.7 min** (1602 s) |
| Peak memory | 4.6 GB | 7.8 GB |
| Files | 51.9 GB in one | 37.8 GB + 5.9 GB full text + 8.8 GB content index in four parts |

Main thread: copying 951 s, timeline 35 s, commit before the indexes 81 s, indexes 234 s (of
which `artifacts_record_key` 80 s, `artifacts_ts` 71 s, `artifacts_desc_ts` 56 s), path order
49 s, foreign-key check 222 s. Threads: full text 604 s, the four parts of the content index
1070–1328 s (here they are even). All of them are done before the main thread: the build now
waits for the copying, which writes 38 GB to the USB drive at about 40 MB/s, and for the
foreign-key check, which reads the whole index once more. First queries on the new index in
FLOW Explore: full text 1.0 s (2.8 M hits, 15 ms repeated), content filter 6.3 s (26,765 hits,
25 ms repeated).

Appending under Windows: with FLOW Explore open on the index, a new exhibit (59,371 records)
is built next to it in 37 s (`fall.index.next.db` with its search files), the open viewer keeps
answering from the old state, and after it is closed all files take their place; without a
reader an exhibit of 12,713 records is appended in place in 10 s.

Indexes on several cores. `PRAGMA threads` was set from the start, but the builds sorted in
memory (`temp_store = MEMORY`), where SQLite sorts on one thread and in one run as large as the
page cache. Measured with the `sqlite3` shell on the finished index (5 M records):

| `CREATE INDEX` | in memory, 512 MiB cache | files, 512 MiB | files, 32 MiB, 1 thread | files, 32 MiB, 8 threads | files, 8 MiB, 8 threads |
|---|---|---|---|---|---|
| `artifacts_record_key` (unique, long text keys) | 27–55 s | 27 s | 12.3 s | 5.1 s | 4.2 s |
| `events_field` (6.1 M events) | 17–22 s | 12 s | 7.1 s | 4.3 s | 3.6 s |
| `artifacts_ts` | 6.5–7 s | 6.1 s | 5.4 s | 5.9 s | 3.5 s |

Small sort runs alone halve the time (they fit the processor's cache), helper threads halve it
again. The build of the case index and the writer of a case file now sort in temporary files in
runs of 16 MiB (`derived::SORT_RUN_KIB`). In the build of the case index (same session, loaded
machine; `FLOWN6_SORT_IN_MEMORY=1` gives the old behaviour): index step 68 s → 20 s, sorted
insert of the timeline 10 s → 3 s, main thread 111 s → 47 s. Before the page cache is made
small, the open transaction is committed: the commit writes the changed pages in file order,
whereas shrinking a cache that still holds them writes them out one by one in no order (seen
under Windows on the USB drive as 25–60 s in whatever step came first after it; the sorted
insert of the timeline itself runs with the large cache). The case file stays byte-identical
(with `SOURCE_DATE_EPOCH`; compared for sorting in files and in memory, 3 and 28 threads).

Not adopted, measured: keeping the three indexes on `artifacts` up to date while inserting
instead of building them at the end (`FLOWN6_FALL_LIVE_INDEXES=artifacts_ts,artifacts_desc_ts,artifacts_record_key`,
`FLOWN6_FALL_CACHE_KIB=4194304`). Copying went from 18 s to 64 s, the index step from 46 s to
18 s: slower in total (104 s instead of 77 s in the same session, more CPU time, index file
2.5 % larger). Only the record key alone was worse still. The indexes stay deferred.

Finishing a case file (`flowN6 run`, 3.36 M records): 164 s → 94 s. The step "Conversations,
timeline, map and counters" had grown to 71 s (13 s in the table above), almost all of it the
duplicate groups of schema 10 (SQL window functions over a temporary table: 21–42 s depending
on load). Computed in one pass in memory they take 3 s, with the same rows; the whole step now
12 s (`cargo run --release -p flown6-case --example derived_bench -- <copy of a case file>`
measures the derived structures alone).

### Viewer

`bench.mjs` against the case (4.35 M) and against B alone (3.36 M): all requests equally fast or
faster (warm 1–330 ms as with the single case file), except for the known exceptions without an index
(sort by `d.sender`, `f.summary`). New for the case:

| Request | `merge` case | case index (warm) |
|---|---|---|
| Timeline by time field, 1st page / offset 1 M / 4.2 M | 1.9–3.6 s / 4.1–7.9 s / 5.2–7.5 s | 16 / 27 / 14 ms |
| List, filter exhibit A, 1st page | 0.03–1.2 s | 6 ms |
| List, filter A, offset 900,000 | 1.8–2.9 s | 150 ms |
| List, filter B, offset 3 M | 2.6–6.7 s | 257 ms |
| List, filter A, by type, offset 500,000 | 5.6–9.7 s | 6 ms |
| List, filter A, time ascending, offset 500,000 | 1.0–2.9 s | 121 ms |
| List, filter B, group Communication, offset 1 M | 1.0–1.7 s | 197 ms |
| Conversations, filter B, offset 3,000 | 9–77 ms | 15 ms |

What makes this possible:

- Each exhibit occupies contiguous ID ranges in the index (records, conversations); the
  "Exhibits" filter (`sources=`) is a range instead of a path comparison per row. `+a.id` makes SQLite
  read the time index in list order instead of fetching the range and sorting it; counters and
  sorting by type or path come from `segments`. All exhibits selected = no filter.
- `event_field_parts`: per time field and exhibit, count and ID range. Otherwise a time field of several exhibits
  would span their ID ranges, and the fast sort by time field would fall back to SQL.
- A full-text filter combined with the exhibit filter remains slower on the first call (0.5–0.9 s,
  warm 130–160 ms).

## Stress test: large multi-exhibit case (2026-11-15)

A large multi-exhibit case (~77 exhibits from Windows, Linux, macOS, ChromeOS, iOS and Android):
26.7 M records, 44 M timeline events, 12.5 M source files, 14.4 M
jobs, 1.2 M media; case index 42.7 GB on a USB SSD (random 4 KiB accesses slow),
Windows native. Measured with `tools/perfgen/bench-real.mjs` (derives the queries from the case),
`FLOWN6_TIMING=<ms>` (duration per request on stderr) and `FLOWN6_SQL_TRACE=<ms>` (slow SQL queries
with values).

**Building the case index:** 41 → 29 min (peak 3.0 → 4.6 GB). One hash thread instead of one per
exhibit (77 concurrent readers slowed the drive down), memory mapping when reading, 16 KiB pages
(`FLOWN6_FALL_PAGE_SIZE`), timeline events first into a staging table and inserted once, sorted, at the end
(the primary key starts with the time; exhibit by exhibit, the inserts were spread
over the whole tree).

**Viewer** (first call / warm; before → after):

| Request | before | after |
|---|---|---|
| `meta` (opening) | 49 s | 0.1 s |
| Tree | 65 s / 10 ms | 16 ms |
| Full text + defaults (`dedupe`, `fileOnce`) | 118 s / 79 s | 0.2 s / 0.1 s |
| One exhibit: list / timeline | 2.7 s / 5.6 s | 40 ms / 0.16 s |
| Sort by path | 36–45 s on every call | 50 ms (prepared in the background) |
| Sort by type | 6.5 s / 1.3 s | 56 ms warm |
| Deep page of the default list (offset 6.7 M) | 46–56 s | 30–190 ms (seek anchors) |
| Timeline full text, warm | 2.3 s | 45 ms |
| File view (`/api/files`), first call | > 120 s, 65 GB memory | root 19 ms (exhibits at once, counts after 8 s) |
| File view, a large exhibit (525 k entries) first time | – | 7 ms preliminary from the case index, complete after 42 s |

What is behind it:

- `media_sets` (new, optional): per source, description and duplicate flag, the number of
  records per set of MIME types of their media. The counters of the subcategories of "Media" and
  "Documents" without a filter previously came from a pass over all links.
- `file_once` (new, optional): the records that "Each file once" hides without further filters
  (bit 1 without, bit 2 with "Merge duplicates"), with time. The default list checks one key
  per row instead of a subquery over all views of the same file; total count and histogram
  subtract the hidden ones (previously they counted them: pages without rows at the end of the list).
- `meta.source_files_count`, `meta.media_count`: counted when writing instead of when opening.
- Index `media_files` (partial index): the file view reads the media of a source file without loading the
  preview images.
- Viewer: `+fo.id IN (…)` in "Each file once" (otherwise the full-text hit list drove the
  subquery), small exhibit selection via the ID range or `events_field` instead of via the
  time axis of all records, "Only with error"/"Deleted only" only in descriptions with hits,
  "With media" counted from the links, path order as ranks (SQLite sorts, no
  paths in memory) and runs cached per scope, file view as a folder tree with
  totals per folder (lists O(entries)).

- Seek anchors (`crates/flown6-view/src/anchors.rs`): for a time-sorted list with at least 200 000
  rows one background pass remembers the key `(ts, id)` of every 8192nd row; a deep page starts at
  the nearest anchor (`a.ts <= ? AND (a.ts < ? OR a.id <= ?)`) and skips at most 8191 rows.
  Lists with a million rows or more start the pass with their first page, so the anchors are
  usually there before the user scrolls. Keyed by WHERE clause and revision; 16 lists, one pass
  at a time. Time ascending (`a.ts IS NULL, a.ts ASC, a.id ASC`) mirrors the default order within
  the timed and the untimed block, so its pages are reversed pages of the default order and use
  the same anchors; without anchors yet the shorter of the two OFFSET walks is taken.
- File view of a fall: the root lists the exhibits at once while the case index is built; an
  exhibit is listed at once from the case index (`pending: true`) while its image is read in the
  background; the UI asks again and replaces the listing when it is complete. Each image is opened
  only when its exhibit is first opened.

First calls on a cold drive (fresh start, same fall; before → after):

| First call | before | after |
|---|---|---|
| Open a record (detail) | 7–19 s | 60–90 ms |
| Timeline, default filters | 3.9–28 s | 80 ms |
| Lanes, default filters | 24 s | 50 ms |
| Histogram, default filters | 2.4–3 s | 170 ms |
| Without tag | 1.4 s | 40 ms |
| With media | 1.5–3 s | 0.3 s |
| Sort by path | 18–51 s (path sort, also in the background) | 3.4 s |

- Record detail: in a fall the raw data of the source row needed the exhibit's image opened (its
  whole file system enumerated) on every click. Now `raw: {deferred: true}` whenever an image is
  behind the case; the "Source" tab fetches `/api/artifacts/{id}/raw` when it is shown.
- `/api/artifacts/{id}/raw` itself: the viewer keeps the last four SQLite copies and the last 64
  answers (`flown6_engine::raw::RawCache`), so stepping through the rows of one database copies it
  once. For an Outlook store only the record's own message is opened (`ExtractCtx::only_ref`,
  `nid:…`): the folders' contents tables are read to find it, no other message. Other extractors
  stop at the wanted row. Measured before: 2.5–3.8 s per record of a 189 MB PST, 9–13 s of a 1.4 GB
  PST, 0.25–0.4 s per row of a 135 MB WhatsApp database.
- "Merge duplicates" in the timeline (total, lanes) and the histogram: the precomputed counts minus
  the events and times of the duplicate records, read once from the duplicates' side
  (`Derived::dup_events`, `Derived::dup_times`) instead of a pass over all events.
- "With media" from `media_sets`; negated annotation and list filters ("without tag", "without
  comment", …) as counters minus the few records that have one.
- `path_ranks` (new, optional) with `meta.path_empty_from`: the path order of all source files,
  written with the case and the case index; `flowN6 fall index` adds it to an up-to-date older
  index (45 s for 12.5 M files). The viewer reads 12.5 M numbers instead of sorting 12.5 M paths.
- Background work (warm-ups, seek anchors, similarity index) waits until no request that takes
  longer than 100 ms has run for a moment (`crates/flown6-view/src/activity.rs`); the similarity
  index starts at once when it is asked for.

Content index (optional, off by default, ADR 0067): `artifacts_trigram`, an FTS5 trigram index
over the record data (`detail=none`), switched on per case in FLOW ("Content index: on") or with
`flowN6 fall index <case> --content-index on`. The content filter takes the records that contain
all trigrams of the value from it and checks only those with the usual `LIKE`; values below three
characters still read all records. Not split into ID sections (each section would look up the
trigrams again and read its whole range). Measured on the same case (26.7 M records):

| | without | with content index |
|---|---|---|
| Build | – | 64 min, +8.6 GB (43.0 → 51.6 GB) |
| Content filter, first call of a term, cold | 27 s | 0.2–1.7 s |
| Content filter, term without hits | 1.6 s | 22–73 ms |
| Content filter, repeated | 0.15 s | 0.18 s |
| Timeline with content filter | 36 s | 0.16–0.3 s once the hits are known |
| Histogram with content filter | 4.9 s | 0.2 s |
| Value with two characters | 22–28 s | unchanged (no index) |

The checked hit IDs are kept per value (`crates/flown6-query/src/content_hits.rs`, 16 values, up to
500 000 hits) and passed as one JSON array (`json_each`): count, page and histogram look them up
instead of checking the candidates again. Event queries (timeline) start from the hits too, with
the events of each hit from `events_field`, up to 50 000 hits; with more they keep the trigram
subquery (with a long list SQLite would read all events of each time range and test them
against it). The first call of a term reads its candidates from the drive: on a cold USB drive up
to 17 s for a common word ("password", 23 k hits), afterwards fractions of a second.

Raw data in a fall ("Source" tab, media fallback): opening an exhibit's image fully also reads
its shadow copies and the disk images inside it. Single files are first looked up in a light
opening without both (`PrefixedImages`, `crates/flown6-image/src/prefixed.rs`); only paths that
are not there open the image fully. Clicking a record starts the light opening in the background,
and the source tab opens the image without holding a database connection. Measured on the
largest Windows exhibit (E01, 525 k entries): full opening 59 s, light 5 s; the source tab right
after the click 10 s instead of up to a minute, a few seconds after the click 13 ms.

Open: without the content index or below three characters, the content filter (`f.summary`)
reads all record data (22–28 s on a cold USB drive, 0.15 s warm); the first full listing of a
large exhibit (files view) still waits for the whole image; the timeline sort needs up to ~2 GB
of memory while building.

## Many users at once (server mode, ADR 0079)

What bounds the work of the read API when many people use one server, or several cases are open
in one process:

- **Admission** (`crate::pool::admission`): every query of a request (`with_conn`, `with_store`,
  the CSV export) first waits for a place, asynchronously and in arrival order, before it gets a
  blocking thread and a connection. Places: four times the pool size (pool: one connection per
  core, 4–64; places 16–256), for all open cases of the process together; one user (the request's actor) holds at most half of them, so a user
  with many slow queries does not lock out the others. Before, each request took a blocking
  thread at once and waited inside the pool for a connection (not released when the client
  left, no order, and up to 48 running queries per open case). Split queries (`Pool::scatter`)
  take helper connections only when they are free and leave a reserve, as before.
- **Single flight**: identical counts, cached rows and slow list pages asked for at the same
  time (a team opening the same view) are computed once; the others wait for the first and take
  its result (`Lru::get_or_compute`, `cached_page_ids`). The same for the full order of a sort by
  a `data` field on a deep page (each would otherwise hold millions of sort keys) and for the
  hits of the content filter per value (`content_hits.rs`).
- **Bounded caches**: the response cache (`cache.rs`) is bounded in bytes by its share of the
  memory budget (below), a single entry by an eighth of it. Keys longer than 1 KiB are a SHA-256 digest:
  with the content index or a folder selection a query carries up to 500,000 IDs as one value,
  and as text every cache key of such a view weighed several MB.
- **Vector search** (ADR 0080): each search compares with every stored vector, split over
  several threads (below); threads per search × searches at once ≈ cores. A search whose
  request is dropped stops. The counts of the status are kept until the vector file changes
  (counting the records read the whole file on every poll).
- **Online map**: at most two tile downloads from OpenStreetMap at a time for the whole server
  (tile usage policy); waiting requests find tiles another user just fetched in the cache.
- **Tags do not empty other users' caches**: a change in the sidecar (tag, comment, bookmark,
  list) raises the full revision; queries whose SQL does not read the sidecar (`notes.`) are
  keyed by the data revision instead (`AppState::cache_revision`), and so are the ETags of
  histogram, timeline, tracks and map without an annotation filter. One user's tag click
  previously invalidated every count, histogram, page and seek-anchor cache of the case for all.

### Tagging all hits of a query (2026-11-26)

"Select all" on a list larger than a selection holds (50,000 rows) offers "Tag all {n} hits …" /
"Remove tag from all {n} hits …" (`/api/annotate/query`, `crates/flown6-view/src/api/annotate_query.rs`).
The client sends the filter, not the records. The server reads the IDs of the hits once (one
query of the list's filter, sorted; delta-encoded, about one byte per record), the examiner
confirms the exact number, then the records are written in chunks of 10,000: their keys are read,
the sidecar writer is taken for that chunk only (`Notes::set_tag_bulk`, one transaction), and
released. Readers of the sidecar use the WAL readers and never wait; other writers wait at most one
chunk. Caches of sidecar-reading queries are renewed at most every 2 s and at the end.

Measured on a `--scale 0.3` case (994,697 records), debug build with SQLite and `flown6-case` at
opt-level 3, machine loaded by other sessions (load ~10), while a second client listed pages
(`/api/artifacts?limit=200&includeTotal=1`, varying offset) and set a single tag every fifth request:

| Job | Counting | Writing | Records/s | List p50 / p95 / max | Single tag p50 / p95 / max |
|---|---|---|---|---|---|
| no job (baseline) | | | | 22 / 41 / 57 ms | 6 / 10 / 10 ms |
| set, all records | 1.5 s | 13.2 s | 75,000 | 29 / 42 / 81 ms | 83 / 143 / 188 ms |
| set again (nothing changes) | 1.2 s | 3.5 s | 288,000 | 26 / 33 / 53 ms | 19 / 34 / 34 ms |
| remove, all records | 1.0 s | 15.5 s | 64,000 | 28 / 57 / 124 ms | 61 / 187 / 206 ms |
| set with comment, search (111,629) | 0.2 s | 2.6 s | 42,000 | 25 / 40 / 57 ms | 100 / 127 / 127 ms |
| cancelled after 3 s | 1.0 s | 3.2 s | | 26 / 36 / 64 ms | 42 / 86 / 86 ms |

The cancelled job stopped after its third chunk (300,000 of 994,697 written, the rest untouched).
The audit trail costs space: one `tag.set`/`tag.unset` log entry per changed record (as for a
single tag change; unchanged records log nothing), so the sidecar grew to 271 MB + WAL for about
2.5 million log entries and one million assignments.

#### Undo of a run, grouped activity log (2026-11-26)

Every run keeps what it changed per record for undo (ADR 0046, addendum "Undo of a bulk run"):
one row in `tag_run_items` (`WITHOUT ROWID`, key `(run, seq)` appended in order, record key as
16 bytes), plus comment text for removals that delete comments. Undo walks these rows in chunks
of 10,000 like the tagging itself. Same `--scale 0.3` case (994,697 records), debug build with
SQLite and `flown6-case` at opt-level 3 (`--config 'profile.dev.package.libsqlite3-sys.opt-level=3'`
and the same for `flown6-case`), machine load ~2–3, one client:

| Step | Time | Records/s |
|---|---|---|
| set, all records (with keeping the changes for undo) | 13.5 s | 74,000 |
| undo of that run (994,697 reverted, 0 skipped) | 15.4 s | 65,000 |
| set again on all, then remove from all | 14.0 s / 15.1 s | 71,000 / 66,000 |
| undo of the removal (994,697 assignments restored with former author and time) | 16.0 s | 62,000 |

Setting takes as long as before keeping the changes (13.2 s in the table above, measured under
higher load): the rows are appended at the end of the tree, next to one log entry and one
assignment per record. Space per changed record, from `dbstat` after the five steps (4,973,496
log entries, three runs with 994,697 rows each): `tag_run_items` about 34 bytes for a set
(34.2 MB for one run) and about 49 bytes for a removal (it also keeps the former author and time
of the assignment); for comparison a log entry takes about 71 bytes and an assignment
(`tag_links`) about 55. The rows are kept after an undo (they record what the run did).

The activity log with these five runs (about 5 million entries): a page of the grouped view
(`/api/activity/grouped`, runs folded, partial index `activity_head`) 4 ms; a page of a run's own
entries (`/api/activity/runs/{id}`, row-ID range) 4–5 ms at the start and deep inside; the flat
page (`/api/activity?before=`) 4 ms. The CSV export of the whole log
(`/api/activity/export.csv`, streamed in pages of 5,000 on a read connection of the sidecar):
4,973,493 lines, 373 MiB in 30 s, constant memory; before, the browser fetched the log in pages
of 5,000 and built the file in memory.

## Memory budget (all open cases, 2026-11-26)

The caches that grow with use had a fixed size per case (responses 256 MiB, sort orders 64 MiB,
relation logs 512 MiB, 32 MiB SQLite page cache per connection), whatever the machine: a large
machine left its memory idle while one big case re-read what it had just dropped, and a server
with many cases open multiplied the sizes. Now (`crates/flown6-view/src/budget.rs`):

- **One budget for the process**: half of the physical memory, about a third in FLOW (which
  also processes cases; their buffers size themselves by what is still available). Configured
  with `memoryBudgetMiB` in `flown6-defaults.json` or `flowN6 view --memory-budget-mib`
  (`0`/absent = automatic).
- **Split into shares**, each counting the bytes of all open cases together: responses 15 %,
  sort orders 15 % (a single order up to half of it), relation logs 30 %, SQLite page caches
  25 % (divided over the admission places: 16–512 MiB per connection; with memory mapping the
  case file's pages are not copied into it, it bounds what a sort keeps in memory). The rest is
  for what a case holds besides (catalog, derived structures, similarity index, connections).
- **One case alone may fill a share**; with several, the least recently used entry of whichever
  case goes first (response cache and orders per entry, relation logs per case). Closing a case
  gives its bytes back at once. While the machine has less than a tenth of its memory
  available, the shares shrink to a quarter.
- **Open cases** (server mode, case node, `/c/<handle>/`): budget ÷ 512 MiB, 4–64, instead of a
  fixed 8; `maxOpenCases` / `--max-open-cases`. Unused ones still close after 30 minutes.
- **Pool**: one connection per core (4–64, was 4–12), at most 16 opened in advance per case.

Example (the measuring machine, 47 GiB, 32 cores): budget 23.5 GiB (FLOW: 16.4 GiB); responses
and orders 3.5 GiB each, relation logs 7 GiB, SQLite 47 MiB per connection over 128 admission
places, up to 46 open cases (FLOW: 32).

Measured with `tools/perfgen/bench.mjs` on a `--scale 0.1` case (330,410 records), debug builds,
runs of the previous and the new build interleaved (the machine was under heavy load from other
builds, so single numbers vary by a factor of 2–3): no request was slower with the budget, the
pool from the cores and the shared caches than before (sum of the warm medians 2.4 s against
3.3 s; no request more than 30 % + 20 ms slower).

### Vector search on several cores (ADR 0080)

`vectors::tests::search_time_on_a_large_case` (1 M vectors × 512 dimensions, 581 MB file,
`flown6-case` and SQLite at opt-level 3, machine under heavy load from other builds; one thread
954–1,065 ms over three runs):

| Threads | All kinds | Images only (10 %) |
|---|---|---|
| 1 (before) | 1,000 ms | 460 ms |
| 2 | 550 ms | 323 ms |
| 4 | 371 ms | 210 ms |
| 8 | 230 ms | 139 ms |
| 16 | 222 ms | 174 ms |
| 32 | 242 ms | 176 ms |

Gains end at about eight threads (the scan becomes bound by memory bandwidth and SQLite's row
decoding), hence the default `min(cores, 8)` threads per search and cores ÷ threads searches at
once. Every run returned exactly the hits of the single pass (asserted in the measurement and in
`parallel_search_equals_one_pass_and_stops`, which also checks equal scores at the cut).

### Processing: temporary data and compaction

The writer kept all temporary data of the finishing step in memory (`temp_store = MEMORY`: the
event table, the sorts of the index builds), and its `VACUUM` (when more than 2 % of the pages
are free) built a complete copy of the case file in memory before writing it back. Now:

- `VACUUM INTO '<case>.vacuum'`, fsync, rename over the case file: the compacted copy goes
  straight to the disk (needs the space of the copy on the same drive for a moment, no memory
  beyond the page cache). Deterministic as before; the copy's header does not carry the change
  counter of the original, so a compacted file differs from one compacted in place in 8 header
  bytes.
- Temporary data stays in memory while the memory available above a reserve of a tenth of the
  machine holds the whole file once (fast); otherwise it goes to files in the temporary folder
  and the temporary database gets the main page cache. Decided when finishing starts, by the size
  the file has reached; the engine passes its memory reading
  (`flown6_case::writer::set_memory_probe`). The content of the file does not depend on it
  (test `temp_store_does_not_change_the_file`).

## Downloads and compression (2026-11-26)

### Downloads of file contents and media

File contents (`/api/files/content`) and media items read from the image (`/media/<sha256>`)
are streamed from a blocking thread through a bounded channel (`media::blocking_stream`); media
from the media store are read asynchronously (`FileStream`). No size limit any more: whole files
of any size and ranges of any length (formerly 256 MiB whole, 16 MiB per range, media from the
image 256 MiB – larger ones were "not available").

- **Tuning** (`media::Tuning::for_machine`, from the available memory and cores at the first
  download): chunks of 1 MiB (256 KiB below 1 GiB available), four chunks in flight per
  download (≈ 6 MiB per stream at most), streams at once `cores × 8` (32–256), at most an
  eighth of the available memory in buffers. Measuring machine (32 cores, ~26 GiB available):
  1 MiB × 4, 256 streams. Above the limit a request waits up to 30 s, then 503 with
  `Retry-After`.
- **SHA-256 check of media from the image**: the first request covering a whole item (a plain
  GET or the `bytes=0-` every browser sends for video) streams and hashes in one pass; the last
  chunk is held back until the hash is final and only sent on a match, so a mismatch ends as a
  broken transfer (`Content-Length` not reached), never as a complete response. Then the item is
  cached as verified and any range comes directly. Other ranges of an unverified item wait for
  a running check (one per item, `PENDING`) or read and hash the item once themselves; a check
  whose client left finishes at disk speed for those waiting. Before, every first request read
  and hashed the whole item before the first byte, and a full download read it twice.

Measured 2026-11-26: 1.5 GiB file in a directory image, page cache warm (`dd` 2.6 GB/s,
`sha256sum` ~1 GB/s), client on 127.0.0.1 discarding the body, **debug build** and a machine
under heavy load from parallel builds (load 35–70 on 32 cores) – absolute numbers are far below a
release build and noisy; best of three:

| | 256 KiB × 4 (round 1) | 1 MiB × 4 (now) | 1 MiB × 8 | 4 MiB × 8 |
|---|---|---|---|---|
| file content, 1 download | 468 MB/s | 576 MB/s | 503 MB/s | 544 MB/s |
| file content, 8 at once (sum) | 1,218 MB/s | 1,463 MB/s | 1,402 MB/s | 1,627 MB/s |
| image media, first GET (hash while streaming) | 420 MB/s | 590 MB/s | 545 MB/s | 492 MB/s |
| image media, verified, 1 | 450 MB/s | 590 MB/s | 575 MB/s | 496 MB/s |
| image media, verified, 8 at once | 1,511 MB/s | 1,652 MB/s | 1,269 MB/s | 1,593 MB/s |
| media store, 1 | 374 MB/s | 686 MB/s | 612 MB/s | 300 MB/s |
| media store, 8 at once | 1,438 MB/s | 1,781 MB/s | 1,463 MB/s | 1,503 MB/s |

The first GET of an image media item now runs at the speed of a verified one (before: the
whole item was hashed before the first byte; items over 256 MiB were refused). Before round 1 a
range from the image was read into memory whole; 16 MiB ranges in sequence reached 420–500 MB/s
in the same setup. In the debug build the server's CPU (hyper, tokio unoptimized) is the limit,
not the chunk size; to do: repeat on a release build on an idle machine, NVMe and 10 GbE.

### Compression

Browser access (server mode, `net::browser::router`, which also carries every case answer under
`/c/<handle>/`) compresses answers with brotli or gzip (tower-http, `assets::compression`,
level 3) when the client accepts it. The local viewer does not: it listens on 127.0.0.1 only,
where compression is pure CPU — measured with release builds on a 1M-record case, meta went from
50 to 86 ms and the map from 12 to 28 ms per request with compression, list pages +2–4 ms.
Compressed in browser access: JSON and text (meta, lists, tree, timeline, CSV export
streamed on the fly in bounded memory) and the UI's text files. Never: responses with
`Accept-Ranges` (file contents, media), `206`/`Content-Range`, answers with a
`Content-Encoding` (PMTiles), types that are already compressed (images, video, fonts, ZIP,
PDF), bodies under 1 KiB. ETags are weak (`W/`), so 304s work across encodings;
`Vary: Accept-Encoding` is set.

Level, measured with the same algorithms (Python zlib/brotli, same loaded machine) on a meta
answer of 3.5 MB and the 4.7 MB UI bundle:

| | meta: size | meta: time | bundle: size | bundle: time |
|---|---|---|---|---|
| gzip 1 | 679 KB (5.2×) | 104 ms | 1,719 KB (2.7×) | 388 ms |
| gzip 6 (default) | 509 KB (7.0×) | 239 ms | 1,452 KB (3.2×) | 765 ms |
| brotli 1 | 558 KB (6.4×) | 33 ms | 1,633 KB (2.9×) | 147 ms |
| **brotli 3** | **482 KB (7.3×)** | **51 ms** | **1,463 KB (3.2×)** | **269 ms** |
| brotli 4 | 435 KB (8.2×) | 106 ms | 1,335 KB (3.5×) | 1,173 ms |
| brotli 11 (crate default) | 331 KB (10.7×) | 40 s | 1,087 KB (4.3×) | 36 s |

(Times inflated by the machine's load; on an idle machine roughly a third.) Brotli 3 saves
86 % of the meta bytes at the lowest cost per byte saved; 3 MB less per meta request is ~2.4 s
at 10 Mbit/s (WAN, VPN) and ~25 ms at 1 Gbit/s, for some 15–50 ms of CPU – a gain from a LAN
downwards, a loss on 127.0.0.1 (hence local viewer without compression). Assets under `assets/` are cached by the browser for a
year (immutable), so the bundle is compressed once per browser.
