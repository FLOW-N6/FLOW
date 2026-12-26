# CLI reference

`flowN6` – every function is a subcommand that runs without terminal interaction, without the viewer
and without the agent, in a script or a CI. The viewer, the MCP server and the guided mode are thin
layers over the same libraries.

## Contract

- **Non-interactive.** No subcommand reads from stdin, except `contribute` (guided mode; also
  as the pipeline step `image create --then-agent`), `pr` (the `yes` confirmation, deliberately not
  switchable off), the confirmations in `share` and `truth extract`, the password prompts of `node browser`
  (only when the password is not in its environment variable), and `mcp` (stdin/stdout are the
  protocol). Without a terminal (stdin closed) the interactive ones abort with exit code 3.
- **`--json` everywhere.** Without `--json`: human-readable on stdout. With `--json`: one JSON object;
  for lists JSONL (one line per element). Progress and warnings always go to stderr.
- **Exit codes:**

  | Code | Meaning |
  | --- | --- |
  | 0 | Success |
  | 1 | Error in the input (image not readable, description file invalid, file missing) |
  | 2 | Validation failed (`validate`, `verify`, `run --strict`) |
  | 3 | Cancelled by the user (also: no answer because stdin is closed) |
  | 4 | Internal error (also a caught panic) |
  | 5 | `image create`: the image is complete, but its verification was cancelled (Ctrl+C during "verify"/"verify-source"); not verified |

- **Ctrl+C.** `run`, `image create` (also the `--then-run` step), `image verify`, `live volatile`,
  `live memory` and `portable` cancel in an orderly way: the first Ctrl+C (on Unix also SIGTERM; on
  Windows also Ctrl+Break and closing the console) reports "cancellation requested", the command
  cleans up its half-written outputs and ends with exit 3. This can take a moment, until the running
  step notices the signal (a running SQLite query of `run` is interrupted at once); a second Ctrl+C
  ends the process immediately (also exit 3), in which case half-written files can be left behind.
  A supervised `run` reports the cancellation once, marks its status entry as `cancelled` and
  removes the folders it created for `--out` if they stayed empty.
  `export`, `merge` and `fall add|remove|index` have no cancellation points: the first Ctrl+C removes
  what they had written so far (a new target completely, `.tmp` files, in an existing folder the files
  written since the start; a half-built case index) and ends with exit 3. All other commands are
  ended immediately by Ctrl+C as usual (no exit code from FLOW); they write nothing or leave nothing
  half-written under the final name.
- **Evidence is never a target.** An output path (`run --out`, `synthesize --out/--truth-out`,
  `extract --out`, `portable --out`, `image create --then-run`) that is the image itself (also through a
  link), another segment or companion file of it (`.E02`, `.Ex01`, `.002`, `-flat.vmdk`,
  `.acquire.json`) or lies inside a directory image is refused with exit 1, also with `--overwrite`.

- **Explicit paths.** `--catalog`, `--image`, `--out` are flags. `FLOWN6_CATALOG` presets `--catalog`.
- **Encrypted images** ([ADR 0023](decisions/0023-encrypted-storage-media.md)): The
  option `--unlock [TARGET=]TYPE:VALUE` (repeatable) unlocks BitLocker and LUKS volumes
  for the commands that open an image (`run`, `detect`, `list`, `inspect`, `sample`, `extract`,
  `enrich`, `portable`, `synthesize`, `share`, `view`, `node`, `image create|browse|scan`); it is
  listed in their `--help`. Written before the command (`flowN6 --unlock … run …`) it is still
  accepted; other commands ignore it with a note and never read keys (also not `FLOWN6_UNLOCK`). Types: `password:…`, `recovery:<48 digits>` (BitLocker), `bek:<file>`
  (BitLocker startup key), `keyfile:<file>` (LUKS), `key:<hex>` (BitLocker FVEK or
  LUKS master key). Target optional: `p2`, `whole` or the volume ID. Without a matching key:
  exit 1 with "encrypted: …". Keys appear in no output, no report and no
  status file.
  Command-line arguments are visible to other users of the machine (process list), so prefer
  one of these for passwords and recovery keys: `password:-` / `recovery:-` (also with a target,
  e.g. `p2=password:-`) reads one line from stdin per entry — on a terminal with a prompt and,
  on Linux/macOS, without echo; or the environment variable `FLOWN6_UNLOCK` with one
  `[TARGET=]TYPE:VALUE` per line (same syntax, read after the `--unlock` arguments; `-` works
  there too). A supervised `run` passes the keys to its child process only via `FLOWN6_UNLOCK`,
  never as arguments. A password that is literally `-` has to come via stdin.
- **Determinism.** No timestamps or random values on stdout except in `meta`.

## JSON format

Every object (not JSONL lines) carries
`"flown6_json": {"version": 1, "kind": "<subcommand>"}`. New fields may be added;
renaming or removing increments `version`.

## Case operation

### `flowN6 run --image <path> --catalog <dir> --out case.db [--overwrite] [--replace-different-image] [--verify-stored-hashes] [--only <id>…] [--platform <p>…] [--keystore <file>] [--keychain <file>] [--strict] [--hash <list>] [--threads <n>] [--carve | --carve-fragments] [--no-doc-previews] [--content-index on|off|auto] [--fts-fold] [--no-local-catalog] [--local-pending] [--config-dir <dir>] [--no-supervise] [--embed [--approve-cloud]] [--json]`

Runs the catalog against an image. Writes `case.db` and its run report `run.json` next to it; a
case file with another name gets `<name>.run.json` and `<name>.errors.jsonl` (`a.db` →
`a.run.json`), so that several case files can share a folder. Readers (portable case, case list,
FLOW Explore, `fall wrap`) take the report under the case file's own name; an older folder-wide
`run.json` only if its `case.path` names the case file and its `case.sha256` is the case file's
hash, and a portable package never takes along a report of another case file (warning).
`image.path` and `case.path` in the run report are canonical absolute paths.
If the case file under `--out` already exists, the run ends immediately with exit 1, before anything is read
or written; the existing case file stays unchanged. Only with `--overwrite` is it
replaced, and only after a successful run (until then it writes to `<out>.partial`).
Only one run at a time writes a target: the run holds the lock file `<out>.lock` (removed at the
end); a second run into the same `--out` – another `flowN6 run`, FLOW Process, a network node –
ends at once with exit 1. Without `--overwrite` a case file that appeared at `--out` while the run
was going is never replaced (exit 1, the finished result is discarded).
`--overwrite` refuses (exit 1, before anything is read) to replace a case file whose run report
names a different image – other hashes stored in the container, or without stored hashes another
canonical path or image kind – because its sidecar's tags and comments would then hang on the
records of another image. `--replace-different-image` confirms such a replacement. Every
replacement of a case file with a sidecar is recorded in its activity log as `case.replace`
(case-file SHA-256 old → new, image old → new, "different image" where it applies).
The run is a supervised child process of the same program
([ADR 0065](decisions/0065-hardening-against-broken-data.md)): if it crashes on broken data
(stack overflow, out of memory, hanging parser), it restarts without the culprit artifact
(at most 12 times); that artifact appears as a file error in the report. Errors and notes are grouped in
`errors.jsonl` next to the case file. Ctrl+C or SIGTERM (to the parent process or, as in the
terminal, to both) cancels the run in an orderly way: no restart, `<out>.partial` is removed,
exit 3; if the child does not respond for 20 s (hanging parser), it is killed hard. A second Ctrl+C
ends immediately. If the parent process ends, the child aborts as well. `--no-supervise` (also
`FLOWN6_NO_ISOLATION`) keeps the run in its own process.
Time limits: per artifact `FLOWN6_JOB_SECONDS` (base value, default 120 s plus 1 s per 8 MiB),
memory `FLOWN6_JOB_MEMORY_MB`; SQLite queries on image data `FLOWN6_SQLITE_SECONDS` (default
300) plus `FLOWN6_SQLITE_SECONDS_PER_MIB` (default 2) per MiB of the database; LevelDB likewise
`FLOWN6_LEVELDB_SECONDS` and `FLOWN6_LEVELDB_SECONDS_PER_MIB`. After that the artifact ends as a
file error (`timeout`), the run continues.
Temp space: temp copies of evidence (SQLite/LevelDB copies, unpacked zip entries) together at most
`FLOWN6_TEMP_LIMIT` (default `20G`); every temp write, also unpacking the exhibit itself, keeps
`FLOWN6_TEMP_RESERVE` (default `2G`) free in the temp folder. Exceeded: the artifact (or the
container) ends as an `io` error, the run continues (ADR 0065).
Local descriptions from FLOW Identify (`<config>/catalog-local.json`, ADR 0060) run along: those
with status `verified` or `shared`; `pending` ones only with `--local-pending` (also
`FLOWN6_LOCAL_PENDING`), `deviation`/`not_possible` never. A file whose SHA-256 differs from the
registered one is refused with a warning. If an
ID already exists in the catalog, the official one applies. The local ones are listed in `meta.local_descriptions`
(`[{id, version, sha256, status}]`); `--no-local-catalog` (also `FLOWN6_NO_LOCAL_CATALOG`) switches them off.
`--platform` (repeatable) restricts to description files of these platforms. An unknown id in `--only` or a
platform without description files ends with exit 1 before anything is read. `--keystore` (Android)
and `--keychain` (iOS) take along the key file of the extraction; it is listed with SHA-256 under
`image.key_files`, and the keychain decrypts sources (SQLCipher among others). If the image contains no file
of this name, it appears as `_key_files/<filename>` in the image so that its descriptions evaluate it
(e.g. the keychain entries, [ADR 0025](decisions/0025-deleted-rows-and-key-files.md)).
If the file is missing: exit 1.
`--hash` selects the hash algorithms for every file, combinable (`sha256`, `md5`, `sha1`, e.g.
`--hash md5,sha1`, also via `FLOWN6_HASH`; default `sha256,md5`). SHA-256 is always computed; it
identifies files and media in the case file. All algorithms run in the same read pass, for
files of 64 MiB and more in their own threads. The image as a whole is not hashed by default (that
happens during acquisition); `meta.image_hash` stays empty. `--verify-stored-hashes` (default off;
FLOW Process: **Verify the hashes stored in the image (E01/AFF4)**) hashes the media data of an
E01/Ex01 or AFF4 container once more after reading and compares it with the MD5/SHA-1/SHA-256 the
acquisition stored there, as `flowN6 image verify` does. The result is in `image.stored_hashes_check`
of the run report (`result`: `verified`, `mismatch`, `damaged` or `not_applicable`; `compared`,
`mismatches`, `computed`, `bytes`, `bad_bytes`, `seconds`) and in the run summary; `mismatch` and
`damaged` also count as a notice while reading the image (`--strict`). Files of 1 GiB and more
without a single allocated cluster (NTFS `$BadClus:$Bad`) are not hashed and are reported as
file errors: their content consists only of zeros.
`--carve` searches, for disk images, the unallocated space of every file system and areas without
a readable file system for files without a directory entry
([ADR 0028](decisions/0028-deleted-files-and-carving.md)): pictures, videos, audio, PDF, Office,
ZIP, RTF, SQLite. Only files whose end follows from the structure are delivered; they appear as
`[deleted]/carved/<ext>/f<offset>-<length>.<ext>` without names and times and pass through
the same descriptions as any other file. `--carve-fragments` additionally delivers incomplete
files (header present, end missing or structure breaks off) under `[deleted]/carved-fragment/…`.
The setting and the number of finds are in `run.json` under `image.carving`. No effect on directories,
archives and backups (the run says so: "carving not applicable"). The run takes longer: the unallocated space is read once in full.
Deleted files that the file system still knows (`[deleted]/<state>/…`) always appear, even
without `--carve`.
Archive entries that would leave the archive when unpacked – names with `..`, symbolic links
whose target is absolute or climbs out of the archive, hard links to a target not in the
archive – are kept under `[unsafe]/<name>` (`..` written as `[..]`, e.g. `[unsafe]/[..]/evil.txt`);
a link there holds its target as content. The image notes count them per archive, with the
first example ([ADR 0065](decisions/0065-hardening-against-broken-data.md), addendum 2026-11-27).
A file whose content was read (partly) from damaged image data – ranges of the container read as
zeros (unreadable chunks, I/O errors, missing segments) or chunks failing their stored checksum –
is named with its ranges in `run.json` under `damaged_files` (count in `totals.damaged_files`)
and as a line with stage `image`, kind `damaged` in `errors.jsonl`.
Hashing, extraction, typing and thumbnails run in parallel on `--threads` threads (also via
`FLOWN6_THREADS`). Default 0 = automatic: 90 % of the cores (at least 1), at most 2 if the
image is on a hard disk, at most 8 on a network drive. Prepared results are
buffered at most so far that about 10 % of the RAM stays free; the limit is adjusted during
the run. Writing happens in a fixed order; the case file is byte-identical for every
thread count. Description files with `category: filesystem` and glob `**/*` (timestamps of all files)
run only for the platforms detected in the image; if none is detected, all run. If an
extractor crashes on a file, this is reported as a file error and the run continues.
Thumbnails are created during the run and are stored in the case file: for pictures (JPEG, PNG, GIF, WebP, BMP, TIFF,
ICO), embedded previews (EXIF in JPEG/TIFF/RAW, Office `docProps/thumbnail.*`, OpenDocument
`Thumbnails/thumbnail.png`) and – via an external ffmpeg (`FLOWN6_FFMPEG` or `ffmpeg` in the
`PATH`, sandboxed: file protocol only, one thread, 120 s time limit per file) – HEIC/HEIF and videos. If
ffmpeg is missing, there are no thumbnails for these (note in the run). Videos from 1920 × 1080 are
decoded on the graphics card if there is a usable one (Windows D3D11VA/CUDA/DXVA2, Linux CUDA/VA-API/Vulkan,
macOS VideoToolbox; AMD, Intel and NVIDIA), with fallback to the CPU and at most 4 calls on the card at a
time; `meta.preview_tools` names the card. `FLOWN6_GPU=off` switches it off, `FLOWN6_GPU=<method>`
forces a method, `FLOWN6_GPU_SLOTS` sets the number of calls ([ADR 0084](decisions/0084-graphics-card.md)).
For PDFs a preview image of the first page is created ([ADR 0029](decisions/0029-document-thumbnails.md)):
the helper program `flown6-pdfthumb` (`FLOWN6_PDFTHUMB`, otherwise next to `flowN6`, otherwise in the `PATH`) renders it
with the bundled pdfium library (`FLOWN6_PDFIUM`, otherwise next to the helper program or in `pdfium/`
or `../lib/` next to it) in a separate process: 30 s time limit, PDF up to 256 MiB, no JavaScript. If
either of the two is missing, PDFs stay without a thumbnail (note in the run). `--no-doc-previews` (also
`FLOWN6_NO_DOC_PREVIEWS`) switches off the preview images for documents: the first page of PDFs and the
embedded previews from Office/OpenDocument files. The setting is in `meta.doc_previews`
(`on`/`off`), the tools with their version in `meta.preview_tools` (e.g. `ffmpeg 6.1.1; pdfium 150.0.7890.0
sha256:0123456789abcdef`).
`--content-index` controls the content index for the viewer's content filter
([ADR 0067](decisions/0067-large-case-stress-test.md)): `auto` (default) builds it for cases from
1,000,000 records on (without it the content filter reads all record data, over a second per call),
`on` always, `off` never. It is about as large as the record data again; FLOW Processing takes the same
setting (`contentIndex`, missing = automatic). A FLOW Process run into a case with exhibits leaves it out
of the exhibit's case file unless asked for explicitly: the case index builds its own content index
after the run.
`--fts-fold` (or `FLOWN6_FTS_FOLD=1`) builds the full-text index with folding of German spellings
([ADR 0083, addendum](decisions/0083-search-indexes-of-the-case-index-in-their-own-files.md)): `Grüße`,
`Grüsse` and `Gruesse` find each other (ß/ss, ä/ae, ö/oe, ü/ue). Default off. Other SQLite programs cannot
query the full-text table of such a case file (unknown tokenizer `flown6_fold`); all other tables stay
readable. FLOW Processing takes the same setting (`ftsFold`).
`--json` prints the run report (the same as `run.json`):

```json
{
  "report_version": 1, "engine_version": "0.1.0", "engine_build": "<git commit[+dirty] or unknown>",
  "catalog_version": "<git commit or content:<sha256>>",
  "catalog_content_hash": "…",
  "image": {"path": "…", "kind": "e01+gpt+ext4", "sha256": "…", "files": 412345, "warnings": [],
            "systems": [{"platform": "android", "name": "Android 14 (Google Pixel 7)", "roots": ["userdata", "system"],
                         "evidence": ["system/system/build.prop"]}],
            "key_files": [{"kind": "keystore", "path": "…/Pixel7_keystore.json", "sha256": "…"}]},
  "case": {"path": "/cases/case/case.db", "sha256": "…"},
  "totals": {"descriptions_checked": 309, "descriptions_hit": 61, "files_matched": 140, "artifacts": 98213,
             "conversion_errors": 3, "file_errors": 1, "media_resolved": 812, "media_unresolved": 4,
             "packages_with_untouched_files": 23},
  "results": [{"id": "android/com.whatsapp/messages", "version": 1, "status": "seed", "rows": 5120, "errors": 0,
               "files": [{"path": "…/msgstore.db", "rows": 5120, "errors": 0}]}],
  "untouched": [{"platform": "android", "package": "com.example.app", "files": 14, "bytes": 1048576,
                 "types": {"sqlite": 2, "xml": 5, "image": 7}, "examples": ["…/databases/app.db"]}],
  "meta": {"created_at": "2026-10-28T21:52:46Z", "doc_previews": true, "preview_tools": "ffmpeg 6.1.1"}
}
```

Error samples in `results[].files[].error_samples` contain only the field name and the reason, values at most
24 characters. A preview image for which ffmpeg exceeds the time limit appears there as
`thumbnail missing: ffmpeg time limit (120 s) exceeded: <path>`, for PDF rendering as
`thumbnail missing: pdfium time limit (30 s) exceeded: <path>`, a video inside a container
image for whose copy the temp folder has no room as `thumbnail missing: too little temp space to copy
the file from the image (… MiB needed, … MiB available): <path>` (the
medium stays, without a thumbnail; not a conversion error). `catalog_version` (= `meta.catalog_commit`) is the Git commit of the catalog,
with the suffix `-dirty` if `git status` under the catalog shows uncommitted or new files; without Git
`content:<sha256>`. `catalog_content_hash` covers the description files and the referenced `.ksy` files.

`--strict`: exit 2 if `conversion_errors`, `file_errors` or `uncovered_files` > 0
(structure not covered, see [Description format](description-format.md)) or if reading the image
gave notices (`image.warnings` in `run.json`: unreadable ranges read as zeros, incomplete segment
series, partitions or file systems left out, format not supported). Without `--strict` such notices
are printed as a warning at the end of the run. The case file and `run.json`
are still written completely in that case; the check comes after the run. Without `--strict` a run
with such errors is exit 0. Image, case file, catalog or input/output not readable/writable: exit 1,
cancellation: exit 3, other engine error: exit 4 – in these cases an existing case file
(run with `--overwrite`) stays unchanged (writing goes to `<out>.partial`, which replaces it only after success).

### `flowN6 detect --image <path> [--json]`

Detects the operating systems in the image (Android, iOS, macOS, Windows, Linux; several possible, e.g. for
disk images with several partitions) from typical system paths and, where available, reads the version
from `build.prop`, `SystemVersion.plist` or `os-release`. Also searches the image's folder for
files with `keystore` (Android) or `keychain` (iOS) in the name, matching the detected platforms;
files whose name starts with the image's name come first.
JSON: `{"image", "kind", "files", "systems": [{"platform", "name", "roots", "evidence"}],
"key_files": [{"kind", "path", "size"}], "warnings"}`. `roots` are folders in the image (`""` = root).

### `flowN6 extract case.db --image <path> [--out case.media/] [--max-size 50M|all] [--catalog <dir>] [--json]`

Copies media byte-identically to `<store>/<aa>/<sha256>` (every copy is re-hashed), including
carved ones. `--max-size all` copies without a size limit; files are streamed.
Embedded media (blobs in a DB) are re-read via their row; this requires the catalog.
JSON: `{"store", "copied", "already_present", "skipped_too_large", "skipped_blocked", "missing", "bytes"}`.
If not a single medium is found in the image with its recorded hash (nothing copied, nothing already
present), the image does not belong to the case: after the summary the command ends with exit 1 and
names the image recorded in `run.json`.

### `flowN6 enrich <case.db | case folder> [--image <path>] [--only transcribe|translate] [--redo-failed] [--config-dir <dir>] [--author <name>] [--approve-cloud] [--json]`

AI enrichment ([ADR 0071](decisions/0071-ai-transcription-and-translation.md)): transcribes voice
messages and recordings and translates chat texts and transcripts with the services set in
`<config>/ai.json` (the AI settings of FLOW). Results go into the sidecar (`case.notes.db`, for a
case folder `fall.notes.db`); the case file stays unchanged. Media come from the media store(s),
otherwise from `--image`. Existing results are kept (`--redo-failed` tries failed ones again);
Ctrl+C stops after the current item (exit 3). Refused with exit 1 while the AI services are off or
a cloud service has no consent — in the settings and for this case; `--approve-cloud` records the
consent of this case (sidecar, activity log `ai.consent`). A result that is replaced (re-run,
`--redo-failed`, discarding) stays in the sidecar as an earlier version with its provenance.
JSON: `{"transcripts": {"ok", "empty", "failed", "unsupported", "kept", "missing", "skipped"}, "translations": {…, "same"}, "audioSeconds", "elapsedMs", "runId", "transcriber", "translator"}`.

### `flowN6 embed <case.db | case folder> [--only text|images] [--redo] [--limit <n>] [--query <text> [--hits <n>]] [--approve-cloud] [--config-dir <dir>] [--author <name>] [--json]`

Embeddings for search by meaning ([ADR 0080](decisions/0080-embeddings-search-by-meaning.md)):
turns the texts of the records and the thumbnails of the images into vectors with the embedding
service set in `<config>/ai.json` and stores them in `case.vectors` next to the case file. The
case file stays unchanged; the sidecar gets only the entry in the activity log. A run continues
where an earlier one stopped; `--redo` throws everything away first (needed after changing the
model or the vector length). `flowN6 run --embed` does the same right after a run. For a case
folder with several exhibits the vectors go next to its index (`fall.index.vectors`); what the
exhibits already have is taken over instead of computed again.

A cloud service needs the consent of the settings and of this case, for exactly its host; without
it nothing is sent, not even the text of `--query` (exit 1). `--approve-cloud` records the consent
of the case (sidecar, activity log `ai.consent`). `flowN6 run --embed` checks this before the run
starts and takes the same option. Services in the own network need none.

Setting up the service, e.g. vLLM with a multimodal embedding model:

```sh
flowN6 ai config --set '{"enabled":true,"embeddings":{"provider":"endpoint","endpoint":{"baseUrl":"http://gpu-pc:8000/v1","model":"Qwen/Qwen3-VL-Embedding-2B"},"dimensions":512}}'
```

`--query <text>` creates nothing: it lists the records closest in meaning (`--only` narrows to
texts or images), with similarity, record key and a preview.
JSON: `{"model", "dimensions", "format", "textsNew", "textsKnown", "textsSkipped", "imagesNew", "imagesKnown", "errors", "imagesNote", "firstError", "seconds", "cancelled"}`;
with `--query`: `{"hits": [{"score", "kind", "key", "records", "preview"}], "model", "queryMs", "searchMs"}`.

### `flowN6 ai config|models|download|import|export|delete|transcribe|translate [--config-dir <dir>]`

- `config [--set '<json>']`: settings without keys, what this build can do (`cuda`, `ffmpeg`, threads,
  `whisperCpp`: the Whisper helper with its devices and the graphics card it uses, ADR 0084);
  `--set` merges JSON as in `ai.json` (e.g. `'{"enabled":true,"transcription":{"provider":"local"}}'`).
- `models`: catalog with install state (`--json`: JSONL, one model per line); `download <id>` (resumes, checks every file against the
  SHA-256 of the model host); `import <file.flowmodel | folder>`; `export <id> <file | folder>`;
  `delete <id>`.
- `transcribe <file>… [--language de]`: quick test with the configured service (local if
  transcription is off); several files give one JSON line each. Locally, Whisper models in GGML
  format run in the helper `whisper/flown6-whisper(.exe)` next to the program (`FLOWN6_WHISPER`
  for another path) on the graphics card if there is one (Vulkan, Metal), otherwise on the CPU;
  `"device":"cpu"` in the settings keeps the card out. `FLOWN6_AI_DEBUG=1` prints
  per piece language certainty, log-probability and time on stderr.
- `translate <text> [--target de]`: quick test of the translation.

### `flowN6 portable <case.db | fall> --out <folder> [--image <path> | --image <id>=<path> …] [--no-fall-images] [--max-media-size all|<size>] [--no-notes | --no-list-entries] [--viewer <folder> | --no-viewer] [--with-webview2] [--media-folder] [--catalog <dir>] [--hashset <file>] [--map <file.pmtiles> [--map-size 500M]] [--json]`

Builds a portable case for handing over ([ADR 0032](decisions/0032-portable-case.md)): case file,
`run.json`, media, sidecar and FLOW Explore in a new or empty folder. The recipient needs
neither the image nor the catalog nor an installation; the viewer opens the case on startup
(`start-case.txt`). The working case is only read.

- Media come from the case's media store, missing ones with `--image` from the image (like `extract`;
  embedded ones require the catalog). Default without a size limit.
- Blocked media (hash set, list with the effect "Block") are never copied; their SHA-256 values are in
  `case.hashset.txt` in the package, so that the viewer does not show them there either.
- `--no-notes` leaves out the sidecar (tags, notes, reports, imported lists including entries).
  `--no-list-entries` includes it, but without the entries of the imported lists and without the path
  of their source file: lists and hits stay visible, a new match is not possible at the
  recipient. The activity log stays unchanged (it names the name and source path of a list).
- Encrypted images: `flowN6 portable … --unlock …` as with `run`.
- Case with exhibits (folder with `fall.json`, ADR 0033): all exhibits with case file, `run.json` and
  media, case index (taken over or rebuilt in the package), `fall.notes.db`, `fall.hashset.txt`.
  Images per exhibit with `--image A1=<path>` (repeatable); without it the images from `fall.json`,
  `--no-fall-images` switches that off. `start-case.txt` names `<case>/fall.json`.
- The viewer comes from the folder of this program or from `--viewer <folder>`; if it is missing in the
  automatic case, the package is created without a viewer (warning). `--with-webview2` copies `WebView2/` along.
- Media are stored as an uncompressed `case.media.zip` with the index `case.media.idx` in the package
  ([ADR 0036](decisions/0036-media-store-as-zip.md)); the viewer reads directly from it. `--media-folder`
  writes the folder `case.media/` instead (e.g. for FAT32, at most 4 GB per file). The
  media store of the working case may itself be a ZIP.
- `--map <file.pmtiles>` ([ADR 0070](decisions/0070-base-maps.md)): the tiles of a local detail map
  around the locations of the case go into the package as `map.pmtiles`, so the recipient's viewer
  shows them offline; `--map-size` (default `500M`, `all` = no limit) caps the extract. A missing map
  file is exit 1.
- `SHA256SUMS.txt` lists the SHA-256 of every file of the package (`sha256sum -c SHA256SUMS.txt`).
- Every copied case file is compared with `case.sha256` in its `run.json`; a difference (case file
  changed after the run) is a warning.
- `flowN6 portable --verify <package> [--json]` checks a package instead: every file in `SHA256SUMS.txt`
  is re-hashed. Different or missing files and lines that leave the package are exit 2; a changed
  sidecar (`*.notes.db`, tags and notes of the recipient) is only listed, as are files the checksum
  file does not list (`unlisted`, added after the handover; the viewer's own `flown6-data/`, sidecars,
  SQLite side files and lock files excepted) – a warning, not exit 2. JSON (`kind`:
  `portable-verify`): `{"manifest", "files", "bytes", "ok", "mismatched", "missing", "notesChanged",
  "invalidLines", "unlisted"}`. A recipient who only has the viewer runs the same check in FLOW Explore
  (settings menu "Verify package …" or the case details).

An error or cancellation empties the target folder again. JSON: `{"out", "caseDb", "caseSha256",
"media": {"total", "included", "fromStore", "fromImage", "bytes", "tooLarge", "missing", "blocked",
"damaged", "tooLargeSample", "missingSample"}, "imageUsed", "notesIncluded", "listEntriesIncluded", "viewer",
"webview2Included", "mediaZip", "manifest", "files", "bytes", "warnings"}`.

### `flowN6 export <case.db | case folder> --format jsonl|parquet|case|html --out <path> [--overwrite] [--max-media-size 50M] [--annotations] [--json]`

Reads only the case file; the same case file → byte-identical output. A case folder with exhibits
(`fall.json`, ADR 0033) exports its case index `fall.index.db` (paths with the exhibit prefix) for
`jsonl`, `parquet` and `case`, if the index is up to date (otherwise exit 1: `flowN6 fall index` first);
`html` takes a single case file.
`jsonl`/`case` write one file (`--out` is an existing directory → `artifacts.jsonl`
or `case.jsonld` in it), `parquet`/`html` a directory. `--max-media-size` applies only to `html`.
An existing target is not replaced silently: if the target file exists (`jsonl`/`case`) or
the target directory is not empty (`parquet`/`html`), the export ends with exit 1 before anything
is written – except with `--overwrite`.

- `jsonl`: one line per artifact, ordered by ID: `id`, `record_key`, `description_id`, `deleted` (recovered
  from an earlier state, `source_ref` starts with `recovered:`), `ts` (unix ns), `ts_iso`, `data`, `time_raw`,
  `fields` (field types), `timeline` (datetime fields of the timeline), `error`,
  `provenance{path, sha256, md5, source_ref, description_sha256, description_version,
  description_status, engine_version, catalog_commit}` (plus `source_file_unknown: true` if the entry
  of the source file was lost through damage to the case file: `path` is then the placeholder
  `[source file unknown]/<id>`, below the exhibit in a case, and there are no hashes; in `parquet` the same
  placeholder path, in `case` a file without facets and with a description that says so), `media[{field, sha256, md5, mime, size,
  store_path, source_path}]`.
- `parquet`: `artifacts.parquet` (all, `data` as a JSON string; always written) and `<view_name>.parquet` per
  description file with at least one record (`data` as a struct; datetime → timestamp[ns, UTC], blob → struct{len, sha256},
  json → string), plus the column `deleted`; the file metadata carry `flown6.case_sha256`. Description
  files without records get no file; `files` in the report lists the files written. `.parquet` files in the
  directory that this export did not write (left over with `--overwrite`) are named as a warning.
  Layout in `crates/flown6-export/src/parquet_out.rs`.
- `case`: CASE 1.5.0 / UCO 1.5.0 JSON-LD, see `docs/decisions/0005-case-export.md`; the bundle names the
  case file's SHA-256 (`case_file_sha256: …`), every record carries the tags `record_key:<key>` and, if
  recovered, `deleted`. Examiner tags and comments are not part of it unless `--annotations` is given
  (only with `case`): then every annotated record is followed by a `uco-core:Annotation` (`object`: the
  record, `tag`: names of its tags, `statement`: its comments with author and time) from the sidecar
  (`<case>.notes.db`, for a case folder the case's). The report then has `annotations: {annotations,
  tagAssignments, comments, notExported}`.
- `html`: static viewer (`flown6-view`). Every medium is re-hashed while it is copied out of the media store
  (folder or `case.media.zip`); one that does not match its SHA-256 is left out and reported as damaged
  (`mediaDamaged`). The copy of `case.db` must match the hash taken at the start, otherwise the export
  aborts.

Checksums: `jsonl`/`case` write `<file>.sha256` next to the file, `parquet`/`html` write `SHA256SUMS.txt`
into the directory (`sha256sum -c` format, paths relative to the file's directory).

JSON: `{"format", "out", "case_sha256", "artifacts", "files": [{"path", "sha256", "rows"}], "manifest",
"warnings"?, "annotations"?}`.
Every finished export is recorded in the activity log of the sidecar as `export.<format>` (target
`--out`, detail: output path, its SHA-256 – of the file for `jsonl`/`case`, of `SHA256SUMS.txt` for
`parquet`/`html` –, the case file's SHA-256 and whether tags and comments were included). If the sidecar
cannot be written (read-only medium), a warning says so and the export still succeeds; a case file
without a sidecar gets one for this entry.
`--out` must not hit the case file, its sidecar `case.notes.db`, the sidecar's `-wal`/`-shm`/`-journal`, nor the
media store `case.media/` (or anything inside it, including `case.media.zip`/`.idx`); for `html` this also applies to `<out>/case.db`. Paths
are compared after resolving, even if `--out` does not exist yet.
Exit 1: case file missing/invalid, unknown format, invalid size, Parquet target is a file,
`--out` hits the case file, sidecar or media store.

### `flowN6 view [case.db | case folder] [--app viewer|processing|agent|flow|imager] [--port <n>] [--no-open] [--image <path>] [--catalog <dir>] [--hashset <file>] [--rebuild-index] [--memory-budget-mib <n>] [--max-open-cases <n>] [--vector-threads <n>] [--json]`

Starts FLOW Explore, the viewer, on `127.0.0.1` (never any other address). `--json` prints `{"url"}` instead of the
line with the address. The address carries the access token of this start
(`http://127.0.0.1:<port>/?t=<token>`, ADR 0086): opening it in the browser swaps the token for a
cookie; scripts send `Authorization: Bearer <token>`. Without the token every request is refused
(other users of the machine reach `127.0.0.1` too). `FLOWN6_LOCAL_TOKEN` (at least 32 characters
`A-Z a-z 0-9 - _`) sets a fixed token, e.g. for scripts and the Vite dev server. With `--image` the viewer's "Source" tab shows the
original row, and media are loaded from the image if needed. `--hashset`: file with one SHA-256/MD5
per line; hits can never be revealed. Further lists (highlight, known, block; NSRL, VICS,
keywords, PDQ) are managed by the "List matching" view or `flowN6 lists`.

Memory and threads follow the machine unless set (0 or absent = automatic; see
[performance.md](performance.md), section on the memory budget): `--memory-budget-mib` caches of all
open cases together, `--max-open-cases` cases held open at the same time, `--vector-threads`
threads of one vector search. The same keys `memoryBudgetMiB`, `maxOpenCases`, `vectorSearchThreads`
can be set in `flown6-defaults.json` next to the program (ADR 0062) and, for server mode, with
`flowN6 node browser`.

Without `case.db` the **case selection** opens with the recently opened cases. A case folder with
exhibits (`fall.json`, ADR 0033) opens its case index; an index that no longer matches (other
version, changed exhibit) is only rebuilt with `--rebuild-index` (this can take hours for large
cases), otherwise the viewer refuses.

`--app` selects which of the five programs (`viewer`, `processing`, `agent`, `flow`, `imager`; ADR 0009, 0014, 0021) runs in the browser; without a desktop build this is the
way to the interfaces of FLOW Process, FLOW Identify and FLOW. `--app flow` is the dashboard:
cases from `recent.json` with key figures (read only), running and finished runs from
`<config folder>/runs/*.json`, start of the other programs as separate processes. `--app agent` is the agentic
artifact search (see `flowN6 contribute`). `--app processing` creates a new case (choose the image and the
case folder via a file picker of the local server; after the image is chosen, the
page detects the operating systems like `flowN6 detect`, preselects the matching catalog platforms and asks,
for an Android or iOS extraction, for the keystore or the keychain – chosen automatically if such a
file lies next to the image, otherwise via the file picker or "continue without"; restrict platforms, choose the hash
algorithms per file, verify the hashes stored in an E01/AFF4 container (off by default; FLOW Process does not
hash the image as a whole otherwise), media copy on/off, progress and cancellation, afterwards the summary from `run.json` and "Open in FLOW Explore"). A run calls
the same functions as `flowN6 run` and `flowN6 extract`. Cancelling before the case file is
finished (also while it is being finished: indexes, full-text and content index) leaves no case
file behind; cancelling afterwards (media copy, AI steps) keeps the finished case file without the
remaining steps – except for a run into a case (new case or "Add to case"): an exhibit that was not
yet added to the case is removed completely (case file, `run.json`, `errors.jsonl`, media store),
so the case folder stays as it was. If FLOW ends while a run is going, the run stops on its own
(at the latest 20 s later, then hard) and leaves no partial case file. The summary shows notices of
the image access (unreadable ranges, incomplete segment series, format not supported, no files read)
as a warning, not as a clean success. Adding an image that is already an exhibit of the case asks
first. An existing case is replaced only after confirmation (the sidecar stays). "Replace"
writes to `case.db.partial` and swaps only after a successful run; if the run fails or ends
earlier, the old case stays unchanged. The image
is never uploaded; the browser only knows the path. "Close case" in the settings menu leads
back to the case selection. The "recently opened" list is in `<config folder>/flown6/recent.json`
(`%APPDATA%`, `~/Library/Application Support`, `$XDG_CONFIG_HOME` or `~/.config`), language and theme next to it in `settings.json` (defaults from `flown6-defaults.json` next to the program, ADR 0062). Paths in `recent.json` are stored absolute; a case is added only once the viewer listens, so a busy `--port` ends with "Port … is already in use" before the case is opened or remembered. If `portable.txt` lies next to the program, they are in `flown6-data/` next to it instead (portable mode, see `desktop/README.md`). Without `--catalog`
and `FLOWN6_CATALOG`, FLOW looks for `./catalog`, `catalog/` next to the binary and in the repo.

If the viewer runs under WSL, the file picker also accepts Windows paths: `E:\Cases\x` or `e:/x`
becomes `/mnt/e/Cases/x`. A drive whose `/mnt/<x>` exists but is not mounted is marked as
such (instead of showing an empty folder).

CSV export in the viewer (`;`, UTF-8 with BOM for Excel): cells that start with `=`, `+`, `-`, `@`, tab or CR
get a `'` prepended so that spreadsheet programs do not execute them as a formula; plain
numbers like `-12.5` stay unchanged. Times are UTC (`2026-06-17T14:00:21.123Z`); a local wall-clock time whose
zone is unknown (ADR 0088, "local time, zone unknown" in the viewer) has no `Z`. Columns of the picture, audio and
document tables that are put together from several fields (coordinates, dimensions, name, format, size) are exported
with the stored values: coordinates as `latitude, longitude` without rounding, sizes in bytes. The same applies to the
static HTML export.

The server answers only requests with `Host: 127.0.0.1:<port>` or `localhost:<port>`, and
writing requests only without an `Origin` or with its own `Origin` (protection against DNS rebinding and foreign
websites in the same browser).

Exception network mode ([ADR 0034](decisions/0034-flow-orchestrator-and-network-mode.md)): if it is switched on in
FLOW (or saved by `flowN6 node --persist`) and "Share this computer as a node" is chosen, `--app flow`
additionally listens via TLS on `0.0.0.0:<node-port>` (only paired orchestrators). It then prints a
`NOTE: LAN sharing is on …` line with the port(s), the JSON output carries `lanSharing`
(`{"nodePort", "browserPort"}`, `null` otherwise), and FLOW shows a notice while sharing is on. FLOW Explore opens a case
whose case node is another computer via that node.

### `flowN6 node [--name <n>] [--port 7346] [--roles imager,processor,agent,case,ai] [--share <name>=<path>]… [--slots auto|<n>] [--persist] [--catalog <dir>] [--config <dir>] [--json]`

This computer as a node in network mode ([ADR 0034](decisions/0034-flow-orchestrator-and-network-mode.md)),
without a window; the same as `FLOW.exe --node`. Switches on network mode and
sharing, takes over the given values (a share with the same name is replaced), starts the
TLS server and runs until Ctrl+C.

- **Only while it runs:** network mode, sharing and the given values apply to this run only;
  `<config>/net/net.json` stays as it is, so FLOW and `view --app flow` do not start listening in
  the LAN because of it. `--persist` saves them in `net.json` instead (FLOW then shares this
  computer at every start until it is switched off in Settings › Network mode). Pairings and
  browser access settings made while the node runs are saved either way. If the server does not
  start (e.g. the port is in use), nothing is left behind: with `--persist`, `net.json` gets its
  previous content back. JSON output: `persisted`.

- Output: name, identifier, fingerprint, address, roles and the **pairing code**. In the orchestrator:
  Settings › Network mode › Add node (address and code). The code is valid for one attempt;
  afterwards (also after a wrong one) the node generates a new one.
- Roles (default processor, case): `imager` (disk images, drives visible), `processor` (FLOW Process
  with queue and priorities), `agent` (FLOW Identify), `case` (case index, notes and viewer API
  of cases whose case node is this computer), `ai` (transcription and translation for other
  computers with the local models, [ADR 0071](decisions/0071-ai-transcription-and-translation.md);
  additionally `serve.enabled` in `ai.json`).
- `--share cases=/mnt/cases`: jobs name paths as `share:cases/…`; every computer enters the same
  name with its own path.
- `--slots`: this many FLOW Process runs at the same time, 1–16, or `auto`: decided by cores and free
  memory like the local limit (`min(cores / 4, free memory × 90 % / 4 GiB)`, 1–8). New nodes: `auto`; a node
  set up before keeps its stored number (the old default was 1) until `--slots` changes it. The output shows
  the number that applies. Further runs wait by priority, and within a priority the submitters take turns. Without network mode (or when this computer is not a node) the
  local limit applies instead: automatic from cores and memory, or set in FLOW's settings menu
  ("Concurrent runs", `processing.json` in the configuration folder, organisation default `parallelRuns` in
  `flown6-defaults.json`; see [ADR 0075](decisions/0075-several-exhibits-at-once-and-case-locks.md)).
- `--config`: a different config folder (e.g. for autostart under the SYSTEM account).
- The node accepts jobs only with the same engine version and the same catalog (content hash).

`flowN6 node code [--new] [--config <dir>]` shows the current pairing code of the running node
(`<config>/net/pairing-code.txt`); `--new` replaces it, and the running node uses the new one for
the next pairing. The code is replaced by itself after a successful pairing (or after 10 wrong
attempts); the node then prints the new one.

`flowN6 node peers [--remove <id|name>] [--config <dir>] [--json]` lists the orchestrators paired
with this node (name, identifier, fingerprint, when paired) or removes one; a running node refuses
it within seconds.

`flowN6 node browser [options] [--config <dir>] [--json]` shows or changes the browser access to
the cases of this node (server mode, ADR 0079). Without options it shows the settings. A running
node takes changes over within seconds.

| Option | Meaning |
|---|---|
| `--enable` / `--disable` | switch browser access on or off |
| `--port <n>` | HTTPS port for browsers (default 7347) |
| `--cert <pem> --key <pem>` | certificate of the organisation; without it a self-signed one for this computer (`<config>/net/browser-cert.pem`: trust it once on the clients; 825 days, renewed by itself) |
| `--session-hours <n>` | a session ends this long after signing in (default 12) |
| `--memory-budget-mib <n>`, `--max-open-cases <n>`, `--vector-threads <n>` | memory for the caches of all open cases, cases held open, threads per vector search; 0 = automatic from the machine; take effect when the node starts |
| `--admin <name>` / `--no-admin` | local administrator; password from `FLOWN6_ADMIN_PASSWORD` or asked for |
| `--ldap-url`, `--ldap-base`, `--ldap-user-filter`, `--ldap-user-bind`, `--ldap-bind-dn`, `--ldap-group-filter`, `--ldap-nested-groups <true\|false>`, `--ldap-ca` / `--no-ldap` | directory server (LDAP, Active Directory); password of the service account from `FLOWN6_LDAP_PASSWORD` or asked for |
| `--admins <principal,…>` | may work on every case |
| `--grant <case>=<principal,…>` | may work on the case (`user:<name>`, `group:<name>`); the case must be a case file or a case folder with `fall.json` (a folder with only `case.db` means that file) |
| `--view <case>=<principal,…>` | may only view the case |
| `--revoke <case>` | remove the case from the grants |
| `--audit [n]` | show the newest entries of the audit log (default 50) |
| `--test <name>` | try a sign-in and show groups and cases; password from `FLOWN6_TEST_PASSWORD` or asked for |

Sign-ins, opened cases and refused changes are recorded in `<config>/net/browser-audit.jsonl`. Repeats of a refused
change within ten minutes are one entry with their number and period (`repeats`, `first`, `last`).

With a service account (`--ldap-bind-dn`) a signed-in person is looked up in the directory again
at most every 10 minutes (before a case opens after that time, otherwise beside the request): a
removed or disabled account, or one that lost a group of its sign-in, ends the session (audit
entry `session ended (…)`); an unreachable directory does not. With a sign-in name pattern only
(`--ldap-user-bind` without a service account) such changes take effect when the session ends
(`--session-hours`). Reviewer, coverage snapshot and sync of device verification can be changed
only by administrators (ADR 0024, ADR 0079 addenda 2026-11-27).

`flowN6 node autostart [--remove] [--config <dir>] [--json]`: on Windows sets up the scheduled task "FLOW Node"
at system startup (SYSTEM account, highest privileges; run as administrator). Linux/macOS print
a systemd unit to copy (nothing is changed). JSON (`kind` `node-autostart`): `{"platform": "windows",
"task", "removed"}` or `{"platform": "systemd", "removed", "unitPath", "unit", "command"}`.

### `flowN6 image devices|browse|create|verify|scan|writeblock`

Create disk images ([ADR 0021](decisions/0021-creating-disk-images.md)); the source is only read.
Logical acquisition of selected files and live system: [ADR 0061](decisions/0061-live-system-and-logical-acquisition.md).

- `devices [--json]`: storage media as a tree: model, serial number, bus, size, write protection, below them
  partitions or volumes with file system, label and mount points, and the volumes on top of them
  (LUKS, LVM, APFS containers). Volumes across several storage media (MD-RAID, LVM across several
  devices, spanned Windows volumes, APFS Fusion) are listed separately under "Volumes spanning several
  devices" with their members. JSONL per device; compound volumes as `{"group": true, "device": …}`.
  Reading requires administrator or root privileges; under WSL without Windows storage media.
- `browse <source> [<folder>] [--mount <path>] [--read-mode raw|host] [--json]`: contents of a folder
  in a volume (`/dev/sdb1`, `\\.\C:`, `\\?\Volume{…}`), an image (E01, AFF4, AFF4-L, AD1, zip …)
  or a folder. `raw` reads the file system itself (including locked and deleted files under
  `[deleted]/`), `host` via the operating system from `--mount`; without it raw, and if that is not possible
  (no privileges, unknown file system) via `--mount`. JSONL per entry:
  `{"name", "path", "dir", "size", "files", "mtime", "deleted"}`. Versions (ADR
  0064): deleted files and files from shadow copies are listed at their original path, several
  versions of one path in one line (`state`, `versions`, `differs`); carved ones under `[carved]/`.
  `--snapshots` reads the existing shadow copies of a device (can take minutes),
  `--versions` shows all versions of the file `<folder>`, e.g.
  `browse '\\.\C:' Windows/System32/config/SYSTEM --versions`. Individual versions have a
  unique path `[deleted]/<state>/<path>` (e.g. `[deleted]/vss-2/…`) that can be chosen with `--select`.
- `create … --select … [--only-current]`: selected folders and files go into the container by default with
  all versions (deleted, existing shadow copies, earlier states; paths
  `[deleted]/<state>/…`, in AFF4-L with `flown6:state` and `flown6:originalPath`, in the CSV list
  columns `state` and `original_path`). `--only-current`: only the current state.
  Options of a disk image that have no effect here are refused (exit 1): `--write-block`, `--resume`,
  `--verify-source`, `--keep-rescue-image`, `--decrypt`, `--repair`, `--retries`, `--give-up`,
  `--device-wait`, `--segment-size`, `--compression`; likewise `--mount`, `--read-mode` and
  `--only-current` without `--select`. Files read from damaged parts of a source image are listed in
  the report under "Damaged files" and count for `--strict`.
- `create <source> --select <path> [--select …] -o <target> [--mount <path>] [--read-mode raw|host]
  [--snapshot] [--hash …] [--no-verify] [case data] [--then-run …] [--then-agent] [--json]`: logical
  acquisition: only the selected files and folders (path relative to the root, `/` = everything) into an
  AFF4-L container `<target>.aff4`, plus `<target>.files.csv` (path, size, modification time, MD5, SHA-1,
  SHA-256) and the report. Overall hash = SHA-256 over the sorted lines `path sha256`; the
  verification reads every file from the finished container. Unreadable files are listed in the report
  under "Not acquired", as is a selected path that does not exist (`not found on the source`, with a
  note; if no selected path exists, exit 1 naming them). Processing reads AFF4-L like any other image. `--format zip` writes
  an uncompressed zip with `$FLOW/files.csv` inside instead. Sparse files of 16 MiB and more
  are stored compressed in AFF4-L; deleted files (`[deleted]/…`) only if the selection
  itself lies inside them. Deleted entries with a name only (no content) are listed in the report under "Not
  acquired"; select one individually to store it as an empty file. AFF4-L records the inode / MFT
  record number (`flown6:inode`) and a recorded size that differs from the content
  (`flown6:recordedSize`) per file; Processing reads them back.
- Odd file names (ADR 0061, addendum 2026-11-17): folders are walked and files opened with the
  operating system's raw names, so every file is acquired. A name that is not valid UTF-8 or contains
  `\` (a separator for zip/AFF4-L readers) is stored percent-escaped – invalid bytes `%XX`, `\` →
  `%5C`, `%` → `%25`, only in such names (e.g. `a\b.txt` → `a%5Cb.txt`, `bad<0xFF>.txt` →
  `bad%FF.txt`); `browse`, `list` and `extract` show the escaped name, and `--select` accepts it (or
  the literal name). If an escaped name collides with a literal one, the later file gets `~2`.
  The original path is recorded: AFF4-L `flown6:nameEscaped`, `flown6:originalNameBytes` (hex) and
  `flown6:originalName` (text, U+FFFD for invalid bytes); CSV list columns `escaped_from_hex` and
  `escaped_from`; the report lists each such file under "Escaped names" as
  `<stored>  <- ORIGINAL NAME "<name>" (bytes hex …)`.
- A real file or folder called `[deleted]` is shown and stored as `[[deleted]]`, because `[deleted]/`
  holds the deleted files FLOW found (ADR 0064, addendum 2026-12-26); `--select` accepts `[[deleted]]`.
- Live folders (ADR 0061, addendum 2026-12-26): alternate data streams (Windows) are acquired as
  `<path>:<stream>` and empty folders as such; a selected file takes its streams along. In the CSV list
  the last column `stream` names the stream, and an empty folder is a line `<path>/` with size 0. The
  report counts both.
- Target and source (ADR 0061): if the target lies on a storage medium that is acquired raw,
  `create` aborts (exit 1); for folders there is a note in the report. When acquiring from a device of this
  computer, the computer, user, privileges, mount points and program path are listed in the report
  ("Running system"). `--snapshot` (Windows only, administrator) reads a mounted volume from
  a new shadow copy (VSS) that is deleted again afterwards.
- `create <source> -o <target> [--format e01|aff4|raw] [--compression none|fast|best|snappy|lz4|deflate]
  [--hash md5,sha1|md5|sha1|none] [--segment-size 1500M|4G|…|none] [--repair auto|off|sector|rescue|intensive]
  [--retries <n>] [--give-up <s>] [--device-wait <s>] [--no-verify] [--verify-source] [--resume] [--keep-rescue-image] [--strict] [--write-block]
  [--case-number …] [--evidence-number …] [--examiner …] [--description …] [--notes …]
  [--then-run <case-folder> [--catalog <dir>] [--platform <p>…]] [--then-agent] [--json]`:
  the source is a storage medium, a partition, a file or an existing image (conversion;
  for a raw image in segments the first one, `.001`; the others are read along).
  `--segment-size none` writes a single file without segmentation (also E01).
  The target gets the format's extension if it has none (`.E01`, `.aff4`, `.raw`); a raw target named
  like another container format (`x.E01`, `x.aff4`, `x.vmdk`, …) gets `.raw` appended (`x.E01.raw`), so a
  raw image is never mistaken for that format.
  `--give-up <s>` (also `FLOWN6_GIVE_UP_SECS`, default 3600) gives up on a storage medium that has
  delivered nothing for that long (and at least 1000 attempts in a row): the rest counts as unreadable,
  the map stays resumable. `--device-wait <s>` (also `FLOWN6_DEVICE_WAIT_SECS`, default 60) is how long
  a vanished storage medium (USB reset) is waited for before the acquisition stops in a resumable state.
  `--write-block` locks the source's storage medium during the acquisition via the operating system
  (Linux `BLKROSET`, Windows read-only attribute; root/administrator; ADR 0035).
  SHA-256 always, MD5/SHA-1 according to `--hash`. Afterwards the image is read again with the
  same image readers as for processing (not with the code that wrote it) and compared,
  past the operating system's file cache (Linux `O_DIRECT`, Windows `FILE_FLAG_NO_BUFFERING`, macOS
  `F_NOCACHE`), so that what is hashed comes from the target disk; if the target's file system does
  not allow that, with normal reads and a note in the report (`verification.uncached`: `true`/`false`).
  Compression (E01, AFF4) uses one thread per core; while a FLOW processing run (FLOW Processing or
  `flowN6 run`, seen through its run status file, ADR 0014) is active on the same computer, at most half.
  An existing target is never overwritten (exit 1); the only exception is `--resume` with the
  raw image of an interrupted acquisition or rescue and its map `<target>.map`, or an interrupted E01/AFF4
  with its `<target>.resume.json`. All formats of one name share the files next to the image, so a
  start is also refused (exit 1, before the source is read) while a later segment (`.E02…`,
  `.002…`) or one of `<target>.acquire.json`, `.acquire.txt`, `.errors.jsonl`, `.map`,
  `.rescue.map`, `.rescue.raw`, `.resume.json`, `.files.csv` exists (e.g. the report of an E01
  when an AFF4 of the same name is requested). An unsegmented raw image keeps only a raw extension
  (`.raw`, `.dd`, `.img`, `.bin`): `-o A1.E01 --format raw` writes `A1.raw`, `-o Case.2026.0815`
  writes `Case.2026.0815.raw`. Compression must exist for the format (E01: none, fast, best;
  AFF4: none, snappy, lz4, deflate, with fast/best for snappy/deflate; raw: none), otherwise exit 1;
  the report records what is written (`target.compression`, `target.segmentSize` with the E01
  minimum of 16 MiB) and absolute paths. The report is written when the source is open (state
  `running`; if it cannot be written, nothing is read, exit 1) and again with the acquisition hashes
  before the verification (state `verifying`), so a process that dies leaves them behind; a final
  report that cannot be written ends with exit 1 and `Report: NOT WRITTEN` (the image stays). When
  the source is an E01/AFF4 image, the data read is compared with the hashes stored in it: a
  mismatch (damaged or altered source) fails the verification (`verification.sourceStored`
  `false`, exit 2); bytes a damaged source delivered only as zeros (`repair.damagedBytes`) count
  for `--strict`. After `--resume` the report keeps the interrupted run under `previousRuns`
  (start, end, state, error, host).
  `--repair auto` chooses the level itself (sector by sector, rescue with map file `<target>.map` or
  `<target>.rescue.map`, intensive); `--resume` continues a rescue or an interrupted E01/AFF4
  (`<target>.resume.json`). During the normal pass a checkpoint is written every 30 s or 4 GiB
  (whichever first; `FLOWN6_CHECKPOINT_SECS=<n>`, `0` = off): E01/AFF4 `<target>.resume.json`, raw
  (one file) `<target>.map`, always only for data already fsynced to the target. So after a killed
  process or a power failure `--resume` continues from the last checkpoint (data written after it is
  cut off, the saved part is read back and hashed again); segmented raw is not resumable. The
  checkpoint is removed when the acquisition finishes. `--resume` is refused (exit 1) if the map or
  the report names another serial number than the source has; if one of the two is unknown, the
  report says that the disk could only be checked by its size. If a rescue gave up and the image was finished anyway, `--resume`
  writes a new image: first move the finished one with all its segments to another folder. E01 can name unreadable sectors in its own
  list (`error2`) only below sector 2^32 (2 TiB with 512-byte sectors); if there are any beyond, a
  warning in the log, the report and the summary says how many and that the map file
  `<target>.map` and the report are authoritative for them (AFF4 has no such limit). Report:
  `<target>.acquire.json` and `.acquire.txt`. Progress on stderr (`--json`: events as JSONL).
  `--then-run` then runs `flowN6 run` with `<case-folder>/case.db` (if this case file
  already exists: exit 1 before the acquisition, it is never replaced), `--then-agent` then
  `flowN6 contribute` on the image; if a pipeline step fails, this is recorded in the report and the
  exit code is that of the step. With `--json` and `--then-run` stdout gets exactly one object
  (`kind`: `image-run`, also when the run fails): `{"image": <acquisition report as with
  kind image>, "run": <the run's object without its flown6_json field, or null if the run
  produced none>}`; progress of both steps goes to stderr. Without `--then-run` the object is
  the acquisition report itself (`kind`: `image`). With `--then-agent` the object also has the result of
  `flowN6 contribute` under `identify`. Exit 2 on a verification mismatch or, with `--strict`, on
  unreadable sectors, 3 on cancellation, 1 on all other errors (source or target, read errors with
  `--repair off`, write errors); a half-written target image is then removed, the report
  (and for a rescue the map and the raw intermediate image) stays. Ctrl+C (on Unix also SIGTERM) is such a
  cancellation: the acquisition stops at the next block, removes the half-written target image, writes
  the report with state `cancelled` and ends with exit 3; the pipeline steps are skipped. In the
  `--then-run` step Ctrl+C cancels the run (the finished image stays); Ctrl+C during the
  verification (phase `verify` or `verify-source`) keeps the complete image, writes the report with
  state `done`, `verification.ok` `null` and `verification.cancelled` `true` ("Verification: CANCELLED"),
  skips the pipeline steps and ends with exit 5 – check the image later with `image verify`. In the interactive
  `--then-agent` it ends the process immediately. A second Ctrl+C always ends immediately: then
  the files written so far are left behind.
- `verify <image> [--report <json>] [--md5 …] [--sha1 …] [--sha256 …] [--json]` (expected values as 32, 40 or
  64 hex digits; anything else is exit 1, not a mismatch): re-hash the content and
  compare it with the acquisition report next to the image (`<name>.acquire.json`, for raw images with an
  extension other than `.raw`/`.dd`/`.img` `<file>.acquire.json`) or with the given values, and separately
  with the hashes the acquiring tool stored in the image itself (E01/Ex01, AFF4; listed in `compared` as
  e.g. `MD5 (stored in the image)`), so a report and an image that disagree are detected; mismatch:
  exit 2. Given values are trimmed and may be upper case; a value that is not 32 (MD5), 40 (SHA-1)
  or 64 (SHA-256) hex digits is an input error (exit 1). A damaged image (unreadable parts read as zeros, broken structures) is also exit 2, even without
  values to compare. JSON (`kind`: `image-verify`): `{"image", "size", "hashes", "expected", "compared",
  "mismatches", "damaged", "bad_bytes", "ok", "report", "stored"}`; without a report and given values, `compared`
  is empty, `ok` is `false` and the exit code is 0 (2 if damaged). Ctrl+C (on Unix also SIGTERM)
  stops re-hashing at the next block and ends with exit 3 without a result (nothing is written).
  An image that the acquisition report calls a raw image is re-hashed as raw bytes, even if its content
  looks like another image or archive.
  A logical container (AFF4-L or zip from `create --select`, ADR 0061) is verified file by file: every
  file is re-hashed and compared with the hash list (`<name>.files.csv` next to the container, for zip
  otherwise `$FLOW/files.csv` inside), and the overall hash (SHA-256 over the sorted lines
  `path SHA-256`) with the report or `--sha256`; the output counts files that match, differ, are missing
  in the container or are not listed (an empty folder counts as `<path>/`; their number is
  `empty_folders`). An AFF4-L container is also compared file by file with the
  hashes stored in it (`aff4:hash`, every algorithm present); without a `.files.csv` these are the
  hash list (`list`: `aff4:hash in the container`), so a container copied without its list can still
  be checked. Any difference is exit 2. JSON: `{"image", "logical": {"files",
  "list", "matched", "mismatched", "missing", "unlisted", "unreadable", "bytes", "list_sha256",
  "stored_checked", "stored_mismatched"}, "hashes", "expected", "overall_match", "ok", "report"}`.
  FLOW Acquire runs the same check as **Verify an existing image** (ADR 0061 addendum).
- `scan <source> [--unlock …] [--json]`: encrypted volumes (BitLocker, LUKS1/2, CoreStorage) with
  algorithm, identifier and protector types (JSONL per volume); with `--unlock` additionally whether the key
  fits (otherwise exit 2, with and without `--json`).
- `create … --unlock <key> --decrypt none|only|both`: for encrypted volumes the
  image is created as on the storage medium (`none`, default), only the decrypted one (`only`) or both
  (`both`: afterwards `<target>-decrypted.*` from the image just written). The decrypted image is
  the whole storage medium with the same partition table, the unlocked volumes in plaintext; own
  hashes, verification and report. `--then-run`/`--then-agent` take the decrypted image.
  `devices` shows already unlocked drives (Windows `\\.\D:` with BitLocker, Linux
  `/dev/mapper/…`) with the remark that they deliver plaintext.
- `writeblock [status|on|off] [--json]`: software write protection for **newly attached** storage media
  ([ADR 0035](decisions/0035-software-write-blocking.md)). Windows: USB `WriteProtect` and automatic
  mounting off (until `off`). Linux: volatile udev rule for USB/SD (until `off` or reboot). Switch it on before
  attaching the exhibit; attach the target medium beforehand. Requires
  administrator or root privileges. JSON (`kind`: `writeblock`):
  `{"supported", "active", "automount", "canChange", "method", "notes"}`.

### `flowN6 live volatile|memory`

Running system: acquire volatile data and RAM, in the order of volatility,
**before** the disk image ([ADR 0063](decisions/0063-volatile-data-and-memory.md)). Progress
on stderr (`--json`: events as JSONL as with `image create`), status file for FLOW (program
`live-volatile` or `live-memory`).

- `volatile -o <folder> [--json]`: creates the folder (if it exists, exit 1) and writes one JSON file per
  section `{"section", "collected", "collectedUnixMs", "host", "source", "count",
  "records"}` (time in UTC): `system.json` (computer, operating system, boot time, uptime,
  time zone, system clock in UTC and local time), `connections.json` (protocol, local, remote,
  state, PID, process), `arp.json`, `routes.json`, `processes.json` (PID, PPID, name, path,
  command line, user, start time in UTC), `listening.json` (open ports with process),
  `sessions.json`, `interfaces.json`. Linux reads `/proc` directly; Windows (`netstat -ano`, `arp -a`,
  `route print`, `tasklist /v /fo csv`, `query user`, `ipconfig /all`, PowerShell/CIM) and macOS
  (`ps`, `lsof -nP -i`, `netstat -anv`/`-rn`, `arp -an`, `who`, `ifconfig -a`, `sysctl`, `sw_vers`)
  call built-in tools; their unmodified output is stored under `raw/`. Plus
  `volatile.files.csv` (`path,bytes,sha256,written` per file) and the report
  `volatile.acquire.json`/`.txt` (sections, tools called, hashes, privileges, SHA-256 of the
  hash list). A failing section is listed with its error in the report; the others are still
  collected (exit 0). Cancellation (Ctrl+C): exit 3; the sections collected so far and the report
  with state `cancelled` stay. JSON (`kind`: `live-volatile`): the report.
- `memory -o <target> [--format lime|raw] [--json]`: RAM as LiME (default on Linux;
  a 32-byte header per range, readable with Volatility 3) or raw (offset = physical address, gaps
  filled with zeros). Without an extension, `.lime` or `.raw` is appended; an existing target is never
  overwritten, nor are `<target>.acquire.json`/`.txt` or `<target>.winpmem.log` of another
  acquisition (exit 1). MD5, SHA-1 and SHA-256 while writing; report `<target>.acquire.json`/`.txt`
  with source, ranges and hashes. **Linux:** `/proc/kcore` restricted to "System RAM" from `/proc/iomem`
  (alternatively `/dev/crash`, `/dev/mem`), requires root (without root: exit 1 with a note).
  **Windows:** raw only, with WinPmem (`winpmem*.exe` next to `flowN6.exe`, in `tools\` next to it or via
  `FLOWN6_WINPMEM`) and administrator privileges; WinPmem's output goes to `<target>.winpmem.log`.
  **macOS:** not possible (exit 1). Cancellation (Ctrl+C): exit 3, the half-written file is removed. JSON
  (`kind`: `live-memory`): the report.

### `flowN6 merge --out <case.db> <Name>=<case.db> <Name>=<case.db> … [--json]`

Merges case files (one image each) into a new case ([ADR 0022](decisions/0022-review-functions-and-aligned-ui.md));
the sources stay unchanged. Each source is placed under `<Name>/…`; `meta.sources` lists them with the
SHA-256 of their case file. Record keys are derived from the new path; tags, comments and bookmarks
of the source sidecars are carried over. Identical description files once; for different versions the
higher version (note). In the viewer: "Sources" filter, file system with one root per source, map with
"Meetings" of two devices. Target exists: exit 1.

### `flowN6 fall new|add|remove|index|show <case-folder> …`

Case with several exhibits ([ADR 0033](decisions/0033-case-with-several-exhibits.md)). A case is a
folder with `fall.json`; every exhibit keeps its case file (unchanged), the viewer reads the
case index `fall.index.db`, tags and comments are stored in `fall.notes.db`.

- `new <folder> --name <name> [--reference <file-reference>]`: create a case in a new or empty folder.
- `add <folder> --case <case.db> [--id A1] [--name <label>] [--image <image>] [--no-index]`:
  add a finished case file as an exhibit (schema ≥ 5, not a merged case file). The
  identifier is the path prefix and folder name and stays fixed; without `--id` the next free one (`A1`, `A2`, …),
  chosen under the lock of `fall.json` (parallel runs each get their own). A missing `--image` is reported.
  Tags, comments and bookmarks from the case file's sidecar are transferred to the case's sidecar.
  Afterwards the case index is updated (the new exhibit appended), except with `--no-index`. A case file that
  does not match the SHA-256 in its `run.json`, or that has the same content as an exhibit already in the case,
  is taken in with a note (and shown as a case problem in FLOW Explore).
- `remove <folder> <id> [--no-index]`: remove an exhibit from the case; its case file stays where it is,
  the index is rebuilt.
- `index <folder> [--rebuild] [--content-index on|off|auto] [--fts-fold on|off] [--compact]`: bring the index up to date: do nothing, append or
  rebuild. `--rebuild` rebuilds even an up-to-date index; it is written beside the previous index, which stays
  usable until the new one replaces it (an interruption leaves it as it was). The content index for the content filter ([ADR 0067](decisions/0067-large-case-stress-test.md); about
  as large as the record data again) is built automatically once the case has 1,000,000 records or more
  (`auto`, the default); `--content-index on` builds it regardless of size, `off` removes it and keeps it off.
  The setting is stored in `fall.json` (`contentIndex`: `true`, `false`, missing = automatic) and applies to
  later index updates. Removing the content index leaves its pages free inside `fall.index.db` (later appends
  reuse them) instead of rewriting the whole index; `--compact` afterwards gives that space back to the drive
  (SQLite `VACUUM`: needs about the size of the index as temporary space, and the case cannot be opened
  meanwhile). `--fts-fold on` makes the full-text search of the case find German spelling variants of each other
  (`Grüße`, `Grüsse`, `Gruesse`); stored in `fall.json` (`ftsFold: true`, missing = off). A change rebuilds the
  index (the full text is only folded when it is built anew); appends keep the folding of the index.
- `show <folder>`: case, exhibits and state of the index.

JSON: `new` and `show` → `kind` `fall` (`show`: `{"fall", "index"}`); `add`/`remove` → `kind` `fall-index`
(`{"mode", "added", "artifacts", "addedArtifacts", "seconds", "warnings", "salvaged", "skipped"}`, `mode` ∈
`fresh`, `append`, `rebuild`, `empty`), with `--no-index` → `kind` `fall-exhibit` (the exhibit); `index` → `fall-index`.

`flowN6 view <case-folder>` opens the case: a missing index is built and new exhibits are appended
(in the background, FLOW Explore shows the progress and can cancel it); an existing index that must be
rebuilt is only rebuilt with `--rebuild-index` (see `flowN6 view`). A case folder on read-only media is
opened with the index it has.

The CLI runs every step in the foreground and returns when the index is up to date. FLOW's case list
(`/api/launcher/fall/add|remove|index`) changes `fall.json` at once and updates the index in the background:
the answer carries a `job` (`{"id", "case", "op", "mode", "state", "step", "error", "seconds", "report"}`,
`state` ∈ `running`, `ready`, `failed`, `cancelled`), which `GET /api/launcher/fall/jobs/{id}` reports until it
is done; `POST /api/launcher/fall/jobs/{id}/cancel` stops it.
Both go through the same lock files of the case (ADR 0075).

### `flowN6 lists add|match|show|remove <case.db> …`

List matching without the viewer ([ADR 0019](decisions/0019-list-matching-and-similarity-index.md)); lists and
hits are stored in the sidecar `case.notes.db`, the case file is only read. Instead of `<case.db>` a case folder
with exhibits (ADR 0033) can be given: its case index (must be up to date) and `fall.notes.db`.

- `add <case.db> --name <n> --file <file> [--kind hash|keyword|pdq] [--policy alert|known|block] [--format auto|lines|csv|nsrl|vics] [--no-match]`:
  create a list and match it. Formats: one value per line (optionally with a label), CSV with a header line
  (MD5/SHA-1/SHA-256/PDQ, name, category), VICS JSON, NSRL RDS (SQLite from version 3 or `NSRLFile.txt`;
  read during matching, not copied). Keyword lists: one keyword per line, `/…/` or `re:…`
  for regular expressions.
- `match <case.db> [--id <n>]`: re-match all lists or one list.
- `show <case.db> [--id <n>] [--limit 200]`: the lists, or the values of one list with hits.
- `remove <case.db> --id <n>`: remove a list together with its hits.

JSON (`kind`: `lists`): `add` → `{"list"}`, `match` and `show` → `{"lists"}`, `remove` →
`{"removed"}`; `show --id` → `kind`: `list-matches` with `{"list", "matches", "truncated"}`.

Effect in the viewer: `alert` highlights (filter "Only hits", counter in the tree), `known` can be
hidden, `block` prevents revealing the media like `--hashset`. PDQ lists require the
similarity index (case schema 7 or recomputed in the viewer).

### `flowN6 list --image <path> [--package <pkg>] [--unparsed --catalog <dir>] [--json]`

JSONL, one line per file: `{"path", "size", "type", "platform", "package", "mtime"}`.
`type` ∈ `sqlite`, `sqlite-sidecar`, `plist`, `json`, `xml`, `abx`, `leveldb`, `image`, `video`,
`audio`, `text`, `binary`, `empty`. `--unparsed`: only files that no description file matches.

### `flowN6 version [--catalog <dir>] [--json]`

`{"engine", "engine_build", "description_schema", "catalog_level", "case_schema", "catalog": {"path", "version", "content_hash", "descriptions", "skipped"}}`.
`engine_build`: git commit the program was built from (12 hex digits, `+dirty` for a modified tree;
`FLOWN6_BUILD_COMMIT` at build time overrides it, `unknown` without git); the same value is in the run
report, `meta.engine_build` of the case file and acquisition reports.
`catalog_level`: what this engine reads (ADR 0078); `skipped`: ids of description files that need a
newer FLOW and were left out.

### `flowN6 importer list|test`

Own importers ([ADR 0089](decisions/0089-own-importers.md)): `*.yaml` files in `importer/` next to the
program, in the configuration folder and in the folders of `FLOWN6_IMPORTERS`; `run` loads them unless
`--no-importers` is given.

- `importer list [--config-dir <dir>] [--json]`: the folders searched (and whether they exist), the
  importers loaded from them, files that cannot be loaded (with the reason) and ids that are already
  taken. JSON (`kind` `importers`): `{"folders": [{"path", "exists"}], "loaded": [{"id", "file"}],
  "errors": [{"file", "error"}], "duplicates": [{"id", "file"}]}`.
- `importer test <importer.yaml> <data> [-n 10] [--json]`: runs one importer against an example file
  or a folder (searched like an image) in a temporary case and shows the first rows. JSON:
  `{"id", "files": [{"path", "rows", "errors", "error", "samples"}], "rows": [{"file", "at", "data",
  "error"}], "total"}`. An importer that cannot be loaded is exit 1.

### `flowN6 audit verify|viewing|node|acquisition`

Records that belong to the case or the image ([ADR 0090](decisions/0090-logging-and-records.md),
[ADR 0091](decisions/0091-logging-migration.md)). Checking is read-only and changes nothing; a
changed record is exit 2.

- `audit verify --case <case.db | case folder> [--json]`: recomputes every seal of the case's activity
  log (table `activity_seal` in the sidecar: SHA-256 over the previous seal and the entries since).
  Prints the hash of the last seal, the value to note down as an anchor. JSON (`kind`
  `audit_verify`): `{"ok", "seals", "sealed_upto", "unsealed", "last_hash", "first_bad_seal"}`;
  `unsealed` counts entries written after the last seal by a program that ended before sealing.
- `audit viewing --case <case> [--off | --on] [--author <name>] [--json]`: whether opening a record,
  a conversation or a media file in full is recorded in the activity log (`view.record`, `view.raw`,
  `view.thread`, `view.media`; default on). Switching is an entry itself (`audit.viewing_off`,
  `audit.viewing_on`).
- `audit node [--json]`: checks the audit log of this machine in network mode
  (`<config>/net/browser-audit.jsonl` and its rotated files): every line carries `prev` and `hash`.
- `audit acquisition --report <image>.acquire.json [--json]`: checks the seal of an acquisition
  report (disk, logical, RAM, live): the report, its error log and its hash lists. Reports written
  before 2026-11-29 have no seal (exit 1).

### `flowN6 diagnose [--save <file>] [--json]`

The diagnostic report ([ADR 0090](decisions/0090-logging-and-records.md) §7): the technical events of
every FLOW program on this computer of the last 7 days from `<config>/logs/` (codes, versions,
places in the program, durations; never paths, names or contents), after a privacy check that
withholds anything that looks like an address, a path or a long number. Nothing is sent: the report is
printed with the address of a prefilled GitHub issue; `--save` also writes it to a file to attach.
JSON (`kind` `diagnose`): `{"text", "issueUrl", "events", "withheld", "truncated"}`. The desktop
programs offer the same under *About FLOW → Report a problem*.

Diagnostic log: every program writes `<config>/logs/<program>.jsonl` (portable: `flown6-data/logs/`),
JSON lines, technical class only, rotated at 4 MB, 64 MB in all, entries older than 30 days removed.
A file `debug-until` with a Unix time in that folder switches on `debug` until then (at most 24 h).
`flowN6 view` and `flowN6 node` also show warnings on stderr. Event codes: [events.md](events.md).

## Catalog

### `flowN6 validate [<description.yaml|dir>…] [--catalog <dir>] [--fix-requires] [--json]`

Without files: the whole catalog (`--catalog`, else `FLOWN6_CATALOG`, else `./catalog`). A directory
stands for all description files below it (for a catalog root: below `descriptions/`). JSONL, one line per file:

```json
{"id": "android/com.example.chat/messages", "file": "…", "passed": true,
 "checks": [{"check": "schema", "passed": true, "issues": []},
            {"check": "fixture", "passed": true, "issues": [], "details": {"rows": 5, "errors": 0}},
            {"check": "ground_truth", "passed": true, "issues": [], "details": {"entries": 3, "matched": 3}},
            {"check": "determinism", "passed": true, "issues": []},
            {"check": "case", "passed": true, "issues": []},
            {"check": "pii", "passed": true, "issues": []}]}
```

A finding: `{"check", "at", "message"}`. Exit 2 if a file fails.

The check `pii` reads fixtures by their content (compressed files, databases with WAL and blobs, UTF-16,
EXIF …) and the values read from them. Parts it cannot read (encrypted, damaged, too large) do not fail it; they
are listed as `"details": {"not_read": [{"location", "reason"}]}`.

The schema check includes the catalog level (ADR 0078): `requires` must be exactly the level the
file needs. `--fix-requires` first writes that level into each file (inserts, changes or removes
the line `requires:` below `schema:`, nothing else) and then validates; with `--json` the line of
every file it changed has the additional field `"requires_fixed": <level>` (`1`: the line was
removed), unchanged files have no such field. A file for a newer FLOW
fails with `needs catalog level N, this FLOW supports level M – update FLOW`.

### `flowN6 findings --catalog <dir> [--package <pkg>] [--check] [--json]`

JSONL of the findings for a package (without `--package`: of all packages), across all platforms
and app versions, with provenance (`platform`, `package`, `app_version`, `file`, `line`).
Findings are data, never instructions. `--check` runs the PII gate over the findings
(exit 2 on hits; used this way in `catalog-validate.yml`).

## Contributions and agent

The commands `inspect`, `sample`, `synthesize`, `share`, `verify`, `truth extract`, `mcp`,
`contribute` and `pr` are described in [`agent/README.md`](../agent/README.md) and below.

### `flowN6 model-check [--net local|model] [--timeout 90] [--json]`

Connection test for the model `contribute` would use (same environment: `FLOWN6_PROVIDER`, `FLOWN6_MODEL`,
`FLOWN6_BASE_URL`, keys). Two tiny requests, nothing from an image: a plain one (address, key and model
name are right if it is answered) and one offering a tool. JSON: `label`, `ms` (first answer), `tools`
(the model called the tool – the agent needs that), `tools_error` (the server's reason if the second
request failed), `context` (context window in tokens an own server has loaded the model with, `null` if
it does not say; LM Studio, Ollama and llama.cpp do, `FLOWN6_MODEL_CONTEXT` overrides) and `context_min`
(16000: below it `contribute` does not start). Exit 1 if the model does not answer or lies outside `--net`. FLOW Identify runs it behind
"Test model".

### `flowN6 inspect --image <path> (--file <path> | --package <pkg>) [--json]`

Structure without contents: `{"files": [FileSchema]}`. SQLite: `sqlite.tables[]` (`name`, `kind`
table|virtual|shadow, `without_rowid`, `sql`, `columns[]` with `decl_type`/`notnull`/`pk`/`hidden`/`default`,
`row_count`), `indexes[]`, `triggers[]`, `views[]`, `encoding`, `page_size`, `user_version`. plist/json/xml:
`tree.paths[]` (`path` with `[*]`/`.*`, `types`, `count`). LevelDB: `leveldb.entries`, `leveldb.prefixes[]`.
Exit 1 if the file is not in the image.

### `flowN6 sample --image <path> --file <path> [-n 5] [--redact] [--json]`

First N rows per table by `rowid` (max. 50). With `--redact` (always for the agent tool): texts
replaced type-preservingly, numbers as `"<int>"`/`"<float>"` with `ranges` (`min`, `max`, `example`, `count`;
coordinates replaced by random points of the test rectangle; phone, SIM and device numbers stored as
numbers, recognised by the name of the field, by numbers with the prefix 999, marked `test_numbers`), blobs as `{"blob_len", "head_hex"}` (8 bytes),
`redactor_version`. The replacements depend on a random secret of the run that is never stored or
output: equal values are replaced the same way within one call, two calls give different replacements.
Without `--redact` only for the human at the terminal.

### `flowN6 synthesize --image <path> --file <path> --out <fixture> [--truth <truth.jsonl>] [--truth-out <path>] [--max-rows 10000] [--overwrite]`

New file with an identical schema and generated contents (rule 4); `{"report": {...}, "truth_out": …}`.
The contents depend on a random secret of the run, so a second call gives another file (and another
`out_sha256`): keep the fixture and the ground truth of the same call together.
`report.out_sha256` is never `report.source_sha256`. With `--truth` the ground truth is rewritten in the same
step; `report.truth.unmapped` names only field names, never values. Exit 2 if the
PII gate triggers on the output. If `--out` (or, with `--truth`, the ground truth target) already exists,
exit 1 before anything is written, unless `--overwrite` is given.

### `flowN6 share --staging <dir> --level 1|2 [--max-size 100M] [--image <path>]`

Interactive (stdin): shows the file list, sample rows, the total size, the sentence "These files become part
of the public repo. This cannot be undone." and the choice `[1] share redacted [2] share raw
(test device) [n] do not share`; Enter = do not share (exit 0, `"shared": false`), EOF = exit 3.
Stored in `staging/verification/<package>/<version>/` with `manifest.json` and `truth.jsonl`.

### `flowN6 verify <description.yaml> --against <verification-dir> [--by <github-user>] [--json]`

`{"passed", "rows", "truth_entries", "truth_matched", "issues", "manifest", "meta": {"verified_by"}}`.
Exit 0 passed, 2 not passed, 1 package/file missing. `meta.verified_by` is the entry that is copied
by hand into the description file.

### `flowN6 verification sync|push|pull [--server <url>] [--config-dir <dir>] [--json]`

Synchronize device verification with the central DB ([ADR 0024](decisions/0024-verification-on-the-device.md)).
`sync` uploads every file from `<config>/verification/outbox/` (`POST <server>/api/v1/submissions`,
content unchanged) and then fetches the snapshot (`GET <server>/api/v1/coverage`) to
`<config>/verification/coverage.json`. `push` does only the first step, `pull` only the second.

- **Server:** `--server`, otherwise `FLOWN6_VERIFICATION_SERVER`. If both are missing: exit 1 (the
  offline route via the website remains). Only `https://`; `http://` only for `127.0.0.1`, `localhost`, `[::1]`.
  No redirects, time limit 30 s, `User-Agent: flown6/<version>`, no other identifiers.
- **Config folder:** `--config-dir`, otherwise as for FLOW Explore (`FLOWN6_CONFIG_DIR`, portable mode,
  the system's folder).
- **Storage:** accepted submissions (HTTP 200/201) move to `sent/`. Rejected ones, including 409
  (`id_conflict`, `alias_taken`), stay in the outbox and are listed under `rejected`; `error` names the
  status and `code`, e.g. `HTTP 409 (id_conflict): …`.
- **JSON** (`kind`: `verification`), one line; FLOW Explore reads it:

  ```json
  {"uploaded": 1, "rejected": [{"file": "<id>.json", "error": "HTTP 409 (id_conflict): …"}],
   "outboxErrors": ["…"], "coverage": {"entries": 12, "generatedAt": "…"}, "coverageError": null}
  ```

  `coverage` is `null` if not fetched (`push`) or failed (`coverageError`).
- **Exit codes:** 0 also for rejected submissions or an invalid snapshot, as long as the server
  was reachable; 1 address missing or not allowed; 4 server not reachable (submissions
  uploaded up to that point are already in `sent/`).

### `flowN6 truth extract --in <dir> --out <truth.jsonl> [--tolerance 90] [--artifact <id>] [--utc-offset +02:00]`

Requires a model (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `FLOWN6_BASE_URL` + `FLOWN6_MODEL`).
Asks before sending ("These files are sent to <provider>. They stay local and do not go
into the repo.") and afterwards shows the table for correction. Empty directory → `"status": "draft"`;
if `--in` is missing or not a directory: exit 1 (`--out` stays untouched). JSON `kind`: `truth`.
Only this command and `verification` have network access; keys never appear in outputs.

### `flowN6 mcp [--image <path>] [--catalog <dir>] [--staging <dir>] [--truth <dir>] [--config-dir <dir>]`

MCP server over stdio (JSON-RPC 2.0, one message per line, protocol 2025-06-18). Tools:
`flown6_run_report`, `flown6_list_files`, `flown6_inspect`, `flown6_sample`,
`flown6_write_description`, `flown6_validate`, `flown6_ask_truth`, `flown6_synthesize_fixture`,
`flown6_truth_extract`, `flown6_share_package`, `flown6_findings`. stdout belongs to the protocol.
`--config-dir`: local catalog (ADR 0060); local descriptions with status `pending`, `verified` or
`shared` count as covered in `flown6_run_report` and are listed there under `local_descriptions`.

### `flowN6 pr --staging <dir> [--issue] [--repo FLOW-N6/FLOW] [--base main] [--catalog <dir>] [--ui terminal|json] [--config-dir <dir>]`

Shows everything that will be published and waits for a literal `yes` (no `--yes`, no
env bypass; otherwise exit 3). Only then `gh`/`git`: fork, branch, commit
`catalog(<package>): <artifact> v<n>`, push, PR or issue. `{"kind", "url", "branch", "commit_message", "files"}`.
`--ui json` as with `contribute` (for "Share on GitHub" in the viewer, ADR 0060); the user types the `yes`
there too themselves. If `--staging` is an analysis round (`round.json`), a pull request is only possible
with status `verified` (otherwise exit 2; `--issue` stays available), and after a pull
request the round is set to `shared`, as is its entry in the local catalog (`--config-dir`, default as for FLOW).

### `flowN6 contribute --image <path> --catalog <dir> [--staging <dir>] [--truth <dir>] [--net local|model] [--ui terminal|json]`

Guided mode in seven steps (progress `[n/7]` on stderr). Without a model exit 1 with instructions,
without input exit 3. Cancellation leaves only `staging/` behind.

`--net` limits what the agent may reach (ADR 0007): `local` only localhost (local model),
`model` (default) additionally exactly the host of the model endpoint. If the configured model lies
outside the level, step 1 ends as if there were no model. The runner receives the level as
`FLOWN6_NET`/`FLOWN6_NET_HOSTS` and enforces it itself (`agent/runner/net-guard.ts`).

`--ui json` is for FLOW Identify: outputs as `{"t":"say","text":…}`, questions as
`{"t":"ask","text":…}`, one line each on stdout, answers line by line on stdin; beforehand
`{"t":"net","level":…,"hosts":[…]}`, at the end `{"t":"result","result":{…}}`. Errors as usual on
stderr with an exit code. The `yes` confirmation before publishing stays literal. A question with
options to tick (the package selection) also carries `"options":[{"label":…,"detail":…}]` and
`"multi":true|false`; the answer is the numbers of the options (`2`, `1,3`) or free text, exactly as
typed in the terminal.

Agent: if a bundle `runner/run-step.mjs` exists under `--agent-dir` (default `<catalog>/../agent`),
the runner starts with `node[.exe]` from the same folder (portable app), otherwise `node runner/run-step.ts` from the PATH.

**Case mode** ([ADR 0060](decisions/0060-new-artifacts-supplement-and-verification.md)):
`flowN6 contribute --case <fall | fall.json | case.db> [--exhibit <id>] [--auto] [--package <pkg>] [--previous <n>] [--image <path>] [--config-dir <dir>] --catalog <dir>`.
The image comes from the case; a single case file becomes the case `<name>.fall/` next to it (exhibit
`A1`, not moved). The case alone is not enough: the search reads the image. If the image is no longer
where the case records it (moved, or the case was passed on without it), give its current location with
`--image`; the case is not changed, the round records the image (`round.json`, `image`) and
`round apply` reads the same one. One round `<case>/contrib/<n>/` per package (staging + `round.json`). No
ground truth questions: if all checks except `ground_truth` pass, the description file goes into the
local catalog (`<config>/catalog-local.json`) and the supplement source `<exhibit>-E<n>` is attached to the case.
No PR; device verification starts when the case is opened in the viewer. `--auto` asks no questions
(all suggestions, at most three packages; a question would be exit 3). `--previous <n>` starts a new
round for the package of round `n` with its deviations as context and discards round `n`.
Result: `{"status":"pending_verification"|"failed", "fall", "rounds":[{round, package, status, supplement, descriptions, dir}]}`.

### `flowN6 round list|apply|reject --case <case> [--round <n>] [--config-dir <dir>] [--json]`

Analysis rounds of a case (ADR 0060). `list`: rounds with status, package, supplement source.
`apply --round n`: takes over `contrib/<n>/private/verification.json` (written by FLOW Explore after the
verification): `verified` → ground truth from the confirmed records (stays under `private/`),
re-synthesize the fixture, full check, `pr.md`, status `verified`; `deviation` / `not_possible` →
status. `reject --round n [--reason …]`: detach the supplement source (the case file stays where it is), remove the local
descriptions, status `rejected`. JSON: `list` → JSONL, one round per line; `apply`/`reject` → `kind` `round`.
A round that does not exist: exit 1.

## Central DB: `flown6-hub`

A separate program (`crates/flown6-hub`), not part of the case programs; intended to run behind a
TLS reverse proxy ([ADR 0024](decisions/0024-verification-on-the-device.md)). Exit 0 success, 1 input,
4 internal error.

- `flown6-hub serve --db <hub.db> [--bind 127.0.0.1:8080] [--trust-proxy] [--requests-per-minute <n>]
  [--submissions-per-minute <n>] [--pending-per-day <n>] [--max-pending-total <n>]`: website (`GET /`)
  and API. Rate limits per client address (requests and submissions per minute, new submissions of
  unconfirmed reviewers per day) and a cap on stored submissions of unconfirmed reviewers;
  `--trust-proxy` takes the client address from the last `X-Forwarded-For` entry (only behind a
  reverse proxy that sets it).
  - `POST /api/v1/submissions`: at most 256 KiB, schema and signature as in FLOW Explore. 201 new,
    200 the same submission already stored or replaced: the same ID, the same key and a
    newer `created_at` (a session reopened and completed again) replace the stored
    version including results. Errors as `{"error", "code"}`: 400 `validation_error`, 403 `revoked`,
    409 `id_conflict` (same ID with a different key, or not newer) or `alias_taken`, 413
    `payload_too_large`. Response `{"id", "reviewer": {"alias", "status"}, "replaced"}`.
    A new key is created as `pending`; the same key may change alias and identity.
  - `GET /api/v1/coverage`: snapshot `flown6-coverage/1`. `reviewers` counts distinct confirmed keys,
    `pending_reviewers` distinct unconfirmed keys; revoked ones are left out entirely.
  - `GET /api/v1/stats`: public overview per description, platform and major version with the
    aliases of confirmed reviewers, plus `missing_apps` (apps not decoded, number of reviewers). Never
    names, organizations, contacts or keys.
- `flown6-hub reviewers list --db <hub.db> [--json]`: reviewers with status, identity and key
  (for the operator only).
- `flown6-hub reviewers confirm|revoke --db <hub.db> <alias|key>`
- `flown6-hub coverage --db <hub.db>`: snapshot on stdout.
