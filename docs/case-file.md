# The case file (`case.db`)

A case file is **one SQLite file**, written by `flowN6 run` and never modified afterwards.
It is readable without FLOW (`sqlite3 case.db`, DB Browser for SQLite, Python) and contains everything
needed to trace each artifact back to the byte in the image – including a complete copy of every
description file used.

```text
fall/
  case.db          the case file (schema version in meta.schema_version)
  run.json         run report: catalog version, hits, errors, untouched files, SHA-256 of case.db
  case.media/      media store from `flowN6 extract`: <aa>/<sha256>, byte-identical to the original
  case.media.zip   or: the same store as an uncompressed ZIP (entries <aa>/<sha256>), plus
  case.media.idx   the index for the viewer – this is how portable cases store it (ADR 0036)
  case.notes.db    viewer sidecar: tags, bookmarks, notes, reports, settings, list matching
```

The folder is self-contained: FLOW Explore opens it without the image and without the catalog. For
handing it over, `flowN6 portable` builds a package from it with all media and the viewer
([ADR 0032](decisions/0032-portable-case.md)); there the media are stored as one uncompressed ZIP file
([ADR 0036](decisions/0036-media-store-as-zip.md)). If both the folder and the ZIP exist, the viewer
looks in the folder first.

Several exhibits form a case folder with `fall.json`, `fall.index.db` and `fall.notes.db`
([ADR 0033](decisions/0033-case-with-several-exhibits.md)). `fall` (German for *case*) is the fixed
technical name for that folder format, used in the command `flowN6 fall` and the file names; `case`
alone always means the case file of one exhibit.

## Tables

| Table | One row per | Important columns |
| --- | --- | --- |
| `meta` | key | `schema_version`, `engine_version`, `engine_build` (git commit of the program build, `+dirty` for a modified tree, `unknown` without git; missing in older cases), `catalog_commit`, `catalog_content_hash`, `image_hash` (empty, the image is not hashed), `image_stored_hashes` (JSON `{"md5", "sha1", "sha256"}`, only those present: the hashes the acquiring tool stored in an E01/Ex01 or AFF4 container, as stated there and not recomputed by the run – `flowN6 image verify` checks them; missing for other formats; also in `run.json` › `image.stored_hashes`), `image_kind`, `hash_algos` (e.g. `sha256,md5`; from schema 2), `preview_tools` (external tools for thumbnails with version, `; `-separated: ffmpeg for HEIC/video, pdfium for the first page of PDFs, e.g. `ffmpeg 6.1.1; pdfium 150.0.7890.0 sha256:0123456789abcdef`; empty if none), `doc_previews` (`on`/`off`: preview images for documents generated during the run, [ADR 0029](decisions/0029-document-thumbnails.md); missing in older cases), `created_at`, `systems` (JSON: detected systems with platform and name including version, e.g. `[{"platform":"ios","name":"iOS 17.4"}]`; prefills the verification, [ADR 0024](decisions/0024-verification-on-the-device.md)) |
| `source_files` | file in the image that something was read from | `path` (in the image), `size`, `sha256`, `md5` (empty if not selected), `sha1` (from schema 2, NULL if not selected), `mtime`/`ctime`/`atime`/`btime` (Unix seconds), `inode`, `local_times` (from schema 11: comma-separated names of the times that are local wall-clock time with an unknown zone, stored as if UTC – FAT, exFAT entries without the UTC-offset flag, classic HFS; NULL if all are UTC), `mtime_ms`/`ctime_ms`/`atime_ms`/`btime_ms` (from schema 12: the same times in Unix milliseconds where the file system keeps sub-second precision, else NULL), `fn_mtime`/`fn_ctime`/`fn_atime`/`fn_btime` (from schema 12: NTFS `$FILE_NAME` times in Unix milliseconds, NULL for other file systems), `hash_note` and `hashed_bytes` (from schema 12, see below) |
| `descriptions` | description file used | `id`, `version`, `sha256`, `yaml` (complete copy) |
| `artifacts` | artifact | `description_id`, `source_file_id`, `source_ref`, `ts` (nanoseconds UTC), `data` (JSON), `error`, `record_key`, `time_raw` (from schema 4), `raw_values`, `origin` (from schema 11, see below), `local_times`, `ts_field` (from schema 12, see below) |
| `description_files` | file with a selected variant, an uncovered structure, an error or a note (from schema 3) | `description_id`, `source_file_id`, `variant`, `uncovered`, `detail` (JSON, names and messages only, no contents: `reason` and `tables` of an uncovered structure; from schema 11 also `error` – reading the file ended early, the records read up to then are in the case file, the file is incomplete – and `notes` – limits of the reading, e.g. of the WAL history) |
| `media` | media file (by hash) | `sha256`, `md5` (empty if not selected), `sha1` (from schema 2), `mime`, `size`, `source_file_id`, `thumb` (JPEG ≤ 32 KB) |
| `artifact_media` | link artifact → medium | `artifact_id`, `media_sha256`, `field` |
| `artifacts_fts` | full-text index (FTS5) over `artifacts.data` | `SELECT rowid FROM artifacts_fts WHERE artifacts_fts MATCH 'hello'` |
| `perceptual` | image medium with perceptual hash (from schema 7, [ADR 0019](decisions/0019-list-matching-and-similarity-index.md)) | `sha256`, `pdq` (64 hex), `dihedral` (8 × 64 hex, comma-separated), `quality` (0–100), `color` (48 bytes); version in `meta.perceptual_version` |
| `video_frames` | still of a video's filmstrip (from schema 9, [ADR 0041](decisions/0041-each-file-once-duplicates-filmstrips.md)) | `sha256` (medium), `idx` (0–9), `t_ms` (position in the video, ms from start), `jpeg` (edge ≤ 320 px); ten per video, 8 % margin (at most 3 s), evenly spaced; empty without ffmpeg |

### Derived structures (from schema 5)

Computed when the run finishes, deterministic, no new information: precomputed answers to the viewer's
frequent questions ([ADR 0013](decisions/0013-derived-structures-and-viewer-performance.md)).
Readers that do not know them lose nothing; for older case files without them the viewer computes live.

| Table | One row per | Important columns |
| --- | --- | --- |
| `description_stats` | description | `id` (number by `description_id`), `description_id`, `n`, `timed` (with `ts`), `errors`, `min_ts`, `max_ts`, `deleted` (from schema 6: recovered from earlier states, `source_ref` `recovered:…`), `duplicates`, `duplicates_deleted` (from schema 8: duplicates, and how many of them are deleted) |
| `duplicates` | duplicate record (from schema 8, [ADR 0041](decisions/0041-each-file-once-duplicates-filmstrips.md)) | `artifact_id`: same content (`data`) as another record of the same description, which is kept (not deleted before deleted, otherwise smallest ID); in the case index per exhibit |
| `dup_groups` | record with at least one duplicate in the same description (from schema 10, [ADR 0072](decisions/0072-duplicate-groups.md)) | `artifact_id` (primary key), `rep` (representative, the record shown by default), `ord` (rank in the group, 0 = representative: not deleted before deleted, regular file before shadow copy / earlier state, before cache/temporary folders, before carved; then earliest time, then smallest ID), `n` (group size), `by_hash` (1: files with the same content by SHA-256 of the medium, any path; 0: identical `data`); index `dup_groups_rep(rep, ord)`; `duplicates` holds every record with `ord > 0`; in the case index per exhibit |
| `file_once` | record that "Each file once" hides without further filters (optional, [performance](performance.md)) | `artifact_id` (primary key), `mask` (bit 1: hidden without, bit 2: with "Merge duplicates"), `t` (time of the record in ms, for the histogram); a preferred view of the same file (same `source_file_id` and `source_ref`, smaller rank, then smaller ID) shows it; empty if fewer than two descriptions have a file rank |
| `media_sets` | source × description × duplicate flag × set of MIME types (optional, [performance](performance.md)) | `source` (exhibit prefix in the case index, otherwise empty), `description_id`, `dup` (1: records in `duplicates`), `mimes` (JSON array, sorted, without duplicates; `""` for a medium without MIME type, empty array for links without a media row), `n` (records with linked media); primary key over the first four columns, `WITHOUT ROWID` |
| `exhibit_stats` | exhibit × description (case index only, built since 27 November 2026) | `prefix` (exhibit), `description_id`, `n`, `deleted`, `duplicates`, `duplicates_deleted`, `timed`, `min_ts`, `max_ts` (as in `description_stats`; NULL for exhibits added before the time columns, which are then counted live until a rebuild); primary key `(prefix, description_id)`, `WITHOUT ROWID`. The navigation, the histogram and the timeline total filtered to exhibits read it instead of counting their records; an index without it counts live until it is rebuilt |
| `exhibit_time_counts` | exhibit × hour or day × description (case index only, since 27 November 2026) | `prefix` (exhibit), `level`, `slot`, `series` (`description_stats.id` of the case index), `n`: the `time_counts` kind 0 of the exhibit's case file; primary key `(prefix, level, slot, series)`, `WITHOUT ROWID`. The histogram of the list filtered to exhibits is summed from it |
| `segments` | job (description × source file) | `description_id`, `source_file_id`, `n`, `min_id`, `max_id` (contiguous IDs) |
| `event_fields` | time field of a description's timeline | `id`, `description_id`, `field`, `label` (label or field name), `is_primary`, `n`, `min_id`, `max_id` |
| `events` | artifact × time field with a value | `t` (milliseconds UTC), `artifact_id`, `f` (`event_fields.id`) |
| `time_counts` | hour or day × series | `kind` (0 = `artifacts.ts` per `description_stats.id`, 1 = events per `event_fields.id`), `level` (3600000, 86400000), `slot` (floor(ms / level)), `series`, `n` |
| `threads` | conversation (`views.chat`) | `description_id`, `thread`, `last_ts`, `n`, `att`, `first_id`, `path`, `sha256`, `participants` |
| `thread_messages` | message | `artifact_id`, `thread_id` |
| `thread_participants` | conversation × name | `thread_id`, `name` (sender and recipient) |
| `locations` | map point (`views.map`) | `artifact_id`, `description_id`, `lat`, `lon`, `t` (milliseconds: `views.map.time`, else the primary time), `label` |

```sql
-- conversations, most recent activity first
SELECT description_id, thread, n, participants FROM threads ORDER BY last_ts DESC LIMIT 20;
-- events of one day across all time fields
SELECT e.t, ef.description_id, ef.field, e.artifact_id FROM events e JOIN event_fields ef ON ef.id = e.f
WHERE e.t >= 1772352000000 AND e.t < 1772438400000 ORDER BY e.t;
```

**`source_ref`** locates the row in the source file: `rowid:<n>` (SQLite, rowid of the grain table:
the table of the `key: true` column, otherwise the first table after `FROM`),
`key:<value>` (SQLite, value of the `key: true` field where the query has no rowid – a view, `WITH`,
DISTINCT, GROUP BY, an aggregate or window function of the outer SELECT, a compound query, or
`rowid`/`_rowid_`/`oid` are all real columns of the table), `row:<n>` (SQLite, position in the result
if there is not even a key value; rules in the [description format](description-format.md)), a
JSONPath such as `$.items[3]` (plist/json/xml/binary), `key:<hex>` (LevelDB) or `<offset>:<length>`
(whole file). Rows of earlier states carry `recovered:<state>:` before it (`recovered:wal2:rowid:5`,
`recovered:main:key:17`). Case files from before 2026-11-27 may carry `row:<n>` for queries that
now yield `rowid:` or `key:` ([ADR 0012](decisions/0012-record-key-raw-time-media-match.md), addendum).

**`data`** contains all fields of the description file, typed: datetime as UTC text
(`2026-10-20T14:03:12.123Z`), blobs only as `{"len", "sha256"}`. A value that cannot be converted is
`null`, and `error` states which field and why (`timestamp: \`yesterday\` is not a number`).
**`time_raw`** keeps the raw value of every datetime field as the source delivered it (JSON object
`{field: value}`), also where `data` holds `null` because the value was a placeholder (0, Unix 0,
outside year 1–9999) or could not be converted.
**`raw_values`** (from schema 11, [ADR 0088](decisions/0088-raw-values-wal-origin-local-times.md)) does the same
for the other fields, but only where the stored value differs from the source: a failed conversion (the
full raw value; `error` names at most 24 characters of it), a code mapped through `values:` and a `zero_null`
placeholder; NULL if there is none.
**`origin`** (from schema 11) is `wal` for a record whose content exists only in the SQLite WAL next
to the database, not in its main file (committed, not yet checkpointed); NULL otherwise. It does not change
`source_ref` or `record_key`.
**`local_times`** (from schema 12, [ADR 0088](decisions/0088-raw-values-wal-origin-local-times.md) addendum)
names the datetime fields of the record (description attribute `tz: local`) whose value is local wall-clock
time with an unknown zone, stored as if UTC (in `data` and `ts`); comma-separated, NULL if there is none.
**`ts_field`** (from schema 12) names the field `ts` came from when the primary time field was empty and `ts`
fell back to the next timeline field with a value; NULL when `ts` comes from the primary field or is NULL.
**`source_files.hash_note`** (from schema 12) says why the hashes do not cover the whole recorded size:
`not hashed: <reason>` (`sha256`, `md5` empty, `hashed_bytes` 0; e.g. a fully sparse file of 1 GiB or more,
or a file whose content is unknown) or `partial: <reason>` (the hashes cover the first `hashed_bytes` bytes:
a recorded size larger than the allocated data plus the whole volume is implausible, only the allocated data
is read). Such a file keeps its row with name, size and times; its record carries no `sha256`, and a partial
hash never counts for duplicates or hash lists. NULL when the whole file was hashed.

## Carved files

Files from carving ([ADR 0028](decisions/0028-deleted-files-and-carving.md)) are deleted
files like any others: `source_files.path` `[deleted]/carved/<ext>/f<offset>-<length>.<ext>`
or `[deleted]/carved-fragment/…`, `source_ref` `recovered:file-carved:…` or
`recovered:file-carved-fragment:…`, `data.deleted = true`. Two rules apply only to them (implemented in
`flown6-engine/src/carved.rs`, before the run and independent of the thread count):

**No noise.** A carved file produces no artifacts (and appears neither in `source_files`
nor among the untouched files) if

- it is empty or consists only of zeros (`run.json` › `totals.carved_empty`), or
- its SHA-256 equals that of a non-carved file of the image – allocated or recovered via the
  metadata –, or that of another carved file; of identical carved files the first one is kept
  (complete before fragments, then by path) (`totals.carved_duplicates`).

The counters are missing from the report when they are 0. `image.carving` still lists all carving finds.

**SQLite databases via the schema.** A carved database has no path that a `path_glob`
could match. For complete carved SQLite files (`[deleted]/carved/db/…`) a description with
`source.kind: sqlite` therefore runs if all of the following hold:

1. It is eligible: no `cipher` and no `attach`; if systems were detected, only descriptions
   for those platforms.
2. The structure fits: a variant matches, or the query can be translated against the schema
   (all tables and columns present).
3. The query is distinctive: it reads at least one table whose name is neither a
   generic name (`messages`, `settings`, `metadata`, … – fixed list) nor appears in the query of an
   eligible description of another app.
4. The assignment is unambiguous: all descriptions that satisfy 1–3 belong to the same app
   (platform and `app.package`). Otherwise the database is not assigned to any description.

Once the app is settled, its descriptions with the same `path_glob` as a distinctive one
(the same file) run as well, provided their structure fits. `totals.carved_sqlite_assigned` counts the
assigned databases; the files are listed as usual under `results[].files`. Databases with a schema that
several apps share (e.g. browsers of the same engine) deliberately stay unassigned: better no
rows than rows under the wrong app. Fragments and encrypted databases are not
assigned.

## Sidecar `case.notes.db`

Everything the review adds lives in the sidecar next to the case file (the case file stays unchanged):
tags, bookmarks, notes, reports, settings and the list matching ([ADR 0019](decisions/0019-list-matching-and-similarity-index.md)):
`lists` (name, type, effect, format, origin, version date), `list_entries` (value, method, category,
label; not for NSRL), `list_file_hits` (hits per SHA-256 of a file), `list_hits` (hits per
`record_key`) as well as `perceptual`/`perceptual_failed` (PDQ hashes of older case files computed
afterwards in the viewer). `activity` is the activity log (time, examiner, action, target, detail; append-only,
[ADR 0022](decisions/0022-review-functions-and-aligned-ui.md)); `note.add` keeps the full comment text,
the checks started in FLOW Explore log `verify.start`, `verify.result` and `verify.cancel`, and rewriting
old row-number targets logs every duplicate it drops (`tag.migrate.drop`, `bookmark.migrate.drop`). Bookmarks are the tag
"Lesezeichen"; older sidecars are migrated when opened. `ai_state` notes work done once per sidecar for
the AI texts (rebuild of their full text). In its `meta`, `key_moves_pending` holds the plan for moving
annotations to the record keys of a new case file or case index until that file is in place (a program
that ended in between makes up for it at the next opening), and `key_moved_from:<state>` marks a state
whose annotations have moved on, so that a view still showing it writes none.

Device verification ([ADR 0024](decisions/0024-verification-on-the-device.md)) lives in
`verification_sessions` (source, status `open`/`done`/`not_possible`, device, time zone, seed, sample
plan as JSON, app versions, reason, signed submission) and `verification_results` (per check:
result, deviation, missing app, local note, examiner and time). The submission contains no
case contents; plan and notes stay in the sidecar.

The curation of the "Relations" view ([ADR 0030](decisions/0030-relations-entities-and-curation.md))
lives in `relation_entities` (entity, custom label, focus `pin`/`exclude`, note), `relation_merges`
(identifier or person → person; empty target = split off from its person) and `relation_hidden_links`
(hidden connection, both entities in a fixed order). Entities carry the view's identifiers
(`person:…`, `tel:…`, `mail:…`, `name:<package>:…`, `geraet[:<source>]`, `ort:<cell>`); the case data
stays untouched.

A case file combined with `flowN6 merge` has `meta.image_kind = merge` and `meta.sources`
(JSON: name, path prefix, SHA-256 of the source case file, image type, stored image hashes, hash
algorithms (`hashAlgos`), engine, catalog commit and content hash); all paths are under `<name>/…`. If the sources were processed with
different versions of the same description file, the table `descriptions` holds the highest one; the
source whose records came from another version keeps it in full under `descriptions` (ID, version,
SHA-256, YAML) in its `meta.sources` entry, so every record stays traceable to the description that
produced it. In the derived conversations (`threads.thread`) the source precedes the name
(`<prefix> · <thread>`), so that conversations with the same name from different devices stay separate; the
message data stays unchanged. Tags and comments on conversations (`t:<description>|<thread>`)
are rewritten accordingly when merging.

## Typed views

For each description file there is a view with one column per field – a single source of truth, no
duplicate storage:

```sql
SELECT timestamp, sender, body FROM "android.com_example_chat.messages" ORDER BY ts;
```

Name: `<platform>.<package with _ instead of . and ->.<artifact>`.

## Provenance of a row

```sql
SELECT a.id, a.data, a.source_ref, f.path, f.sha256, d.id, d.version, d.sha256
FROM artifacts a
JOIN source_files f ON f.id = a.source_file_id
JOIN descriptions d ON d.id = a.description_id
WHERE a.id = 42;
```

Together with `meta.engine_version` and `meta.catalog_commit` (Git commit, with `-dirty` if the catalog
had uncommitted changes – then `meta.catalog_content_hash` counts, which also covers the `.ksy` files) this
proves *which* file
(hash), *which* row in it, *which* description file (hash and full text) and *which* engine produced the
artifact.

## Determinism

Same image, same catalog, same engine → byte-identical `case.db`, except for
`meta.created_at`. With `SOURCE_DATE_EPOCH` this value can be fixed as well; then the
files are fully identical. `flowN6 validate` checks this for every description file.
