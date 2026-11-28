# 0056 – Cloud sync clients on Windows, incomplete SQLite journals, Chrome 2018

Date: 2026-11-13 · Status: accepted · extends: 0011 (variants), 0055

## Context

Cloud artifacts on the client are often central: the same documents may be synchronised with
Google Drive, Dropbox, OneDrive and Box. FLOW knew none of these clients on Windows. Furthermore:

- A Chrome `History` could yield nothing ("database disk image is malformed"): the image was taken
  during a transaction; the hot journal announces three pages but contains only two. Rolling back
  in the working copy destroyed the otherwise intact database.
- Chrome from 2018 has `cookies.secure/httponly/persistent` instead of `is_*` and
  `keyword_search_terms.lower_term` instead of `normalized_term` – "structure not covered".

## Decision

- **Google Drive "Backup and Sync"**: `windows/com.google.drive/cloud_files` (`snapshot.db`, path in
  the cloud via a recursive CTE over `cloud_relations`, times, size, MD5, shared, removed in the
  cloud) and `account` (`sync_config.db`: account, sync folder, computer name in Drive, version).
- **Dropbox** `account` (`info.json`: account type, sync folder, host, team, subscription). The `.dbx` databases
  are DPAPI-encrypted and are left out.
- **OneDrive** `accounts` (`settings/*/<cid>.ini`, UTF-16: library, ID, timestamp, type, sync folder).
- **Box Sync** `settings` (`item_status.db`, `item_status_configuration`: sync folder).
- **SQLite**: after applying WAL/journal, FLOW checks the copy (`PRAGMA quick_check`). If it is
  damaged, the state of the main file without companion files applies.
- **Chrome (Windows)**: variants `secure` (cookies schema 9) and `lower_term` (history schema 38)
  with fixture `fixtures/com.google.Chrome/v2018/…`, `no_last_access` for downloads (history schema 32,
  Chrome 2017) with fixture `fixtures/com.google.Chrome/v2017/…`.

## Consequences

- Cloud accounts, local sync folders and – for Google Drive – the complete cloud inventory incl. entries
  deleted in the cloud appear in the viewer.
- A damaged journal costs at most the last, unfinished transaction instead of the whole
  database. `quick_check` only runs if a WAL/journal was present.
- Added later (2026-11-13): Google "Drive for desktop" (DriveFS: `items`, `roots`, `media`) for
  Windows and macOS, checked on two real Windows images; Chromium variants for Edge/Brave and
  Linux/macOS (fixtures `v2017`/`v2018` per browser and platform).
- Open: OneDrive file lists (`.dat`, binary), Dropbox file lists (encrypted), DriveFS account
  e-mail (only in the logs).

## Checked

- Unit test: hot journal with a valid checksum but a wrong page → copy is discarded, main file
  read. Synthetic fixtures for all four clients and Chrome 2018 pass `flowN6 validate`.
- Real data (Windows 10, 2018): Google Drive account and cloud entries with paths; Dropbox,
  OneDrive and Box sync folders; Chrome history visits, search terms and cookies (expiry times
  beyond year 9999 shown as conversion errors).
