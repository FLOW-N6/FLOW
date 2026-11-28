# 0059 – Optional columns, duplicate paths (firmlinks, Magisk), no foreign platform collections

Date: 2026-11-13 · Status: accepted · extends: 0011 (variants), 0058 (platform filter)

## Context

Real Android extractions and logical macOS collections show three patterns:

- Older app versions do not yet know individual columns (Google Messages without
  `parts.file_size_bytes`, Photos without `purge_timestamp`, WhatsApp without `group_jid_row_id`, Kik
  without `user_type` …). One variant with a copied query per gap is hard to maintain.
- The same file appears twice: macOS file collections contain the data volume under
  `System/Volumes/Data/…` and, via firmlinks, at the usual locations; extractions of rooted
  Android devices contain `sbin/.magisk/mirror/data/…` next to `data/…`. Every record was duplicated.
- If a cross-platform collection (e.g. `filesystem/timestamps`) did not exist for the detected
  platform, the alphabetically first variant ran – an Android image showed
  "chromeos/filesystem/timestamps".

## Decision

- **`source.optional_columns`** (`sqlite` only): `{ table: [column, …] }`. If declared columns are
  missing, FLOW creates a temporary view of the same name for the duration of the query
  (`SELECT rowid, *, NULL AS <column> FROM main.<table>`); SQLite looks up unqualified names in
  `temp` first. The query stays unchanged, and so does the database. Variants remain for other
  tables or other logic (Telegram `messages` instead of `messages_v2`, Keep without FTS table,
  Chrome autofill before `addresses`).
- **Alias paths**: When matching files to descriptions, a path is dropped if the same path exists
  without `System/Volumes/Data/` or without `<folder>/.magisk/mirror/` (like the ChromeOS bind
  mounts already, ADR 0058). Only copies that have an original are dropped.
- **No foreign platform collections**: If an operating system is detected and a cross-platform
  collection does not exist for that platform, no variant runs. Missing variants added:
  `android/filesystem/timestamps`, `ios/filesystem/volumes`.
- **iOS under macOS**: In addition to packages that exist for macOS, iOS descriptions are dropped
  whose artifact exists in the corresponding macOS package (`com.apple.mobilesafari/history` →
  `com.apple.Safari/history`); tabs and searches remain.

**Addenda (2026-11-14), from checks on real mobile images**

- `optional_columns`: If the declared table is missing entirely, it is an empty table with these columns.
- More alias paths: `data/user/0/…` and `data_mirror/data_ce|data_de/null/0/…` (Android) are dropped
  if the same path exists under `data/data/…` or `data/user_de/0/…`.
- Untouched files: the `filesystem` collections do not count as touching; otherwise the list would
  always be empty and show no app without a description (basis of the selection in the agent).
- SQLite: `quick_check` errors caused by missing extensions ("unknown tokenizer", "no such module",
  e.g. Apple's address book) do not count as corruption – otherwise the WAL state would be lost.
  An attached neighbour file (`attach`) that is not a readable database (placeholder of a file that
  was not decrypted) counts as missing instead of aborting the run of the main file.
- Time: Exactly 1970-01-01T00:00:00Z is empty in a nullable time field (placeholder, e.g. Cocoa −978307200).
- Archives: A tar with adb backup layout (`apps/<pkg>/db/…`) gets the device paths like an `.ab`; an
  iTunes/Finder backup in zip/tar is detected (encrypted → clear message, otherwise unpacked and read).
  The hint about `--unlock` now appears only for BitLocker/LUKS.
- Detection: iOS sysdiagnose archives (`logs/MobileActivation`, `logs/MobileLockdown`); PowerLog also under
  `logs/powerlogs/`.
- HEIC preview without HEIF-capable ffmpeg: the embedded preview image (or main image/first tile) is
  passed from the HEIF container to ffmpeg as an HEVC stream (`crate::heif`).
- Spotlight journals: attribute sets also nested (iOS 15+); content type, title, app, times as fields.
- Viewer: The PDF preview returns keyboard focus (keyboard shortcuts after a password prompt).
- Agent "Find new artefacts": prompts extended with these patterns (prompt-version 2).

## Consequences

- A missing column is one line in the description file; the fields stay empty.
- Queries on `<table>.rowid` keep working (the view provides `rowid`).

## Open

- Decrypt password-protected iTunes/Finder backups (`--unlock`); today only a clear message.
- Binary sources: split rows only after decoding (protobuf list) (Google Maps search history).
- Substring field for xml/plist (e.g. `user@host` in the ADB key); hex representation for binary text.
- iOS 14 Apple Maps (name/address in protobuf `ZMAPITEMSTORAGE`), iOS 18 PowerLog "Quarantine" files,
  Brave iOS (older tabs), Threads cache with multiple JSON documents, macOS Notes/Reminders of
  older versions.
- Apps without a description so far: Verizon RDD (Wi-Fi/locations, ALEAPP module exists),
  calculator vault `com.calculator.hideu`, notes `com.ztnstudio.notepad`, Opera, Garmin Connect, Burner;
  Signal/WeChat only with a key (SQLCipher).

## Checked

- Derived fixtures with an old schema (column removed, table renamed) and dedicated older
  fixtures for Messages, Photos (two generations), Keep, Snapchat, Chrome autofill, WhatsApp,
  Kik, Gboard, Telegram – `flowN6 validate` passes. Unit tests for firmlink and Magisk aliases.
- Real images: macOS 15 file collection (all records previously duplicated), Android extractions with Magisk.
