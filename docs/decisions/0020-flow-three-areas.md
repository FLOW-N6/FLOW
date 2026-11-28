# 0020 – FLOW: three areas, Processing and FLOW Identify embedded

*Extended by ADR 0021: fourth area "Create disk image" before the other three.*

Date: 2026-11-08 · Status: accepted · changes: 0014 (FLOW only starts the programs)

## Context

FLOW (ADR 0014) was a dashboard with a case list, running and finished runs, programs,
versions and folders, and started Processing and FLOW Identify as separate windows. Much of this was
duplicated (FLOW Explore case selection, Processing progress) and made getting started difficult.

## Decision

- FLOW shows only three areas over the full window height: **New case** (Processing),
  **Open case** (FLOW Explore), **Find new artefacts** (FLOW Identify). On hover, details appear
  (current run, recently opened cases, recent searches) that can be clicked directly.
- A click expands one area; the others become narrow, expandable strips (like the
  viewer panel in FLOW Explore). A running run shows its progress on the strip.
- **Processing and FLOW Identify run inside FLOW** (same UI, same routes). The
  Cargo feature `flow` pulls in `processing` and `analyse`. Only **FLOW Explore** starts a separate
  window per case (`/api/launcher/open-viewer`, a case at most once).
- Processing and FLOW Identify additionally remain standalone programs (ADR 0009).
- Logo and settings (design, language, version) sit small at the top right; no sidebar.

## Consequences

- The FLOW endpoints for case list, runs and programs remain (hover details, case list); "Remove
  from list", "Show in file manager" and the clean-up of runs are no longer reachable in the UI,
  only via the API.
- FLOW.exe contains the code of Processing and FLOW Identify and grows accordingly.
