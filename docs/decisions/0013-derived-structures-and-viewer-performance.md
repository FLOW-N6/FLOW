# 0013 – Derived structures (schema 5), connection pool, hash in the background

Date: 2026-11-04 · Status: accepted

## Context

On a case with 3.4 million artifacts (1.2 million chat messages in 6,500 conversations, 4.1 million
timeline events) the Viewer was unusable: conversation list over 5 minutes, timeline 4–5 s,
deep pages 15–40 s, sorting by type 20–40 s, startup only after the SHA-256 of the whole file.
Causes:

- Every list recomputed aggregates over all rows (conversations 4× per request, plus one
  participant query over all messages per row); the timeline used a `UNION ALL` with `julianday(json_extract)`
  per row and field.
- `ORDER BY a.ts IS NULL, a.ts DESC` disabled the index; whole rows including `data` were sorted.
- One connection behind a mutex: one slow query held up all others, even when the
  browser had long since discarded it.

The canonical data layer (§3.4, §5) provides derived structures for exactly this: computed at
import completion, never input, and the UI also works without them.

## Decision

**Schema 5, migration `005_derived.sql`.** `CaseWriter::finish` computes, after the indexes and before the
full-text index (`flown6_case::derived`):

| Table | Content | Serves |
|---|---|---|
| `description_stats` | per description: number, count, with time, with error, time span (§3.4 `artifact_collection_stats`) | counters, tree, `meta`, `total` without filters |
| `segments` | per job (description × source file): count and ID range | sorting by type and path as arithmetic |
| `event_fields`, `events` | per description and time field a number with a label; one event per artifact and field, primary key `(t, artifact_id, f DESC)`, index `(f, artifact_id)` | timeline list, sorting and "time field" filter |
| `time_counts` | count per hour and day for `artifacts.ts` (per description) and for events (per field) | histogram, tracks, day counters |
| `threads`, `thread_messages`, `thread_participants` | per conversation the values of the previous aggregation including the participant line; mapping message → conversation; all names | conversation list, header, messages, filters |
| `locations` | valid numeric coordinates of the map descriptions | map |

Plus the indexes `artifacts_ts (ts, id, description_id)` (default sort and scope without
table access) and `artifacts_desc_ts (description_id, ts)` instead of `artifacts_desc`.

- **Same results, both ways.** The derived values are produced with the same SQL expressions as
  the live queries (`julianday` for time fields, `CAST(json_extract …)` for thread, sender,
  recipient, coordinates) or with a provably identical computation in Rust (min/max over text in
  byte order, participant line with 50 names each). The integration test `flown6-view/tests/derived.rs`
  compares, for about 750 requests, the JSON of schema 5, schema 5 with `ViewOptions::live` and a case file
  rolled back to schema 4. `web/scripts/compare.mjs` compares server and sql.js for a
  new and a rolled-back demo case.
- **Determinism.** Sorted inserts, IDs by description and field or by thread. The writer keeps the counters per
  description and job as well as the hourly series while inserting. `PRAGMA threads`
  (helper threads of the SQLite sorter) does not change the result; all sort keys are unique.
  `tests/determinism.sh` and a run with 28 versus 3 threads on the large case are byte-identical.
- **Full-text index** with a 64 MiB buffer and without intermediate merges (`hashsize`, `automerge` in
  `artifacts_fts_config`): fewer segments, about a quarter faster, no free pages. `VACUUM`
  now runs only if more than 2 % of the pages are free (the decision depends only on the content).
- **Older case files** (schema ≤ 4) open as before; the Viewer then computes live, with the
  improvements below (default sort via the index, IDs first then rows, participants per page
  instead of per row, cache).

**Viewer queries.**

- Lists first fetch the IDs of a page (via indexes, without `data`), then the corresponding rows. The
  default sort `a.ts DESC, a.id DESC` is equivalent to the old one (NULL is smaller than any number
  in SQLite) and runs via `artifacts_ts`, even at offset 3 million.
- Sorting by type or path without filters: the artifacts of one job have contiguous IDs, so the
  order "type or path, then ID descending" is a sequence of ID runs (`segments`); no
  query needed. The timeline's time-field sort likewise works per field via `events_field`. If the conditions
  are violated (gaps, overlap), SQLite sorts.
- Columns from `data` (`d.<field>`, content) have no index: the key is computed once per row
  (`MATERIALIZED`), and the whole order is cached for further pages.
- Time ascending: two parts (with time via the index, without time by ID); in the timeline the
  primary key provides the time order, and only equal times at the edge of the page are re-sorted.
  Since 2026-11 the list order is `a.ts IS NULL, a.ts ASC, a.id ASC`, the exact mirror of the
  default order within the timed and the untimed block (before: equal times by ID descending): a
  page is the reversed page of the default order and uses its seek anchors (deep pages 0.3–1.9 s →
  ~10 ms on 3.3 M records).
- "Merge duplicates" (default) with sorting by type or path: the ID runs without the IDs of the
  duplicates (few, read once), instead of `ORDER BY … OFFSET` per page (deep pages 4–14 s → under
  100 ms). With other filters (a search) counts, tree and histogram are computed without the
  `NOT EXISTS (duplicates)` clause and the matching duplicates are taken off afterwards.
- Histogram and tracks without filters from `time_counts`: whole days and hours from the table, only
  partial hours at the edge of a bucket live via the index. With filters, one pass.
- Annotation filter as a set query (`a.record_key IN (SELECT …)`), full text with many hits via
  the index's time order (`+a.id IN …`), large scopes in the timeline via the primary key.
- `total` without filters from the counters; otherwise counted and cached per identical query
  (LRU, 512 entries, discarded on every change in the sidecar). `includeTotal=false` (§6.2) does not
  count; the UI sends it for subsequent pages.

**Server.**

- A pool of read connections (`flown6-view/src/pool.rs`, no additional crate): 4–12 depending on
  cores, four of them opened in the background after startup; if all are busy, a query gets
  an additional connection (up to four times as many) instead of waiting. Each is, as before, `READ_ONLY` +
  `query_only` with the sidecar attached read-only as `notes`, plus memory mapping (`mmap_size`) so that the
  connections share pages. `temp_store = MEMORY` only from schema 4: with older case files
  the switch would delete the temporary compatibility views.
- Cancellation: if the client discards a request, the handler's future is dropped; a guard then calls
  `sqlite3_interrupt` on the connection. The same after a 120 s time budget (`503`, `code: timeout`).
  The UI cancels superseded queries with `AbortController`.
- Weak ETags (session, revision, media store present, URI) with `Cache-Control: private, no-cache`
  and `304` on `If-None-Match` (§6) for `meta`, tree, histogram, conversations, map, tracks, tags,
  notes, bookmarks and reports. The revision increases on every change in the sidecar and when the hash
  is settled. Lists with media get none: their availability changes if
  `flowN6 extract` runs during the session.

**Case file hash in the background.** `AppState::open` no longer hashes synchronously. The server is ready
immediately; a thread computes the SHA-256 (reading and hashing overlapped, 4 MiB blocks), then binds the
sidecar, determines the warning and rewrites old `a:` targets (ADR 0012) as previously done on opening.
Until then `/api/meta` reports `caseSha256: null`, `caseSha256Pending: true`; the UI shows
"Computing SHA-256 …" and polls. Only the file's real hash is shown, never a
cached one; reports wait for it. The hash is recomputed on every open; a
cache keyed by path, size and timestamp would not notice a modified file with a reset timestamp.

## Consequences

- Older Viewers reject schema 5. The case file grows by about 16 % (measurement case: 2.18 → 2.55 GB;
  indexes with `description_id` as text, `events` and `events_field` about 70 MB each).
- On the measurement case `flowN6 run` needs about 13 s for the derived structures, but is faster overall
  than before (88–113 → 65–68 s, peak memory 4.4 → 2.8 GB), because full-text index and
  `VACUUM` became cheaper.
- The UI still loads tables incrementally (scrolling loads the next page); jumping to an arbitrary
  position among millions of rows via the scroll bar is not implemented. Deep pages
  would now be fast enough for it.
- Measurement method and numbers: `docs/performance.md`, generator and measurement script under `tools/perfgen/`.

## Open

- Sorting by fields from `data` (e.g. sender) and the content filter (`f.summary`, substring over
  the whole JSON) still read all rows in scope (1–2 s for 1.2 million rows, then from the
  cache). An index per field would be possible, but only sensible for selected fields.
  As of 2026-11-15: both still read all rows, but split across up to 8 connections
  (0.2–0.4 s); numbers in [performance.md](../performance.md).
- Message histories are loaded page by page (`offset`/`limit`, newest first), attachments separately; previously
  a history was cut off at 20,000 messages and cost 15 MB of JSON.

## Addendum 2026-11-17: full order of data-field sorts in the background

Page 1 of a sort by a field from `data` (or the content) reads only the first rows; the first
deeper page needed the whole order (about 3 s for 1.76 M records), afterwards kept in `IdLists`.
Now serving page 1 starts one background pass (`crate::full_sort`) that computes that order and
puts it into `IdLists`:

- One pass per case; a pass for another data-field sort cancels the running one, and an explicit
  other sort (page 1 with a different `sort`) cancels it too. It stops when the revision changes
  (the key contains it) or the case is closed.
- Low priority: own connections (at most half of the split query's helpers, never the pool's),
  waits until no request has run for 300 ms and pauses every 65,536 rows while requests run
  (`activity`).
- Only lists from 20,000 rows that fit the 64 MiB budget of `IdLists` (by the known count,
  otherwise the ID ranges of the split query).
- A deep page arriving while the pass for its own order runs waits for it (and lifts the pauses)
  instead of sorting a second time.

Measured on a 3.7 M record case (largest description 1.76 M records, `d.path`): deep page (offset
50 %) 2.7–3.9 s before → 7 ms when requested 8 s after page 1; requested 0.5 s after page 1 it
waits for the pass (3.1 s, as before, without computing twice). A pass took 2.9–3.4 s.
The API's errors are now uniformly `{error, code}` below `/api/` (`api_errors`): also the
framework's own rejections (path/query/body, `405`, unknown routes); map tiles and non-API routes
are unchanged.
