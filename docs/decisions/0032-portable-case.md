# 0032 – Portable case: case folder with all media and FLOW Explore for handing over

Date: 2026-11-11 · Status: accepted · extends: 0006 (desktop app, portable mode), 0009/0014
(programs, FLOW), 0019 (list matching, "Block")

## Context

The case folder from processing (`case.db`, `run.json`, `case.media/`, `case.notes.db`) is
self-contained: FLOW Explore opens it without the image and without the catalog. For handing it over,
however, several things were missing:

- The run only copies media up to 50 MB per file into the media store; larger and (without the
  catalog) embedded media are read by the viewer from the image. Without the image only thumbnail,
  hash and path of those remain.
- Anyone copying the case folder by hand also hands over blocked files (hash set, list with effect
  "Block"), as far as they are in the media store.
- Viewer, `portable.txt` and `WebView2Loader.dll` have to be added manually, and the recipient has to
  look for the case in the case selection.

Decisions (2026-11-11): a separate step "Create portable case" instead of always copying all
media during processing; in addition, the size limit in processing as a visible setting. The step
is available in FLOW and on the command line, not in the viewer (it does not start runs).

Copying all media already during processing was rejected: it doubles space and runtime for every
case, even if it is never handed over; at the lab workstation the image lies next to it anyway, and
it does not solve the other points (blocked files, notes, viewer).

## Decision

### The package

`flowN6 portable <case.db> --out <folder>` (library: `flown6_view::portable::export_portable`)
writes into a **new or empty** target folder; the working case is only read.

```
<target>/
  FLOW-Explore(.exe)        viewer; WebView2Loader.dll, LICENSE, THIRD_PARTY_LICENSES if next to it
  WebView2/                fixed WebView2 runtime, only on request (--with-webview2)
  portable.txt             portable mode: settings in flown6-data/ next to it
  start-case.txt           case the viewer opens on start
  README.txt             package contents, requirements, verification
  SHA256SUMS.txt           SHA-256 of every file of the package (sha256sum format)
  <case>/                  name of the case folder
    case.db                byte-identical copy
    run.json               if present
    case.media/<aa>/<sha>  media; since ADR 0036 as case.media.zip + case.media.idx
    case.notes.db          sidecar, can be deselected (--no-notes)
    case.hashset.txt       SHA-256 of the blocked media of this case
```

### Media

1. Whatever is in the working case's media store is copied and re-hashed in the process. If the
   content does not match the name (SHA-256), the file is not taken over and is named in the report.
2. Whatever is then missing comes from the image (`--image`), using the same function as
   `flowN6 extract`: separate files, carved ranges (`media.offset`/`length`) and embedded blobs
   (needs the catalog). Every copy is re-hashed before renaming.
3. Without `--image` these media are missing from the package; the report states their number.

The default is **no size limit** (`--max-media-size all`); a limit can be set. `extract_media` now
streams files instead of reading them entirely into memory, and newly also copies carved media.
`flowN6 extract --max-size all` lifts the limit there as well.

### Blocked media

Media hit by a hash set (`<case>.hashset.txt`, `--hashset`) or by a list with effect "Block" are
never copied, neither from the media store nor from the image. Their thumbnails are in the case
file, which stays unchanged (its SHA-256 is in `run.json`). So that the viewer does not show them at
the recipient either, the package writes their SHA-256 to `case.hashset.txt`. Of the workstation's
hash sets only the hits of this case go along, not the lists.

### Notes

Three levels:

- **With sidecar** (default): the state of the triage goes along – tags, notes, bookmarks, reports,
  settings and the imported lists including their entries.
- **Without list entries** (`--no-list-entries`): as above, but in the copy the entries of the hash
  and term lists (`list_entries`) and the path of their source file (`lists.source`) are removed.
  Lists, counters and hits stay visible. The copy is then rewritten (`VACUUM` with `secure_delete`,
  without WAL), so that the entries are not in free pages either. A new match without entries would
  empty the hits; `run_match` therefore refuses it before changing anything and points to
  re-importing the list.
  The activity log is append-only and stays unchanged: name, kind and source-file path of a list
  are still recorded there, its entries are not.
- **Without sidecar** (`--no-notes`).

At every level the blocking of the affected media is preserved via `case.hashset.txt`. Copying uses
`VACUUM INTO`, i.e. consistently, even if a viewer currently has the sidecar open.

### Viewer

The viewer comes from the folder of the running program (portable app) or from `--viewer <folder>`;
`--no-viewer` builds only the case folder. If it is missing in the automatic case, the package is
created without a viewer and the report warns. Other programs, catalog and agent do not belong in
the package.

`start-case.txt` next to the viewer names a path relative to the program. FLOW Explore (desktop)
opens this case when it is started without a case file. Absolute paths and `..` are not accepted.

### FLOW

In "Open case" every case has "Hand over …": target folder, image (prefilled from the case list or
`run.json`), size limit, notes (three levels), viewer, WebView2. If the image has encrypted volumes
(ADR 0023), the dialog shows them with the same key input as processing
(`POST /api/launcher/portable/scan` only reads the volume headers and checks the keys); the keys go
to the server with the job and are never stored or logged. The job runs like a processing run
(`POST /api/launcher/portable`, status and cancel via `/api/launcher/jobs/{id}`,
`GET /api/launcher/portable/info` for the figures in the dialog). A cancel or error empties the
target folder again.

### Processing

"Copy media into the case folder" newly has "Largest media file": 50 MB (default), 200 MB, 1 GB, no
limit (`maxMediaMb` in `POST /api/launcher/run`; `0` = no limit).

### Case with exhibits (addendum 2026-11-11)

Since ADR 0033, "New case" is the default in processing; "Hand over …" was hidden for cases with
`fall.json`. Now a case hands over all its exhibits (`flowN6 portable <fall>`, FLOW "Hand over …"):

```text
<target>/<case>/
  fall.json                copy: same identifier (binding of the sidecar), case files relative,
                           without images and without case node
  fall.index.db            case index: taken over if it matches the exhibits, otherwise rebuilt in the package
  fall.notes.db            sidecar of the case (three levels as above)
  fall.hashset.txt         blocked media of all exhibits
  asservate/<id>/case.db, run.json, case.media/
```

- Image per exhibit (dialog: one field per exhibit, prefilled from `fall.json`, with unlock;
  CLI: `--image A1=<path>`, without it the images from `fall.json`).
- `start-case.txt` names `<case>/fall.json`.
- The taken-over index carries paths and modification times of the copies. So that a copied or
  unpacked case (new modification times) is not rebuilt, an exhibit in the case index is now
  generally also considered unchanged if, with the same size, the SHA-256 (`caseSha256` in the
  index) matches; the new time is recorded (without write permission it is hashed again on the next
  open).

### Portable case directly from processing (addendum 2026-11-11)

Step "Hand over" in processing (`portable` in `POST /api/launcher/run`):

- **Additionally** (`mode: also`): after the run (and after `run.json` › `execution`) the same export
  as "Hand over …" into a separate, empty folder (suggestion `<fall>-portabel`), with the run's
  image still open (also for carved media); further exhibits of an existing case with their image
  from `fall.json`, provided it can be opened without a key. If the export fails or ends with a
  cancel, the case remains complete; `summary.portable.error` says so.
- **Portable only** (`mode: only`): the folder field becomes the package folder; the case (case file
  or new case folder) is created in `<package>/<name>/`, media are always copied (limit from the
  options, set to "no limit" when switching). Afterwards `finalize_in_place` hashes all files in
  place and adds viewer, `start-case.txt`, README.txt and `SHA256SUMS.txt` – no second folder, no
  copy. Not when adding to an existing case and not with "Replace". Images in `fall.json` stay here
  (it is this machine's case).
- An exhibit that is only queued (case node, ADR 0034) does not result in a portable case; "Hand
  over …" works as soon as the case node has taken it in.

## Consequences

- A package is as large as the case file plus media; the target folder needs corresponding space.
- `case.notes.db` and `flown6-data/` change while the recipient works; `SHA256SUMS.txt` describes the
  state at handover. The folder must be writable.
- Raw data in the source panel stays unavailable without the image.

## Open

- Starting from a read-only medium.
- Selection by tags or bookmarks (hand over only what is relevant).
- Case with exhibits and "portable only" are tested synthetically and with the catalog fixture, not
  with large real cases and not on a second Windows machine.

### Integrity checks (addendum 2026-11-25)

- The copy of every case file is compared with the SHA-256 its run recorded in `run.json`
  (`case.sha256`, only if `run.json` names this file). A difference means the case file was changed
  after the run: the package is still built, the report (`warnings`) says so.
- `flowN6 portable --verify <package>` (library: `portable::verify_package`) re-hashes every file
  listed in `SHA256SUMS.txt`, also where no `sha256sum` exists (Windows). A different or missing
  file, or a line that leaves the package (`..`, absolute), is exit 2; a changed sidecar
  (`*.notes.db`) is reported separately, since it changes as soon as the recipient tags or comments.
- FLOW Explore runs the same check for the package it opened the case from (addendum
  2026-11-26): settings menu "Verify package …" or the case details; in the background, cancelable,
  logged in the activity log. A changed `*.notes.db` is listed as the recipient's own annotations.
- Files in the package that `SHA256SUMS.txt` does not list are reported as `unlisted` (addendum
  2026-11-26): a warning, not exit 2, since the recipient may add files; the viewer's own files
  (`flown6-data/`, `*.notes.db`, SQLite side files, lock files) are left out. Ctrl+C on
  `flowN6 portable` cancels in an orderly way and empties the target folder again (exit 3).
