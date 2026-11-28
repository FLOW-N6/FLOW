# ADR 0083: Search indexes of the case index in files of their own

Status: accepted, implemented (2026-11-25) · extends: 0033 (case with several exhibits),
0067 (content index), 0075 (several exhibits at once)

## Context

Building the case index ran on one core. Measured with two synthetic exhibits (5.0 M records,
local SSD): copying the tables 17 %, timeline 4 %, full-text index 40 %, indexes 34 %, rest 5 %.
With the content index (ADR 0067, on by default from 1,000,000 records) the two FTS5 builds were
by far the largest part: on a large multi-exhibit case (~27 M records) the content index alone took 64 min,
everything else 26 min.

SQLite writes one database file from one connection at a time, and FTS5 tokenizes on one thread.
As long as the search indexes are tables of the index file, they can only be built after the
copying and before (or after) the indexes, one after the other.

## Decision

The search indexes of a **case index** live in files of their own next to it:

```text
fall.index.db            case index (tables, derived structures)
fall.index.db.fts        full-text index `artifacts_fts`
fall.index.db.content    content index `artifacts_trigram` (only if switched on), part 0
fall.index.db.content.1  … its further parts (up to four in all)
```

- Each file is written by a thread of its own, **straight from the exhibits' case files**, while
  the main thread copies the tables and builds the indexes. The record IDs in the case index are
  known in advance (each exhibit is shifted by the highest ID before it), so the threads need
  not wait for the copying. The build checks the planned shift against the real one per exhibit.
- Both tables are **contentless** FTS5 tables (`content=''`): an external-content table cannot
  name a table in another database file. Nothing reads column values of the search tables; the
  viewer takes `rowid` of the hits and reads the record from `artifacts`.
- Every connection to the case index gets the files attached read-only as `search_fts` and
  `search_content` (`flown6_case::search::attach`, called by `open_read_only`). Queries name the
  tables without a schema and find them like tables of the index itself: no query changed.
- **The content index in parts:** on real data it is by far the most expensive step (trigrams of
  every character of every record, one thread: three real exhibits with 1.3 M records needed
  1156 s for it, everything else was done after 115 s). It is therefore split: blocks of 4096
  record IDs go to the parts in turn, each part is a file written by its own thread. The number
  of parts follows the cores (cores − 2, at most 4; `FLOWN6_CONTENT_PARTS` overrides) and is
  written into each part; an append keeps the number the index has. A query asks all parts with
  one bound search expression (`flown6_case::search::content_match_sql`); the state of the index
  is the lowest of its parts.
- **Belonging together:** `meta.search_files` of the index and `side_meta.token` of each file
  hold the same random token, renewed on every build. A file with another token is not attached.
  A missing or foreign full-text file makes the index stale (`index_plan`: "full-text index
  missing"), a missing content file is simply built again.
- The files follow the index everywhere: `.partial` while building, `fall.index.next.db.*` next
  to an open index, removal, the portable package (with their hashes in the manifest).
- **Content index later:** switched on for an existing index, the file is built from the index in
  chunks; the index file itself is no longer written for it. Connections opened before attach
  the file when they first ask for its state. Switched off, the file is deleted (if a viewer under
  Windows keeps it open: emptied, which counts as absent).
- **Older indexes** (index version 3, search tables inside) are read and appended to as before.
  Only a rebuild writes the new form (index version 4). An older program finds a version it
  does not know and rebuilds in its own form.

The **case file of an exhibit** is unchanged: its full text stays inside (one file that stands
alone, canonical layer and schema untouched).

## Also done: duplicate groups in one pass

Finishing a case file had become much slower since schema 10: the duplicate groups (ADR 0072)
were computed by SQL window functions over a temporary table, two sorts over all records inside
SQLite. Now one pass reads the records, hashes `data` and groups in memory (40 bytes per
record). Same result (compared on two real case files and the
synthetic one): 21 s → 2 s for 3.4 M records. The same code computes the groups of an older
exhibit when the case index is built.

## Also done: indexes sorted on several cores

`PRAGMA threads` was set, but both builds sorted in memory (`temp_store = MEMORY`), where SQLite
uses one thread whatever `threads` says, and in one run as large as the page cache (512 MiB).
Now the build of the case index and the writer of a case file sort in temporary files, in runs
of 16 MiB (`derived::SORT_RUN_KIB`, the page cache is made that small while indexes and sorted
inserts run): each run is sorted by a helper thread while the table is read on, and small runs
fit the processor's cache. The index content is the same.

The temporary files lie in the system's temporary folder and take about the size of the index
being built. If there is no room, the build of the case index starts again and sorts in memory;
`FLOWN6_SORT_IN_MEMORY=1` does so from the start (also for `flowN6 run`).

## Consequences

- Building the case index uses up to three cores instead of one; see docs/performance.md for the
  numbers.
- Up to six files instead of one. Copying a case folder by hand must take all of them; if the
  full-text file is left behind, the index is rebuilt on the next open (with the usual
  confirmation in FLOW).
- The exhibits' case files are read by up to three threads at once while building. On a slow
  drive this is the same amount of data as before (copy, full text, content index each read the
  record data once), now at the same time.
- Peak memory rises by the buffers of the FTS5 builds (64 MiB each) and their page caches
  (128 MiB each), with four parts of the content index about 1 GB in all; sorting in temporary
  files instead of in memory lowers it again.
- Every connection to a case index has up to five more attached databases (SQLite allows ten;
  the sidecar is attached too).
- The content filter runs one index lookup per part instead of one.

## Not done

- Building one FTS5 index on several threads and merging the segments: needs the internal
  segment format of FTS5.
- Several full-text files: the full text is ranked and counted in many places of the viewer,
  and it is not the bottleneck (34 s against 1156 s in the example above).
- Keeping the indexes on `artifacts` up to date while inserting instead of building them at the
  end: measured, slower (docs/performance.md).

## Addendum 2026-11-27: folding of German spellings (opt-in)

`Grüße`, `Grüsse` (Swiss spelling) and `Gruesse` (transliteration) are one word. The full-text
index (`unicode61`, diacritics removed) kept them apart: `gruße`, `grusse` and `gruesse` were three
tokens, so a search found only one spelling, and the highlighting in the UI (a plain substring
match without diacritic folding) did not even mark "Fähre" for the hit `fahre`.

### Decision

- A custom FTS5 tokenizer **`flown6_fold`** (crates/flown6-case/src/fold.rs) wraps `unicode61`
  with the same options and word boundaries. On the document **and** the query side it writes
  `ß`/`ẞ` as `ss`, and a word with an umlaut (`ä ö ü`, precomposed or with a combining
  diaeresis) gets a second token at the same position (`FTS5_TOKEN_COLOCATED`) with the umlaut
  written out: `Grüße` → `grusse` + `gruesse`. A query word matches when one of its forms equals
  one of the document word's forms, so the three spellings find each other, `Grusse` keeps
  finding `Grüße`/`Grüsse` as before, and prefix search and phrases work on both forms. Other
  diacritics and scripts are handled exactly as by `unicode61`.
- **Opt-in, applied on (re)build.** Without the option nothing changes: existing case files and
  case indexes keep their plain `unicode61` table and search as before.
  - Single case file: `flowN6 run --fts-fold` (`FLOWN6_FTS_FOLD=1`), FLOW Processing checkbox
    "Full-text search: German spelling variants" (`ftsFold` in the run request). The case
    file's `artifacts_fts` is created with `tokenize='flown6_fold'`.
  - Case (several exhibits): `fall.json` `ftsFold: true` (missing = off), set by
    `flowN6 fall index --fts-fold on|off`, the case settings dialog in FLOW's case list
    (`POST /api/launcher/fall/fts-fold`, starts the index update in the background) or a
    Processing run into the case with the option on (switches it on, never off). The index
    plan compares the setting with the tokenizer of `fall.index.db.fts` (or of the table inside
    an index of an older version) and asks for a rebuild while they differ (reasons "full-text
    folding switched on/off"); appends keep the tokenizer of the existing file. The case index
    re-tokenizes every record from the exhibits' data, so it folds the same way whatever the
    exhibits' own case files do.
  - `flowN6 merge` keeps the folding if one of its sources has it.
  - A salvage of a damaged case file (ADR 0065) rebuilds the full-text table from its own
    schema statement and so keeps the folding.
- The tokenizer is registered on every SQLite connection of the process (SQLite automatic
  extension, from `pool::tune_sqlite` at program start and from `untrusted_schema` on every case
  connection). Whether a case folds is read from the schema (`sqlite_master.sql` contains
  `flown6_fold`), never from a separate flag that could disagree.
- `/api/meta` reports `ftsFold`; FLOW Explore's highlighting (`web/src/fold.ts`, used by every
  highlighting path: table cells, summaries and readable values, record viewer, documents)
  compares the same forms. Independent of the option it now also folds case and diacritics like
  `unicode61` (`fahre` marks "Fähre").
- HTML export (sql.js, FTS4 without custom tokenizers): for a folding case `wb_fts` gets two
  columns, `data` with ß → ss and `folded` with the umlauts written out too, and the query asks
  for both forms of each word (`("grusse*" OR "gruesse*")`). That is the same match rule as the
  tokenizer. Plain cases keep the one-column table.
- The content index (`artifacts_trigram`, substring filter "contains", ADR 0067) is not
  affected: it compares substrings literally (`LIKE`) by design, in single case files and case
  indexes alike.

### Measured

Full-text build of the synthetic 3.3 M record case (`INSERT … SELECT` into a contentless FTS5
table plus `optimize`, warm page cache, local SSD; 11 % of the records contain an umlaut or ß):

| | insert | optimize | size |
|---|---|---|---|
| `unicode61` | 24.5–26.1 s | 3.3–4.5 s | 419.6 MB |
| `flown6_fold` | 29.1 s | 3.6 s | 420.7 MB (+0.3 %) |

Worst case, 1 M records of German text only (20 words each, about half of them with an umlaut
or ß): 2.8 s → 4.5–4.8 s and 64.7 MB → 90.3 MB (+40 %): every umlaut word is indexed twice.
Query time is unchanged in practice (one more colocated term per umlaut word of the query).

### Consequences and limits

- Other SQLite programs cannot query `artifacts_fts` of a folding case file or the
  `fall.index.db.fts` of a folding case ("no such tokenizer: flown6_fold"); every other table
  stays readable. The case file stays a plain SQLite file.
- The full-text tables of transcripts and translations in the sidecar (ADR 0071) are not
  folded.
- Only German umlauts and ß are expanded; other transliterations (e.g. `å` → `aa`, `ø` → `oe`)
  are not, so as not to merge words of other languages.
