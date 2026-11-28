# 0009 – Three programs instead of one start page

Date: 2026-10-30 · Status: accepted

## Context

Until now `flown6-desktop` combined everything: a start page offered Processing, Analysis and Open case
(ADR 0006, 0007). As a result even a pure review workstation could start a run or the agent,
a running Processing blocked the window for a case, and one crash hit everything.

## Decision

- **Three programs:** `FLOW-Process`, `FLOW Identify` (the agentic artifact search, formerly
  "Analysis"; file `FLOW-Identify.exe`) and `FLOW Explore` (the Viewer). Cargo: `flow-process`,
  `flow-identify`, `flow-explore` in the crate `desktop/`. The start page with the tiles is dropped; each program
  has only its own entry page. Internal identifiers stay functional: Cargo features `viewer`,
  `processing`, `analyse`, `App::Viewer`/`App::Analyse`, routes `/api/launcher/analyse`,
  CLI command `flowN6 view`. The detail panel in the case is still called "Viewer".
- **Separated at compile time, not just hidden:** `flown6-view` has the features `viewer`,
  `processing` and `analyse`. Each program is built with exactly one; two at once are a
  compile error. So the Viewer contains neither the run nor launching the CLI, and Processing and
  Analysis contain no access to an opened case. The CLI has all features and chooses at
  runtime (`flowN6 view --app processing|agent`, default: FLOW Explore), for machines without a desktop build.
  The frontend is the same in all programs; `/api/launcher/status` names the program.
- **Handover:** "Open in FLOW Explore" in Processing starts that program alongside as a separate process
  (`/api/launcher/open-viewer`: `FLOW Explore`, otherwise `flowN6 view`).
- **One webview folder per program:** `<data>/webview/<program>`. In the same folder the
  programs share one WebView2 browser process. The self-test on Windows showed: if one program starts
  while another is closing, its window can stay blank; a crash of the browser process
  would also hit all of them. Separate folders cost some RAM and fix both.
- **Language and theme** are therefore stored in `settings.json` in the configuration folder
  (`/api/launcher/settings`) and take effect at the next start of the other programs, not live.
  "Recently opened" stays in `recent.json` as before.

## Trade-offs

| | Three programs with features (chosen) | Three small launchers for one exe | One exe with start page |
|---|---|---|---|
| Viewer cannot start a run/agent | yes, code is absent | no | no |
| Windows and crashes separated | yes | yes | no |
| Size (exe per program) | 13.8–17.5 MB | small + 18 MB | 18 MB |
| Build | three passes | launchers + one | one |

## Consequences

- The ZIP grows by about 13 MB to 68.8 MB (unpacked +30 MB).
- `flown6-engine` remains a dependency of the Viewer (`raw::raw_source` for the source panel); run and
  media copy are not linked because they are not called.
- `cargo build` in `desktop/` without `--features` builds only the library; `desktop/build.sh` and CI
  build each program separately.
- A case that is open in the Viewer can no longer be detected before the run (different process).
  On Windows the replacement fails with a file error and the case stays unchanged (checked).
  On Linux/macOS the file is replaced; the open Viewer keeps reading the old one until it is closed.
- `flowN6 view` without a case file now only shows the case selection; the form for creating one is
  available with `--app processing`.
- Extends ADR 0006 and 0007. Their statements about the "start page" and `flown6-desktop` are thereby obsolete;
  no network code in the programs, no port and the literal `yes` still apply unchanged.
