# 0033 – Case with several exhibits: case folder, exhibits, case index

Date: 2026-11-11 · Status: accepted · extends: 0022 (`flowN6 merge`), 0013 (derived structures),
0014/0020 (FLOW)

## Context

A case usually comprises several exhibits (phones, storage media, exports), and they are added one
after another. Until now there was only `flowN6 merge` (ADR 0022) for this. It created a new case
file from finished case files:

- Only via the command line; there was no way to it in FLOW.
- Every further exhibit meant: merge everything again. Every record was rewritten, and
  conversations, timeline, map, counters and full-text index were recomputed (4.35 M records: 149 s).
- The origin was then only recorded in `meta.sources`.
- The "Sources" filter compared the path per row (up to 7 s), sorting the timeline by time field fell
  back to SQL (up to 8 s).

`canonical-data-layer.md` provides for a case (`case_group`) with several sources (`source_id`).

Chosen workflow (2026-11-11): "case folder, one case file per exhibit", with the requirement to
optimise performance at millions of records as far as possible.

## Decision

### A case is a folder

```
<case>/
  fall.json                name, file number, identifier of the case, exhibits
  fall.index.db            case index (derived, can be regenerated at any time)
  fall.notes.db            sidecar of the case: tags, comments, lists, reports, activity
  asservate/<id>/case.db   per exhibit the case file from processing, plus run.json, case.media/
```

The names `fall` and `asservate` come from German (*Fall* = case, *Asservat* = exhibit). They are
fixed technical names: in the command `flowN6 fall`, the files `fall.*`, the folder `asservate/`, the
API paths and the code. They stay as they are so that existing cases keep working; `case` alone
already means the case file of one exhibit (`case.db`).

- The **case file of an exhibit** remains the piece of evidence: as processing wrote it, with its
  own hash, run report and media store. It is never changed.
- An exhibit may also lie outside the folder (finished case file, absolute path in `fall.json`). If
  it lies inside the folder, the path is relative: the case can be moved as a whole.
- **Identifier** (`A1`, `Phone 2`, …):
  - Path prefix in the case index and folder name.
  - Immutable, unique ignoring case, at most 64 characters.
  - Not allowed: `/ \ , < > : " | ? *`, control characters, " · " and Windows device names.
  - The **label** is free text.
- `fall.json` (`format: flown6-fall/1`) is written atomically (temporary file, then rename).

### Case index instead of queries across several files

The viewer reads **one** case file, the case index. All optimisations from ADR 0013 therefore apply
unchanged.

Rejected:
- **Querying each case file separately and mixing in the server.** Counters, pages at deep offsets,
  full-text ranking, facets, relations and "Meetings" would have to be computed across several files;
  that is slower and means rebuilding all endpoints.
- **ATTACH with UNION ALL views.** The same problems, plus the limit of 10 attached files.

In content, the case index is what `flowN6 merge` produces with the identifiers as names:
- Paths `<id>/…`.
- `record_key` from the path with prefix.
- Conversations `<id> · <thread>`.
- Description files once per ID; with different versions the higher one (with a note).
- Media once per SHA-256.

But it is created differently:

- **Copying in bulk instead of recomputing.** For each exhibit the case file is attached read-only
  (`mode=ro`, `immutable=1`), and `INSERT … SELECT` copies all tables. Row IDs are shifted by an
  offset.
- **Derived structures are copied along**, not recomputed:
  - `segments`, `threads`, `thread_messages`, `thread_participants`, `locations`, `events` with
    renumbered IDs.
  - `description_stats`, `event_fields` and `time_counts` are summed up.
- `record_key` is computed by an SQL function (numbering of equal keys `.2`, `.3` from the old key).
- **Full-text index only for the new records.** It is the only part created anew.
- **Indexes:** when regenerating (or when more rows are added than exist), they are built once,
  sorted, at the end; otherwise they are maintained during insertion.
- **Appending instead of regenerating** (`IndexPlan`). `meta.sources` holds, per exhibit, the
  identifier, label, path, size and modification time of the case file plus its SHA-256 (computed in
  the background).
  - If the existing state matches the first exhibits, only the new ones are appended.
  - Regeneration happens on a replaced case file (re-run), a removed exhibit, a different index
    version or an unreadable index.
- **Never half-done.** Writing goes to `fall.index.db.partial`, which is only then renamed. This
  holds for a forced rebuild (`flowN6 fall index --rebuild`) too: nothing is deleted first, the
  previous index stays readable until the new one replaces it. (Appending in place, ADR 0075, is
  guarded by the marker `fall.index.db.appending` instead.)
  - If the old index is open (Windows does not replace an open file), the new one is left as
    `fall.index.next.db` and taken over on the next open.
- **Prerequisite:** case file schema ≥ 5 (derived structures). Older case files and already merged
  ones (`image_kind` `merge`/`fall`) are rejected.
- **Additionally per exhibit:**
  - In `meta.sources` the contiguous ID ranges of the records (`artifactIds`) and conversations
    (`threadIds`).
  - The table `event_field_parts`: count and ID range per time field and exhibit. Without it, a time
    field of several exhibits would span their ID ranges, and the fast sort by time field would be
    lost.

Measurements in `docs/performance.md`:
- Regenerating B + A (4.35 M): 46–76 s instead of 149 s.
- Appending A (1 M): 17–25 s.
- The result is identical in content to that of `merge`.

### Sidecar of the case

- `fall.notes.db` is bound to `fall:<id>`, not to the hash of the index (which changes with every
  exhibit). Binding happens immediately on open.
- The identifier of an exhibit never changes, so the keys stay stable. Tags and comments thus
  survive every rebuild (Q1).
- When a case file is added, tags, comments and bookmarks from its `case.notes.db` are transferred
  into the case's sidecar (old → new key; conversations `<id> · <thread>`).
- If an exhibit is removed, its annotations remain in the sidecar and apply again when it is added
  back.
- Adding and removing are recorded in the activity log.

### Viewer

- **Opening.** `flowN6 view <case-folder>` or opening a case in FLOW or in the viewer: a missing
  index is built and new exhibits are appended; a rebuild of an existing index only on confirmation
  (addendum 2026-11-17). A case without exhibits does not open (with a note).
- **Media** come from the media stores of all exhibits.
- **Raw data and media outside the store** are provided by a composite image
  (`flown6_image::prefixed::PrefixedImages`): `<id>/…` goes to the exhibit's image. Each image is
  only opened on first access, so that a case opens immediately even if an image is slow or
  unreachable. An exhibit without an image falls back to its media store in the file view.
- **Hash sets:** `fall.hashset.txt` in the case folder and the hash sets of all exhibits.
- **"Exhibits" filter** (formerly "Sources", `sources=`):
  - Via the ID ranges. `+a.id` makes SQLite read the time index in list order.
  - Counters and sorting by type or path come from `segments`.
  - All exhibits selected = no filter.
  - Without ID ranges (`merge` cases) via the path as before.
- **`/api/meta`** names the case (`fall`: name, file number, exhibits), `name` is the case name,
  `path` the folder and `casePath` the index.

### FLOW

- **Processing (New case)**, step "Case":
  - **New case:** case folder, name, file number.
  - **Add to case:** existing case folder.
  - **Single case file:** as before.
  - For the first two options also identifier (default: next free one) and label (default: file
    name of the image).
  - The case file ends up in `asservate/<id>/case.db`. After the run (and the media) FLOW adds the
    exhibit and updates the index (phase "Adding exhibit to the case").
  - "Recently created" opens the case.
- **Open case:**
  - Cases show their exhibits (identifier, label, records).
  - "Add exhibit …" adds a finished case file, "×" removes one (with confirmation; the case file
    stays where it is).
  - The file picker recognises case folders (`fall`).
- **Endpoints:** `/api/launcher/fall/create|add|remove|index`.

### Command line

`flowN6 fall new|add|remove|index|show` (`docs/cli.md`). `flowN6 merge` remains for a single merged
case file.

### Canonical data layer

| Canonical data layer | Case |
|---|---|
| Case `case_group` | case folder, identifier `fall.json › id` |
| Source `source_id` | identifier of the exhibit (path prefix) |
| `case_name`, `source_name` | name of the case, label of the exhibit |
| Source filter | `sources=<id>,…` |
| `(source_id, record_key)` | `record_key` in the case index, unique within the case, stable across rebuilds |

Deviation: the key in the case index is not that of the individual case file. As with `merge`, it is
computed from the path with prefix. The layer's pairs `<sourceId>:<recordKey>` correspond here to a
single key.

## Consequences

- **Space:** the case index takes about as much as the case files together (no media). With a single
  exhibit this is a duplicate of the case file. For a case with only one device the user can still
  choose "Single case file".
- **Removing** an exhibit regenerates the index (rare).
- **Appending to a large existing index** happens in place while nobody has it open (ADR 0075);
  only while a reader has it open is the index file copied first (2.5 GB: 2–3 s), so an open index
  is never changed.

## Addendum 2026-11-17: no silent rebuild on opening

Opening a case folder used to bring the index up to date unasked, including a full rebuild. With
26.7 million records that takes hours, and a viewer of a different program version (other
`SCHEMA_VERSION`) took a newer index for unreadable and started rebuilding it for its own,
older version. Now:

- Opening only creates a missing index or appends new exhibits. If an existing index would
  have to be rebuilt (`IndexPlan::Rebuild`), the viewer refuses with the reason.
- FLOW checks this before starting the viewer: `/api/launcher/open-viewer` answers `409` with the
  reason. The dashboard asks; on confirmation it sends `rebuildIndex` and starts the viewer with
  `FLOWN6_REBUILD_INDEX=1` (the desktop program takes no such argument).
- CLI: `flowN6 view --rebuild-index <case folder>`, or `flowN6 fall index` as before.
- Adding and removing exhibits in FLOW and processing into a case stay explicit actions and
  update the index without asking.

## Addendum 2026-11-26: read-only case folder, verifying exhibits

- A case folder on read-only media (write-blocked drive, optical disc, read-only share) whose
  index would have to be appended or rebuilt is opened with the index it has, with a notice in
  the case problems, instead of failing (`Fall::writable` probes the folder).
- FLOW Explore can re-hash every exhibit's case file against `case.sha256` of its `run.json`
  ("Verify exhibits" in the case details, in the background); a difference becomes a case
  problem and the check is logged in the activity log.

## Addendum 2026-11-26 (review): integrity, cancelling, changes by other programs

- **Integrity when taking an exhibit in.** The build already hashes every new case file; it now
  compares the hash with `case.sha256` of the exhibit's `run.json`. A difference does not stop the
  build (the case file is what there is), but it is reported (warning of the build, CLI note),
  recorded in `meta.sources` (`caseSha256Expected`, `problem`, `problemKind: integrity`) and in
  `fall.errors.jsonl`, and FLOW Explore shows it as a case problem on every opening. The result of
  "Verify exhibits" is kept in the sidecar (`settings` › `verify.exhibits`) and applies again after
  reopening as long as the case file is unchanged since the check.
- **Same content twice.** A case file with the SHA-256 of an exhibit already in the case (a copy
  added again) is reported (`duplicateOf`, case note): its records would otherwise be counted twice
  without notice.
- **Interrupted append.** An index whose in-place append was interrupted (marker left, no build
  running) is no previous state: opening rebuilds it at once with the progress page instead of
  showing it or asking. Where it cannot be rebuilt (read-only folder) it is shown with the case
  problem "index incomplete".
- **Cancelling.** A build of the case index can be cancelled: on the progress page and the banner of
  FLOW Explore (`POST /api/launcher/index-build/cancel`) and in FLOW's case list
  (`POST /api/launcher/fall/jobs/{id}/cancel`). It stops between steps and inside long statements; a
  cancelled rebuild leaves the previous index as it was, a cancelled in-place append leaves the marker
  (the next opening rebuilds).
- **Read-only case folders** need no confirmation: FLOW and FLOW Explore open the index they have
  (with the notice) instead of asking for a rebuild that cannot be written. A sidecar that cannot be
  written is opened from a temporary copy, so existing tags, comments and the activity log stay
  visible.
- **Changes by another program.** Inspecting a case (case list, `flowN6 fall show`, export) no
  longer swaps `fall.index.next.db` over the index; only opening and a build do. FLOW Explore watches
  `fall.json` and the identity of the opened index (`GET /api/case-changed`); when another program
  adds or removes an exhibit or replaces the index, it shows a bar asking to reload, and new
  annotations are refused (`409`) until then, so they cannot land on a record that now means
  something else.
- **Identifiers chosen under the lock.** Without an explicit identifier, the next free `A<n>` is
  chosen under the lock of `fall.json` (CLI and FLOW), so parallel adds no longer collide.
- A new case is only created in a new or empty folder (CLI as in FLOW).

## Addendum 2026-11-26 (2): cancelled exhibits, the same image twice

- A run into a case that is cancelled or fails before its exhibit is in `fall.json` (or reserved
  for the case node via `exhibit.pending.json`) removes what it wrote into
  `asservate/<id>/` – case file and journals, `run.json`, `errors.jsonl`, media store, sidecar,
  vectors – and the folder. Previously only an empty folder was removed, so a run cancelled while
  copying media left a complete, unregistered exhibit behind: "New case" into the folder then
  failed ("already contains a case") and "Add to case" did not find a case. Only these file names
  are removed; anything else keeps the folder. If `fall.json` exists but cannot be read, nothing is
  removed.
- Adding an image that already is an exhibit of the case (same canonical path, or an E01/AFF4 whose
  stored hashes equal those recorded in an exhibit's `run.json`) answers `409` with code
  `same_image`; FLOW Process asks and only then adds it again (`allowSameImage`). A batch checks
  all its images against the case before anything is reserved.

## Addendum 2026-11-27: time counters per exhibit

The case index keeps, besides the counters per exhibit and description (`exhibit_stats`), their
time span (`timed`, `min_ts`, `max_ts`) and the hour and day counts of each exhibit
(`exhibit_time_counts`, the exhibit's `time_counts` kind 0 with the series of the case index).
The viewer answers the histogram of the list and the timeline total filtered to exhibits from
them (plus the live edges, minus duplicates and files shown once inside the exhibits' ID ranges)
instead of counting the exhibits' records: 0.4–1.1 s → 12 ms for one exhibit of 3.3 M records.
Both are additive: an index written before them gets the columns and the table when the next
exhibit is appended, its older exhibits keep NULL there and are counted live until a rebuild.
Tests compare every answer with the live computation. Numbers in
[performance](../performance.md#status-27-november-2026-first-clicks-on-a-large-case).

## Open

- **Renaming** an exhibit (label) does not exist yet; the identifier stays fixed anyway.
- **Windows:** the path via `fall.index.next.db` (index open while an exhibit is added) is untested;
  a test on Windows with an open viewer is pending.
- Exhibits with case file schema < 5 must be reprocessed.

## Addendum 2026-11-27: retired exhibit IDs, persisted media check

- **Retired IDs.** Removing an exhibit keeps its tags and comments in the case's sidecar under its
  identifier. An automatic identifier (`next_id`, `next_free_id`, `add_exhibit_as`,
  `reserve_exhibits`) used to give the freed `A2` to the next device, whose records then showed the
  old annotations wherever record keys coincide. `fall.json` now lists removed exhibits under
  `retired` (`{id, name, caseSha256, removedMs}`; the hash of the case file taken before the lock, or
  the run report's when the file is gone). Automatic identifiers skip them; an explicit identifier
  that is retired is refused (`check_new_id`, also for reservations of FLOW Process runs) unless
  `add_exhibit` gets the very case file that was removed (same SHA-256), which then leaves the list.
  Older `fall.json` files have no `retired` field and keep working.
- **Media check kept.** "Verify media" stays opt-in (hashing on every delivery would cost IO on every
  thumbnail and video seek). Its findings are now kept in the sidecar setting `verify.media`
  (`[{sha256, file, stamp, problem}]`, `file` = the media file or the `case.media.zip` holding it,
  `stamp` its size and modification time at the check) like `verify.exhibits`: after reopening, a
  damaged copy is again not served as the medium and appears in the case problems as long as the
  holding file is unchanged. An empty result clears the findings.

Tests: `flown6-view` `fall::{removed_exhibit_ids_are_retired, verify_media_result_survives_reopening}`.
