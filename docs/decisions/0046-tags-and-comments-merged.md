# 0046 – Tags and comments merged

Date: 2026-11-12 · Status: accepted · changes: 0012 (annotation targets), 0022 (tag context menu,
undo, activity log)

## Context

Tags and comments were two independent things on the same target (`r:<record_key>`, `t:…`). A
comment did not say *what* it belonged to: "because the sender is known" sits next to "Relevant",
"Check later" and "Bookmark", without any link. The "with tags" filter missed records that were
commented but untagged, and a removed tag left its justifying comment orphaned.

canonical-data-layer.md §3.5 describes tags, assignments and comments; the viewer's data layer
should stay compatible with it.

## Decision

**Every comment hangs on a tag assignment.**

- Sidecar `case.notes.db`: new column `notes.tag_id`. Together with `notes.target` it refers to
  the assignment `tag_links(target, tag_id)`.
- A comment without a chosen tag gets the tag **"Kommentar"** (colour `#6b7280`, case-insensitive);
  if it is missing in the case, it is created. The assignment is always created along with it
  (`Notes::add_note_tagged`, one transaction).
- **Assignment removed** (individually, in bulk, via context menu, keyboard shortcut or together
  with the whole tag) → its comments go with it. The full wording of every deleted note is in the
  activity log (`note.delete`, detail `[Tag] Author: Text`), regardless of which way the deletion
  came.
- **Comment deleted** → the assignment stays.
- **Existing data** (once, when an older sidecar is opened): a comment gets the tag that the same
  author assigned on the same target closest in time, otherwise "Kommentar". Missing assignments
  are added. Log entry `note.migrate`.
- `flowN6 merge`/case merging carries over the comment's tag (via the name mapping of the tags);
  older source sidecars without `tag_id` end up under "Kommentar".

### API

- `POST /api/notes` optionally takes `tagId`; unknown tag → `404`. Responses of
  `GET /api/notes` carry `tagId`, `tagName`, `tagColor`.
- `POST /api/tags` with `on: false`: if comments hang on the affected assignments and
  `deleteComments: true` is missing, the server answers `409` with
  `{ error, code: "comments", targets, comments }` and changes nothing.
- `DELETE /api/tags/:id` takes the tag's comments with it (logged as above). If comments hang on
  its assignments, only with `?deleteComments=true`; otherwise `409` as above (since 2026-11-26).

### User interface

- Comment popover: selection "Tag of the comment" (default "Kommentar"), comments grouped by tag
  with a colour dot.
- Tag popover: assigned tags with comments show a counter (💬 n).
- Removing a tag with comments asks for confirmation ("n comments hang on the tag "X". Removing
  the tag deletes them too …") – centrally in `applyTag`, so also for the context menu, keyboard
  shortcuts, bulk tagging and the agent search. Cancel leaves everything as it is. After deleting
  with comments there is no "Undo" (the comments would not come back).
- HTML export: `notes.json` carries `tagId`; older exports show comments under "Kommentar".

## Consequences

- The "with tags" tag filter now also contains commented records; reports by the tag
  "Kommentar" collect all comments without their own tag.
- Tag counters rise on the first opening of older sidecars by the added assignments.
- Not adopted: a separate revision table for comments; the activity log keeps the wording of
  deleted comments.

## Addendum 2026-11-26: tagging all hits of a query

A tag (optionally with a comment on the assignment) can be set on, or removed from, all hits of
a list filter at once, also millions, without the client sending the records
(`POST /api/annotate/query`, then `…/{id}/start`, `GET …/{id}`, `…/{id}/cancel`;
`crates/flown6-view/src/api/annotate_query.rs`). The record list offers it when "select all"
exceeds the 50,000 rows a selection holds.

- **Two steps.** The server first reads the IDs of the hits with the same filter parameters as
  `/api/artifacts` (`query::artifact_where`) and reports `total`, `hits`, `duplicates` and, when
  removing, the comments on the assignments (`commentLoss`). The UI asks with this exact number
  ("Tag 3,214,550 records with “X”?"); only `start` writes, and writes exactly that snapshot. A
  counted job not started within 15 minutes is dropped. Removing with comments needs
  `deleteComments: true` at the start, otherwise `409 code: comments` as for single tags.
- **"All hits" with merged duplicates** (`dedupe=1`, ADR 0072): the rows the list shows plus the
  records merged behind them, as a tag on a merged row applies to its group. "Each file once"
  (`fileOnce`) only hides other views of the same file and adds nothing, as on a single row.
  Without duplicate groups (case files before schema 10) only the rows.
- **Writing.** In chunks of at most 10,000 records, one sidecar transaction each
  (`Notes::set_tag_bulk`), sized to about 100 ms of writer time (addendum below); the writer lock is held per chunk only, so other people's writes
  interleave and readers (WAL) never wait. Cancel stops after the current chunk; what is written
  stays and can be undone like a finished run (next addendum). Caches are
  renewed at most every 2 s and at the end (`AppState::bump`; queries that do not read the
  sidecar keep theirs).
- **Audit.** The log gets `tag.query.start` (tag, number, hits, duplicates, comment, the filter as
  sorted `key=value` pairs) and `tag.query.end` (records written, changed, comments added or
  deleted, cancelled/failed), and per record what changed: `tag.set`/`tag.unset`, `note.add`, and
  `note.delete` with the full wording, as for single changes. Unlike `Notes::set_tag`, records
  that already had (or did not have) the tag log nothing.
- **Who.** One job per person and case: a new request replaces that person's job that has not
  started; while one writes, another is refused (`409`). Server mode (ADR 0079): the routes are
  writes, so view-only access gets `403 read_only`. Not in the HTML export (adapter method
  missing; the button is not shown).

## Addendum 2026-11-26: undo of a bulk run

Every started job of tagging all hits is a **run** in the sidecar that keeps exactly what it
changed, so it can be undone as a whole (`crates/flown6-case/src/notes/runs.rs`,
`POST /api/annotate/runs/{id}/undo`).

- **What a run keeps.** `tag_runs` (one row per run: author, time, tag, set/remove, comment,
  filter, numbers, state, undo state) and, per record whose state the run changed, one row in
  `tag_run_items` (`WITHOUT ROWID`, key `(run, seq)`): the record key as 16 bytes plus its
  `.<n>` suffix, what changed (assignment set, assignment removed, comment added with its ID,
  comments deleted), and for a removed assignment its former author and time. Comments a removal
  deleted go to `tag_run_notes` with text, author and time. Records that already had (or lacked)
  the tag are not stored. Record keys, not row numbers: row numbers change when the case is
  processed again or the case index of a case with several exhibits is rebuilt, record keys stay
  (ADR 0012). `seq` counts up within a run, so the rows are appended at the end of the tree.
  About 34 bytes per changed record for a set and 49 for a removal (measured,
  docs/performance.md; a log entry takes about 71); the rows are kept after an undo as the
  record of what the run did.
- **What undo does.** Per record it reverts what still matches the run: a tag the run set is
  removed if the assignment is still the run's (same author, set while the run wrote) and no other
  comment hangs on it; a comment the run added is deleted if it still exists; a tag the run
  removed comes back with its former author and time, and its deleted comments with text, author,
  time and, if still free, their former ID. Records changed after the run (tag removed or set
  again by hand, a comment added to the run's assignment) are left as they are and counted as
  **skipped**. Records that had the tag before the run are never touched. An undo of an undo is
  not offered; the per-record log shows what the undo did.
- **As a job.** Undo runs like a tagging: chunks of at most 10,000 records (paced like a tagging), one sidecar transaction each,
  progress and cancel at `/api/annotate/query/{job}`, one job per person. The position reached is
  stored with the run, so a cancelled or interrupted undo continues where it stopped ("partly
  undone"; undo again). Refused (`409`) while the run still writes, while it is being undone, when
  it is undone completely, when its tag was deleted (or its ID reused by a newer tag), or when it
  changed nothing. A run marked as writing whose last chunk is older than two minutes counts as
  interrupted (the process ended).
- **Who.** Anyone with write access to the case may undo any run of the case, not only its
  author: tagging is shared work on the case, and the log names who undid (`actor`). View-only
  access (ADR 0079) is refused like every write (`403 read_only`). Runs belong to the sidecar of
  the case, so only runs of the same case can be undone.
- **Audit.** `tag.query.undo.start` (which run, what it did, by whom, the filter) and
  `tag.query.undo.end` (gone through, reverted, skipped, comments restored or deleted), and per
  record `tag.set`/`tag.unset`/`note.add`/`note.delete` by the person who undoes, as for single
  changes.
- **Activity log view.** Entries of a run (per record and the end entry) carry the run in
  `activity.run_id`; the headline entry (`tag.query.start`, `tag.query.undo.start`, target
  `run:<id>`) has none. `GET /api/activity/grouped` lists only entries without a run (a partial
  index of exactly those, so a page stays a short index range next to millions of run entries)
  plus a summary per run on the page; `GET /api/activity/runs/{id}?after=` pages a run's own
  entries by entry ID. `GET /api/activity` (flat) and the CSV export keep every line; the CSV is
  streamed by the server (`GET /api/activity/export.csv`) instead of being assembled in the
  browser.
- **UI.** The message of a finished run offers "Undo"; the activity log lists the latest runs with
  their state (undone, partly undone, skipped) and "Undo" / "Continue undo" with a confirmation
  that names the number of changes, and shows each run as one expandable entry.

## Addendum 2026-11-26: comments in reports, tag deletion, tag IDs, pacing

- **Reports carry the comments.** The report header has always said "Tags and comments are
  annotations by the examiner", but the PDF/DOCX showed no comment. Now every reported record
  and conversation is followed by the comments on *its assignment of the reported tag* (author,
  UTC time, full text with line breaks), each headed "Examiner comment (annotation, not
  evidence)". Comments on other tags of the same record belong to those tags' sections. Report
  option "Include comments" (`comments`, default on); when off, the header says so. Read per
  section in batches, never per row.
- **Deleting a tag** with comments on its assignments needs `deleteComments=true` (canonical
  layer 3.5), like removing assignments; the UI offers no tag deletion yet.
- **Tag IDs are never reused.** Reports and bulk runs name their tags by ID. The table keeps its
  plain `INTEGER PRIMARY KEY` (a rebuild with `AUTOINCREMENT` would have to switch off the
  cascading foreign keys of `tag_links`); instead `meta.tag_id_max` keeps the highest ID ever
  handed out, and a new tag takes the next one. Sidecars from before seed the mark once from the
  IDs still named by tags, assignments, comments, runs and reports. The reports list shows the
  tag names stored with the report.
- **Index.** `tag_links(tag_id, target)` replaces `tag_links(tag_id)`: the targets of a tag are
  read from one covering index range. Before, every tag filter fetched each assignment row
  (seconds for a tag on a million records, every time). Built once when an older sidecar is
  opened.
- **Pacing of bulk writes.** A fixed chunk of 10,000 records held the sidecar writer for
  0.3–0.8 s, so a single tag click of another person waited that long while a bulk run wrote.
  Chunks now adapt to about 100 ms of writer time (2,000 to 10,000 records; below 2,000 the
  fixed cost of each commit, which syncs the write-ahead log, would dominate), and the job
  yields briefly after each chunk so a waiting single write gets the writer next. Measured on
  the 3.3-million-record test case while tagging 1.5 million records with a comment: single tag
  clicks 20–80 ms (before 0.6–0.7 s).

## Addendum 2026-11-27: renaming, recolouring and deleting tags (annotate-09)

- **`PATCH /api/tags/{id}` `{name?, color?}`** renames and/or recolours a tag. Each real change is
  logged: `tag.rename` (`old → new`) and `tag.recolor` (`name: #old → #new`); unchanged values
  log nothing. A taken name, an empty or too long name and an invalid colour are `400`. The
  comment tag and the bookmark tag are found by their names, so they keep them (their colour can
  change), and no other tag may take one of these names.
- **Deleting a tag** that is still assigned needs a confirmation that names what goes with it:
  `DELETE /api/tags/{id}` answers `409` with `assignments`, `targets` and `comments` (code
  `comments` when comments go along, as before, otherwise `assignments`); `?confirm=true` (or
  the older `?deleteComments=true`) deletes. An unused tag is deleted at once. The wording of
  deleted comments stays in the activity log as before.
- **UI:** "Manage tags …" in the tag popover lists every tag with its number of assignments;
  name and colour are edited in place, ✕ deletes after the confirmation above.
