# 0053 – SAM accounts, file dialog MRU, crash dumps

Date: 2026-11-12 · Status: accepted · extends: 0039 (registry), 0044 (ShellBags), 0048

## Context

Further gaps on Windows systems (found on Windows 7):

- Logon counts are in the SAM hive (value `F` per account). FLOW did not read the
  SAM at all: no local accounts, no last logon, no logon counter.
- Which application accessed which folder and which files were opened –
  `ComDlg32\OpenSavePidlMRU` and `LastVisitedPidlMRU` (open/save dialogs) were missing. The values
  are shell item lists; under Windows 7 often library views (property store, several KiB), whose
  real path is present as an embedded shell item list.
- Bug check codes of crashes – `Windows\Minidump\*.dmp`. FLOW only listed the files.
  Next to them were Chrome Crashpad minidumps (user mode) without evaluation.

## Decision

- **Source kind `registry`, key rows**: at `SAM\Domains\Account\Users\<RID>` additionally `sam.*`
  (name, full name, comment from `V`; last logon, last failed logon, password set, expiry,
  RID, ACB flags, failed and logon counters from `F`; linked Microsoft account from
  `InternetUserName`). `0x7FFF…` ("never") becomes null. Description
  `windows/Microsoft.Windows.Registry/user_accounts`.
- **Source kind `registry`, value rows**: new helper columns for binary values up to 64 KiB – `pidl_path`
  (path from a shell item list), `utf16z` (leading UTF-16 text) and `pidl_after_text` (list after
  the text) – as well as `mru_rank` in keys with `MRUListEx`/`MRUList` (0 = most recently used).
  Descriptions `opensave_mru` and `lastvisited_mru`.
- **Shell items**: items without a name of their own (library/search views) that embed a list starting
  with a drive item yield its path; localised resource names (`@shell32.dll,-21813`)
  do not count as folder names; the user profile GUID is called `%USERPROFILE%`; further known-folder
  GUIDs (Documents, Pictures, Music, Videos, Libraries, Recycle Bin …). Also applies to ShellBags.
- **New source kind `crashdump`**: kernel dumps (`PAGEDU64`/`PAGEDUMP`, only the 4 KiB header: bugcheck code
  and name, parameters, crash time, build, processors) and user-mode minidumps (`MDMP`: program from
  the module list, PID, process start, time, exception code/name/address, build). Reads by seeking; a
  `MEMORY.DMP` of gigabytes costs only the header. Descriptions
  `windows/Microsoft.Windows.CrashDumps/{kernel_dumps,user_dumps}` (all `*.dmp`, separated by kind).

## Consequences

- Local accounts with logon counters, files opened/saved in the dialog (also on remote
  drives) including their order, and crashes (driver problems, program crashes incl. deleted
  tools) appear in the viewer.
- `mru_rank`: the key time applies only to rank 0 – noted as such in the column label.

## Checked

- Unit tests: kernel dump header, user minidump (modules/exception/MiscInfo), garbage; PIDL with
  drive/folder, library view with embedded list, resource name. Synthetic fixtures
  (SAM, ComDlg32, dumps) pass `flowN6 validate` with ground truth.
- Real data (Windows 7): SAM logon counter and last logon as expected; OpenSavePidlMRU with
  complete paths; LastVisitedPidlMRU with program GUIDs; kernel minidumps (bug check code, times);
  Chrome Crashpad dumps (process, PID, exception code).
- Not covered: DUMP_HEADER32 only from documentation (no real 32-bit dump at hand, time only if
  plausible), Windows XP `OpenSaveMRU`/`LastVisitedMRU` (text instead of shell items), delegate items
  (0x74) without an embedded path appear without a name.
