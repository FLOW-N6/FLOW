# 0039 – Windows traces: event logs, registry, prefetch, shortcuts, USN journal

Date: 2026-11-12 · Status: accepted · extends: 0038 (ESE, WOF)

## Context

The analysis of a Windows 10 workstation after an RDP intrusion showed that FLOW did not read the
most important Windows traces. The catalog only knew browsers, Timeline and the recycle bin. For the
sequence of events (RDP logon, Defender disabled, malware loaded and started, service and Run key as
persistence, privilege escalation via a named-pipe service, a user's files opened) manual work with
third-party tools was needed. Missing were:

- **Event logs** (`.evtx`): logons, RDP, installed services, Defender, PowerShell.
- **Registry**: autostarts, services, BAM, UserAssist, RunMRU, USB devices, Amcache.
- **Prefetch**: program execution with times and counter.
- **Shortcuts and jump lists**: recently opened files per user and program.

Scope (2026-11-12): identify gaps and, where sensible, implement them; excluding special
cases that will remain manual work in the future too.

## Decision

Five new source kinds, each with its own reader in `flown6-engine` (own implementations based on
public format descriptions, without third-party code) and descriptions in the catalog.

### `kind: evtx` (`evtx.rs`)

Binary XML with templates and substitution values, names inline on first occurrence, UserData.
**All chunks of the file** are read, not only those counted by the file header: a log that was not
closed cleanly has newer chunks the header does not know yet (on a real log this included a service
installation that other tools do not show). Row = event with `event_id`, `time`,
`provider`, `channel`, `computer`, `level`, `user_sid`, `system.*`, `data.*`. Descriptions
`windows/Microsoft.Windows.EventLog/{events, logons, process_creation, account_changes, log_cleared,
services_installed, rdp_sessions, rdp_connections, defender, powershell_scriptblocks}`.

### `kind: registry` (`registry.rs`)

regf hives; `key` is a glob over the key path (`/`, case-insensitive, `{a,b}` also across `/`),
`CurrentControlSet` is resolved via `Select\Current`; `rows: values` (default) or `keys`. Binary
values get helper columns `data_u32[i]`/`data_u64[i]` (number at byte 4·i), so that structures like
UserAssist or BAM are readable without a dedicated parser. **Transaction logs**: if the hive was not
written cleanly, FLOW replays `.LOG1`/`.LOG2` (format from Windows 8.1 on, `HvLE` entries,
Marvin32-checked, gapless sequence from that of the hive). On a real hive this surfaced 371 more
keys, among them a USB device that was missing from the primary file. Descriptions
`windows/Microsoft.Windows.Registry/{autostart_run, autostart_run_user, services, bam, userassist,
run_mru, typed_paths, usb_devices, computer_info, windows_version, amcache_files}`.

### `kind: prefetch` (`prefetch.rs`)

SCCA versions 17–31, uncompressed or MAM (XPRESS Huffman; the decoder from 0038 now handles multiple
64 KiB blocks for this). Version 30 occurs with two header lengths (counter at 0xD0 or 0xC8,
recognised by the offset of the metrics table). Descriptions `prefetch` (one row per file) and `runs`
(one per execution, via `records`).

### `kind: lnk` (`lnk.rs`)

Shell links per [MS-SHLLINK] (LinkInfo local/network, strings, tracker block) and jump lists
(compound file per [MS-CFB] with mini stream, `DestList` version 1 and 3/4). Descriptions
`windows/Microsoft.Windows.Shell/{recent_files, jump_lists, startup_items}`.

### `kind: usnjrnl` (`extract/usnjrnl.rs`)

NTFS change journal `$Extend/$UsnJrnl:$J`, USN_RECORD_V2/V3, read block by block (the stream is often
gigabytes in size and sparse at the start); a record only counts if its USN field matches its offset.
One row per entry with time, name, reasons (`FILE_CREATE|CLOSE` …) and MFT references. Until now FLOW
only took names of deleted files without time from the journal (ADR 0028); now it shows creation,
renaming and deletion of a file to the second. Description
`windows/Microsoft.Windows.NTFS/usn_journal`; fixture `$UsnJrnl_$J` (a `:` is not allowed in Windows
file names; the glob matches both spellings).

### General extensions

- **`source.where`** now applies to all source kinds (previously only `ese`): path as with `from` →
  regular expression.
- **Field option `zero_null`**: the value 0 counts as NULL (unset FILETIME instead of 1601-01-01).
- **Decode steps** `rot13` (UserAssist) and `utf16_strings` (readable UTF-16 strings of a binary
  value as `all`/`last`; WebCache downloads thereby yield URL, target, MIME type and referrer).
- Empty files or files consisting only of zeros (deleted entries without content) produce no row and
  no error for the new source kinds.

### Fixtures

Synthetic, with own small writers under `tools/fixtures/`: `make_evtx_fixtures.py` (binary XML with
templates, UserData), `make_registry_fixtures.py` (hives, plus a not cleanly written SYSTEM hive with
`.LOG1`), `make_prefetch_fixtures.py` (MAM and uncompressed), `make_lnk_fixtures.py` (links, jump list
as compound file). Values invented (quorvin, documentation addresses).

## Consequences

- Windows images yield considerably more artifacts.
- `events` takes in every event of all logs (hundreds of thousands on large systems); the targeted
  descriptions are meant for the analysis.
- Compatible with the canonical data layer: only existing categories (`logs`, `accounts`,
  `activity`, `network`, `apps`, `device_info`, `documents`).

## Checked

- EVTX: all logs of a real Windows 10 system record by record against python-evtx – same values
  (deviations only in presentation: GUID notation, time format, lists), plus additional events from
  chunks that python-evtx does not read. Both readers read the synthetic logs the same way.
- Registry: SYSTEM, SOFTWARE, SAM, NTUSER.DAT, Amcache of a real system key by key against
  python-registry (no missing or extra keys, values equal except for the presentation of device
  properties); logs replayed, Marvin32 hashes of all entries match,
  python-registry reads the result without errors. Amcache SHA-1 of an executable equal to the SHA-1 of
  the file.
- Prefetch: all real files except one consisting only of zeros; last run time matches
  the modification time of the file (Windows writes about 10 s after the start).
- LNK/jump lists: all links and jump lists of the real user profiles; times and paths match WebCache,
  prefetch and event logs.
- USN journal: a real journal yields as many entries as an independent parser.
- All descriptions in the catalog pass `flowN6 validate`.
- Not checked: EVTX older than Windows 7, registry logs in the old format (Windows 7), prefetch
  versions 17/23/26 and 31 on real data, `DestList` version 1, jump lists `CustomDestinations`,
  shellbags (UsrClass.dat), ShimCache (binary, different per Windows version).
