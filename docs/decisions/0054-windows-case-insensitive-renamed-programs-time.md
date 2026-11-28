# 0054 – Case-insensitive Windows paths, renamed programs, IFEO, system time, startup/shutdown

Date: 2026-11-12 · Status: accepted · extends: 0037 (hidden data), 0039 (event logs, registry), 0053

## Context

Further gaps on Windows systems:

- A Windows image can have the user folder `USERS\` (upper case). All Windows descriptions
  with `Users/*/…` then matched nothing – NTUSER, browsers, jump lists, recycle bin details were missing. NTFS and FAT do not distinguish upper and lower case; FLOW's globs did.
- A classic backdoor on the logon screen replaces an accessibility program (e.g. the screen
  magnifier `magnify.exe` is a copy of `cmd.exe`), often together with a changed system time.
  FLOW knew neither renamed programs nor `Image File Execution Options`, time-change or
  startup/shutdown events.

## Decision

- **Globs**: `Glob::case_insensitive()`; the runner uses it for all descriptions with
  `platform: windows` (`path_glob`). No allocation during comparison (ASCII directly, otherwise
  character-wise lower-casing).
- **Renamed programs**: new pseudo kind `renamed_executable` of the source kind `file` and description
  `windows/filesystem/renamed_executables` (category "Wrong file extension"): `.exe/.scr/.com` whose
  name does not match the `OriginalFilename` of the version resource (ignoring extension, `.mui`, upper/lower
  case; copies with a suffix such as "setup (1).exe" do not count). Microsoft names many of its own
  programs differently internally (Magnify = ScreenMagnifier, Narrator = SR, dfrgui = lhdfrgui – over a
  hundred such cases on a stock Windows 8.1 system); a Microsoft program therefore only counts as renamed if its
  original name is a shell or a well-known attacker tool (cmd, powershell, explorer,
  certutil, rundll32, psexec …). For other vendors, variants with at least five identical
  leading characters do not count. Columns from the version resource:
  original and internal name, description, company, product, version. The resource is only read
  if a description asks for this pseudo kind (seek, at most 64 KiB).
- **Registry** `ifeo_hijack`: `Image File Execution Options\*\Debugger|VerifierDlls` and
  `SilentProcessExit\*\MonitorProcess` (also Wow6432Node).
- **Event log** `time_changes` (Security 4616, Kernel-General 1 with reason) and
  `startup_shutdown` (Kernel-General 12/13, EventLog 6005/6006/6008, User32 1074 with program,
  reason, type, user).

## Consequences

- Windows images with deviating spelling (`USERS`, `ntuser.dat`, `WINDOWS`) are fully
  evaluated; more descriptions match.
- Every `.exe` with an MZ header is hashed for the new description (candidate); only renamed ones
  are listed.
- Programs without a version resource (many hacker tools, script compilations) stay unrecognised;
  ShimCache, Prefetch and Amcache remain for those.

## Checked

- Unit tests: case-insensitivity in the glob (also character classes, non-ASCII); PE version resource
  (PE32+, resource tree, StringFileInfo), renaming rule. Synthetic fixtures (Magnify.exe with
  a foreign version resource; IFEO/SilentProcessExit; 4616, Kernel-General 1/12/13, 6005/6006/6008,
  1074) pass `flowN6 validate` with ground truth.
- Real data (Windows 8.1, Windows 7): a replaced accessibility program is the only finding
  (over a hundred false positives with the simple rule); 4616 and Kernel-General 1 show system
  time changes incl. the changing process. Upper-case `USERS\` now matches all user descriptions.
