# 0048 – GPX, search terms from URLs, TeamViewer, hex numbers

Date: 2026-11-12 · Status: accepted · extends: 0043, 0044, 0047

## Context

After ShimCache, ShellBags (ADR 0044) and AD1 (ADR 0047), further generally useful gaps on
Windows systems remained:

- **TeamViewer**: incoming remote-control sessions in `Connections_incoming.txt` – FLOW did not
  read them.
- **Search terms**: Chrome's `keyword_search_terms` contains only searches from the
  address bar. Searches on a search engine's page, with another search engine or within
  a website were only present as a result URL in the
  history; FLOW did not show them as search terms.
- **GPX**: GPS exchange files (e.g. downloaded geocaching files `GC….gpx`) with coordinates –
  FLOW had no description for them.
- **Amcache sizes as hex text** (Windows 10 1607): `Size` is stored there as REG_SZ
  `"0x1c8b68"` instead of REG_QWORD, which produced conversion errors.

## Decision

Everything via the catalog or a small general conversion rule, without a new source kind:

- `windows/com.teamviewer.TeamViewer/incoming_connections` (`kind: text`): one row per session
  (partner ID and name, start, end, local account, type, GUID). The times are stored in the file as
  local time without zone (`DD-MM-YYYY HH:MM:SS`) and stay text.
- `windows/{com.google.Chrome, com.microsoft.edge, com.brave.Browser, org.mozilla.firefox}/url_searches`
  (`kind: sqlite` with `records` + `pattern`): result URLs (`/search?`, DuckDuckGo `/?`, YouTube
  `/results?`, Amazon `/s?`, Baidu `/s?`) with a parameter `q`, `p`, `query`, `text`, `wd`,
  `search_query` or `k`; the term is URL-decoded. Category `searches`. Extends the
  existing `keyword_searches` (address bar), does not replace them.
- `windows/com.topografix.GPX/{waypoints, track_points}` (`kind: xml`): waypoints with the
  geocaching extension (cache name, owner, type, container, difficulty/terrain, country/region,
  hint) or track points (coordinate, elevation, time); both with map and timeline view.
- **Integers from text** now accept `0x…` (hex) – generally in `convert::to_int`.
- **Seed generator** (`tools/seedgen/ios/seedlib.py::write_truth`): hand-written value checks
  (`origin` ≠ `seed`) are kept on regeneration; before, `run_all.py` would have replaced them with mere
  type checks.

## Consequences

- Remote access via TeamViewer, search terms from search engine pages and GPS data from GPX files
  appear in the usual categories (network, search terms, locations incl. map).
- The URL rule may occasionally capture website-internal searches that are not searches; the result URL
  is always shown alongside.
- Further platforms (macOS/Linux) for GPX and `url_searches` use the same template, not yet
  created.

## Checked

- All new descriptions pass `flowN6 validate` (synthetic fixtures: `GCQRV01.gpx`,
  search URL in the browser histories, Firefox seed extended by a search page); whole catalog green.
- On real Windows images: TeamViewer sessions, search terms, GPX files, Amcache hex sizes.
