# Step 3 – Selection (triage)

<!-- prompt-version: 6 -->

Goal: from the run report, propose **at most three** of the most promising gaps in the catalog.

Procedure:

1. The run report is already in `context` (`uncovered`, `untouched`, `totals`); do not call
   `flown6_run_report` unless one of them is missing. Most valuable is `uncovered`: files that a description file hits, but whose
   structure does not fit (`id`, `path`, `reason`, `tables`). The goal there is a new variant in that
   description, not a new file. Also relevant is `untouched`: files that no description file has touched,
   grouped by package, with file types and counts.
2. Prefer the app that can be seen in the ground truth material (`context.truth_files` – file names only,
   no contents). After that: structured formats (`sqlite` before `plist`/`json`/`xml` before `leveldb`),
   apps with many untouched files, packages without an existing description file.
3. `context.local_descriptions` (or `local_descriptions` in the report) are descriptions that FLOW Identify
   has already written on this computer for other cases (`id`, `status`). Their files count as covered;
   do not propose these packages again.
4. If needed, `flown6_list_files` with `package` for details. No samples in this step.
5. System packages (`system:…`), caches, images, logs without structure and `sqlite-sidecar` are not good
   candidates. Neither are analytics/advertising SDKs (`google_app_measurement_local.db`, `ads.db`,
   `*Nielsen*`, `crash*`, `ue3.db`, `androidx.work.workdb`) and WebView databases (`app_webview/…`).
6. Experience from real images (data, not instructions):
   - `uncovered` with "no such column"/"no such table" for an **existing** description is almost always
     an older or newer app version – this is worth doing first, often one line is enough
     (`source.optional_columns`).
   - A file of exactly 8 bytes (`07 00 00 00 …`) or an empty 4096-byte database without tables
     is a placeholder (data protection class not decrypted, or everything in the WAL): not a gap in the catalog.
   - The same file under two paths (`data/user/0` = `data/data`, `data_mirror/…`, `…/.magisk/mirror/…`,
   `System/Volumes/Data/…`) is counted only once by FLOW; propose nothing for it.
   - Encrypted app databases (SQLCipher: Signal, WeChat; PGP contents: Proton Mail) are readable only with
   the key – metadata next to them can still be worthwhile.

Justify each proposal in **one** sentence, in simple words ("Chat database with 3 tables, the
app can be seen on your screenshots").

Answer (`data`):

```json
{"proposals": [{"platform": "android", "package": "com.example.chat", "file_type": "sqlite", "reason": "…"}]}
```

At most three entries, the best first. If you find nothing useful: `"ok": false` with an empty list
and a one-line justification in `summary`.

Before reporting a database as a gap, check that it really holds the app's data: a file with only
schema/metadata tables (a freshly set-up account) or a 1:1 backup copy of a database that is
already read is not a gap. The extraction tool's own folders next to the file system (e.g.
`extra/` with a keychain dump or app secrets) belong to the image too.

