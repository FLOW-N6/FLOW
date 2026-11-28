# 0058 – ChromeOS, Linux and macOS artifacts, platform filter, robust APFS

Date: 2026-11-13 · Status: accepted · extends: 0026 (file systems), 0042 (format table), 0056, 0057

## Context

On real ChromeOS, Linux and macOS images (checked in the viewer, too), FLOW found much less than
on Windows and Android:
FLOW did not know ChromeOS at all; shell histories, FSEvents, trash and `recently-used.xbel`
were missing. Descriptions of other platforms ran along and produced duplicate or wrong
records. An APFS container with a damaged system volume could not be read at all, and
LZVN-compressed files (decmpfs) stayed unreadable. In the viewer, some collections lacked
meaningful values in the list, and placeholder times appeared as errors.

## Decision

**Platforms**
- New platform `chromeos`: in the model, in the schema, in detection (`mount/user/Preferences`,
  `chronos/Local State`) and in verification/viewer. Descriptions under `catalog/descriptions/chromeos/`
  (Chrome profile under `home/.shadow/<hash>/mount/user`, system messages, battery, USB devices).
  ChromeOS mounts the same profile several times; duplicate hits via these bind mounts are discarded when
  assigning the files.
- Platform filter: if FLOW recognises an operating system, only descriptions of the recognised
  platforms run; macOS lets iOS run along, except for packages that also exist for macOS (own
  schema, e.g. PowerLog). `filesystem`, `Crypto`, `WebServer`, GPX and
  Windows crash dumps stay platform-neutral. `flowN6 validate` and `RunOptions::any_platform` switch the filter off.
  Descriptions with a platform-independent glob (`**/…`, `$FLOW/…`) run only once per image.

**New source kinds and fields**
- `shell_history`: bash (with `#<time>`), zsh (extended history, continuation lines, "metafied"
  bytes), fish. One row per command.
- `fsevents`: `.fseventsd` pages v1–v3 (gzip), path, event ID, flags (big endian, checked on real
  files) as text; file time as upper time bound.
- Text sources: gzip is unpacked; `multiline: true` applies the pattern to the whole file; the
  groups `syslog_time`/`iso` yield UTC and `time_year_assumed` (year from the file time; a
  month later than the file's month counts as the previous year).
- File kind `encrypted` ("Encrypted files" per platform): ZIP with password, PDF with
  `/Encrypt`, Office with `EncryptedPackage`, 7-Zip AES, RAR5 with encrypted headers – detection
  by format only, no opening.
- Android Binary XML (ABX, Android 12+) is converted to text XML before the XML parser.

**Descriptions**
- Linux: shell history, users (`/etc/passwd`), USB devices, `auth.log`, system information
  (hostname, os-release), network connections (NetworkManager), trash (Freedesktop),
  recently used files, Thunderbird, `utmp` (real logons only).
- macOS: shell history, FSEvents, Photos, Thunderbird, `utmpx`, PowerLog (foreground app,
  app life cycle, network per process, sleep/wake, time zone).
- All platforms: keychains/password stores as files (`secret_stores`), encrypted
  files, volumes (ADR 0057).

**Values and presentation**
- Numeric time fields that may be empty: `0` is empty (like `zero_null`). Values outside
  years 1..9999 (Apple `distantFuture` and the like) are empty in such fields instead of conversion errors;
  the raw value stays in `time_raw`.
- List summary (Rust `catalog::summary` and `web/src/summary.ts`, same rule): a
  meaningful key (text, not hex/UUID/digits, not a path) comes first.
- Categories "Media" and "Documents" require a `media_ref` field (the viewer shows them by
  file kind); the catalog loader checks this. Some collections were re-sorted (jump lists,
  recently used, ShellBags → activity; cloud items → file system).

**File systems**
- APFS: damaged child nodes only skip their subtree; volumes are mounted per checkpoint,
  a damaged volume is skipped with a warning (older checkpoints as
  fallback). File system warnings appear in the run as skipped parts.
- decmpfs: LZVN (type 7 inline, type 8 in the resource fork with offset table) and type 9 (raw with
  prefix `0xCC`).
- SQLite: after WAL/journal recovery `PRAGMA quick_check`; if it fails, the database is copied again without the
  companion files.

## Consequences

- ChromeOS, Linux and macOS images answer the usual questions of a case (commands, USB, Wi-Fi,
  trash, deleted files according to FSEvents, app usage) without by-catch from other platforms.
- The platform filter may hide a description whose platform FLOW does not recognise; in
  that case everything runs (no detection = no filter).
- Open: macOS variants for Notes and Reminders of older versions (not yet seen with content),
  further PowerLog tables, meaning of the event codes in PowerLog (raw today).

## Checked

- Synthetic fixtures with ground truth for all new descriptions (`flowN6 validate`),
  unit tests for ABX, LZVN, FSEvents, shell history, encryption detection.
- Real ChromeOS, Linux and macOS images: findings as expected (USB devices, Wi-Fi networks,
  trash, encrypted archives); macOS Big Sur: data volume readable despite a damaged system volume,
  file errors after LZVN almost gone.
