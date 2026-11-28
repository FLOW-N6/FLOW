# 0062 – Default settings next to the program, English as default language

Date: 2026-11-14 · Status: accepted · extends: 0009 (webview folder per program), 0032 (portable case)

## Context

Language, colour mode, design and density apply to all programs and are stored in `settings.json` in the
configuration folder (`%APPDATA%\flown6`, `~/.config/flown6`, in portable mode `flown6-data/`
next to the program). Without the file, the language followed the browser or was German.

Wanted: English as the default language, and a default configuration of one's own that can be shipped
with FLOW, so that users without prior knowledge can start without configuring anything (e.g. German as language for
a whole agency).

## Decision

- **Three levels per value:** user (`settings.json` in the configuration folder) before default
  (`flown6-defaults.json`) before built-in. Only the language is built in: **English**; the
  browser language no longer counts.
- **Defaults file next to the program file**, same format as `settings.json`
  (`lang`, `theme`, `design`, `density`, `view`). Unknown values are silently dropped. Different
  location: `FLOWN6_DEFAULTS` or `ViewOptions::defaults_file`.
- **"Overwrite default settings"** in the settings menu of every program (after confirmation):
  the visible values, supplemented by the other effective ones, become the defaults file
  (`POST /api/launcher/settings/defaults`). The user's file stays as it is. Blocked for
  orchestrators (like all `/api/launcher/settings*`).
- **"Hand over …"** copies `flown6-defaults.json` along if it is next to FLOW Explore.

## Why not just one file next to the program

After an installation (Program Files folder) the program folder is not writable and is shared by
all users; user settings belong in the profile. Defaults next to the program,
on the other hand, are exactly what one passes on with the program: unpack the ZIP, the file is included.
Registry/group policies would only be possible on Windows and too
heavy for a portable program; a JSON file is enough and is platform-independent.

## Consequences

- If the program folder is read-only, "Overwrite default settings" reports this with the
  path; the file can then be placed by hand.
- Anyone who has already chosen something keeps their choice; new defaults only apply to the other
  values.
- Display time zone, agent search and other settings are not yet included.

## Addendum 2026-11-27: display time zone in the shared settings

- **Any IANA zone.** The display zone was UTC or `Europe/Zurich`, labelled with hard-coded
  CET/CEST (MEZ/MESZ). It is now any zone the browser's `Intl` knows, chosen in the settings
  menu (FLOW Explore rail, gear menu of FLOW and the other programs) from a searchable list:
  common European zones first, then the zone of this computer, then every zone of
  `Intl.supportedValuesOf("timeZone")`. The default stays UTC. An unknown name falls back to UTC
  (`format.ts::canonicalZone`; `Etc/UTC` and `Etc/GMT` read as UTC).
- **Shared like the other settings.** `zone` is a field of the shared settings
  (`/api/launcher/settings`, `settings.json`, and `flown6-defaults.json` through "Overwrite
  default settings"); the server checks only the form of the name (letters, digits, `_+-`, parts
  separated by `/`, at most 64 characters) and refuses anything else with 400. FLOW's case list,
  run lists and network dashboard show their times in the same zone, with `Intl` date formatting
  in the UI language ("today 14:05 UTC", "18 Nov 2026") instead of the computer's local time
  without a zone and a hard-coded `dd.mm.yyyy`.
- **Every time names its zone.** Time column headers and the table status line name the zone
  ("All times in Europe/Zurich"); each time carries the short name `Intl` gives in the UI
  language for that moment (CET/CEST, MEZ/MESZ, GMT-3, JST), cached per UTC day with a constant
  offset. Record details name the zone of their time sections; date filter inputs say in their
  tooltip which zone their days are read in. The case file stores UTC unchanged; hour/weekday
  filters already take the zone as `tz` (canonical data layer 4.2).
- **Reports stay in UTC.** PDF/DOCX reports, CSV exports and the activity log keep UTC (ISO with
  `Z`) and say so ("Times in UTC" in the report header); the report dialog states that the
  display zone does not apply when another zone is chosen. One zone per report avoids mixed
  zones in documents that leave the program.
