# 0091 – Logging and records: migration plan

Date: 2026-11-29 · Status: proposed, implemented on branch `logging` (2026-11-30) · implements: 0090 (logging and records) · relates to: 0004
(additional crates), 0014 (status files of runs), 0021 (creating disk images), 0062 (default
settings next to the program), 0065 (hardening against broken data)

## Context

ADR 0090 describes the target state. This ADR plans how to get there for every program: the five
desktop apps (FLOW, Acquire, Process, Explore, Identify; one Tauri crate, one binary per app), the
processing worker, `flowN6` (CLI, `view`, `node`, `mcp`, `contribute`), `flown6-hub`, the Node
agent (`agent/`) and the web frontend (`web/`).

State at the time of writing (survey 2026-11-29):

- **No logging crate.** No crate depends on `log` or `tracing`. Diagnostics are 136 `eprintln!` in
  library and desktop code (view 40, cli 72, desktop 8, ai 6, others ≤ 3). Release builds of the
  desktop apps use `windows_subsystem = "windows"`: their stderr, including "FLOW could not start",
  is lost.
- **Foreign error text everywhere.** ~500 `e.to_string()`, ~560 `{e}` interpolations, 90
  `#[error("…{0}")]` variants wrapping `io::Error`/`rusqlite::Error`, ~630 `.display()` of paths.
  This is fine for the local user (they own the case) but makes every error a leak once it is
  logged.
- **Panics** reach stderr (CLI hook, `flown6-cli/src/main.rs:114`), the UI (`catch_panic`
  middleware, `flown6-view/src/api/mod.rs:456`) and the error records (guard hook,
  `flown6-guard/src/lib.rs:612`) with their full message.
- **Crash journal** (`flown6-guard`): in `%TEMP%`, keys `job:<description>:<path>` (case class),
  no `fsync`.
- **Acquisition report** (`flown6-acquire/src/report.rs:701`): atomic writes, but no chain or
  seal; free-text `error`/`warnings`; companion `.errors.jsonl`.
- **Activity log** (`activity` table in `case.notes.db`): append-only triggers only; about 20
  direct `INSERT`s bypass `Notes::log`; several call sites ignore write errors; viewing contents is
  not recorded (only `case.open` in network browser mode).
- **Other records in the config folder:** run status files `runs/<id>.json` and `recent.json`
  (case paths, application state), `net/browser-audit.jsonl` (sign-ins, case opens, IPs).
- **Config folder** is resolved in `flown6_view::launcher::config_dir` → `flown6-keys`
  (`portable_dir()` / `system_config_dir()`); `flown6-acquire/src/util.rs:244` has its own copy.
- **Web frontend:** no `window.onerror`/`unhandledrejection` handler. **Agent:** stderr only,
  network guard in place.
- **CI** already runs full runs over fixtures on all three OSes (`test` job) and desktop
  `--self-test` runs (`desktop`, `release`): natural hooks for the canary test.

## Decision

Nine phases. Phases 1 and 2 are the foundation and come first; after them, phases 3–5 deliver a
usable diagnostic log, and phases 6–7 (records that are part of the evidence) can run in parallel
with phases 3–5. The diagnostic report (phase 8) needs 1–5. The canary test is built in phase 1 and
extended by every phase: no phase is done while its canary assertions fail.

### Phase 0 – Settle open points (before code)

1. **Application state.** `recent.json` and `runs/<id>.json` must hold case paths to work. Decide:
   they are *state*, not records; allowed in the config folder with case class, never read by the
   diagnostic report, and excluded from the canary scan with an explicit allow-list (not a
   wildcard).
2. **Node audit.** Sign-ins and refusals of network mode are not per case. Decide: a fifth record,
   *node audit log*, in the config folder, class `case`, hash-chained like the case audit log;
   case-related events (case opened over the network) go to the case's audit log as well.
3. **Viewing granularity** for the audit log: per opened record detail and per opened media file
   (not per list row). Configurable off per organisation (works council), default on; the setting
   itself is an audit event.
4. **Anchoring** of hash chains (ADR 0090, Open): at least the seal hash printed in the human-readable
   report and shown in the UI for the case file; signing optional.
5. **Dependency:** `tracing` (spans, subscriber) with own layers, recorded in ADR 0004. No
   `tracing-subscriber` formatters that print arbitrary fields.

### Phase 1 – Foundation: `flown6-log` and the canary harness

- New crate `flown6-log`:
  - **Event macro** `event!(code, level, field = Class(value), …)` on top of `tracing`. Fields
    must be wrapped in `Public`, `Technical` or `Case`; there is no wrapper for content. Codes are
    variants of one `EventCode` enum per crate, registered in a generated list
    (`docs/events.md`) with message and fields.
  - **Sinks** as `tracing` layers that accept only the classes they allow:
    diagnostic file (JSON lines, rotating, size cap, 30 days, `debug` time-limited), in-memory
    ring buffer, crash journal adapter. A sink drops — and counts — any field above its class;
    a non-zero drop count is a test failure.
  - **Run-local sequence numbers** (`FileNo`, `VolumeNo`) as `Technical` types; the mapping to
    real paths is written to the case only.
  - **Folders:** `<config_dir>/logs/` (portable: `flown6-data/logs/`, follows
    `FLOWN6_CONFIG_DIR`). Unwritable (read-only medium, forensic stick): ring buffer only, one
    event that says so. One shared resolver; remove the copy in `flown6-acquire/src/util.rs`.
  - **Panic hook** (one, shared): records source location and a panic code; the payload goes
    nowhere except the local stderr in debug builds.
- **Lint:** `clippy.toml` `disallowed-macros` for `println!`, `eprintln!`, `print!`, `eprint!`,
  `dbg!` in all library crates; temporary `#[allow]` per existing site, removed in phase 4. The
  CLI's own output module (`flown6-cli/src/out.rs`) stays allowed for user-facing stdout.
- **Canary harness:** fixtures with `CANARY-7f3a` in paths, file names, contents, and a small
  generated image with a canary volume label; a fault-injection switch (`FLOWN6_FAULT=…`, test
  builds only) that makes a chosen artifact fail, panic or exceed its budget. A `cargo test` in the
  `test` job (Linux, macOS, Windows) runs a full run with faults and scans the diagnostic log, the
  crash journal and the ring buffer for the marker.

### Phase 2 – Error model

Errors keep their `Display` for the local user (paths allowed). Each error type additionally
implements a **diagnostic projection**:

- `trait Diagnostic { fn code(&self) -> EventCode; fn diag(&self, f: &mut TechFields); }`, with a
  derive macro: the code comes from the variant name, `#[from] io::Error` contributes
  `io::ErrorKind`, `#[from] rusqlite::Error` the SQLite result code, nested errors their own
  projection. A field the macro cannot classify is a compile error until annotated.
- Sinks never call `Display` on an error, only the projection.
- Order (most diagnostics first): `flown6-guard`, `flown6-image`, `flown6-engine`, `flown6-case`,
  `flown6-acquire`, `flown6-view` (incl. `ApiError`), `flown6-ai`, `flown6-net`, `flown6-contrib`,
  `flown6-mail`, `flown6-export`, `flown6-catalog`, `flown6-query`, `flown6-keys`, `flown6-hub`.
  The CLI's `anyhow` chains get a projection via a wrapper at `main`.
- `ApiError` gets the projection's code in its JSON (`{error, code, event}`), so the frontend can
  report the code without the text.

### Phase 3 – Entry points of every program

| Program | Entry | Work |
|---|---|---|
| Desktop apps (5) | `flown6_desktop::run` (`desktop/src/lib.rs:844`) | init `flown6-log`, panic hook, native dialog (`rfd`) for startup failures instead of the lost `eprintln!` |
| Processing worker | `maybe_run_worker` (`flown6-view/src/isolate.rs:79`) | init with the parent's run id; relay events to the parent over the existing JSON channel (`{"t":"log"}`) instead of stderr text |
| Node mode | `flow --node`, `flowN6 node` | init; node audit log (phase 0.2) |
| CLI | `flown6-cli/src/main.rs` | init; replace the panic hook; user output unchanged, "Note:"/"Warning:" lines additionally as events |
| Hub | `flown6-hub/src/main.rs` | init; its own log folder under its config |
| Helpers | `flown6-pdfthumb`, `flown6-whisper`, `ffmpeg` | no logging; callers record exit code and duration as events |
| Agent (Node) | `agent/runner/run-step.ts` | small module writing JSON-lines events with the same codes and classes to a path passed by `flowN6 contribute`; no network involvement |
| Web frontend | `web/src` | `window.onerror` / `unhandledrejection` → local endpoint `POST /api/diag` with code, component and source location only; toasts unchanged |

### Phase 4 – Replace ad-hoc output

- The 136 `eprintln!` in library and desktop code become events: timings (`[sql]`, `[timing]`,
  `[whisper]`) become spans with durations at `debug`; notes and warnings become coded events.
- Children whose output is discarded (`Stdio::null` in `flow.rs:833`, `cli_session.rs:405`,
  `ai_api.rs:94`) record exit status as an event.
- Remove the temporary `#[allow]`s; from now on the lint holds without exceptions.

### Phase 5 – Crash journal and panics

- Journal keys become `job:<description>:<FileNo>`; the mapping is in the run's case records.
  Skip lists on restart use the same keys.
- `fsync` per start/end entry (one per job, not per read).
- Location: `<config_dir>/logs/journal/` (survives reboot for the diagnostic report on next
  start), owner-only permissions as today.
- Panic payloads no longer go into `errors.jsonl`, the API response or the journal: location and
  code only. The UI shows "internal error <code>" with a link to the diagnostic report.

### Phase 6 – Audit log (in parallel with 3–5)

- One write path: all ~20 direct `INSERT`s go through `Notes::log` (or its successor); write
  errors fail the action (no `let _ =`).
- **Hash chain:** columns `prev_hash`, `hash` in `activity`; schema migration of existing cases
  starts the chain with an event `audit.chain_start` that hashes all earlier rows once.
  `flowN6 audit verify <case>` checks the chain.
- **Viewing and exporting:** events for opened record details and media (phase 0.3) in Explore and
  the browser mode; all export formats (today only CSV, CLI export and verification export).
- Network mode: per-case events from `browser-audit.jsonl` move to the case's audit log; the rest
  becomes the node audit log.

### Phase 7 – Evidence record (in parallel with 3–5)

- The acquisition report is rendered from evidence events: one hash-chained event stream
  (`<base>.acquire.events.jsonl`) replaces `<base>.errors.jsonl`; `.acquire.json` and
  `.acquire.txt` are deterministic renderings of it, with the seal hash at the end.
- Interim saves (`running`, `verifying`) continue the same chain; resume (`.resume.json`) appends.
- Free-text `error`/`warnings` become coded events with classified fields.
- `flowN6 verify <image>` also checks the record's chain and seal; optional signature (phase 0.4).
- Report `version` bumped; readers accept the old format for existing images.
- Same for logical, RAM and volatile acquisition (`logical.rs`, `volatile_memory.rs`,
  `volatile.rs`).

### Phase 8 – Diagnostic report

- Detection: failed run, API 5xx, frontend error, or a crash journal from a previous session found
  at startup.
- Content (ADR 0090 §7) from ring buffer and journal; PII gate; shown in full.
- Actions: copy, save as file, open prefilled issue (`bug_report.yml` fields `what`, `version`,
  `program`, `os`; the report itself truncated to fit a URL of ~8 KB, the full report offered as a
  file to attach).
- In all five desktop apps ("Report a problem" in the help menu and after a crash) and as
  `flowN6 diagnose [--save <file>]`.
- Canary: the report generated after every faulted test run is scanned too.

### Phase 9 – Hardening the guarantees in CI

- Canary scan in the `desktop` job's `--self-test` runs and in the `release` job.
- Agent: canary test in `npm test`.
- Frontend: an e2e test that throws in a view and checks that only code and location arrive.
- `docs/events.md` generated and checked for drift in the `lint` job.

## Effort

Rough sizes, one developer:

| Phase | Size |
|---|---|
| 0 Decisions | small |
| 1 Foundation, lint, canary harness | medium |
| 2 Error model (15 crates, ~90 wrapping variants) | large; per crate small–medium, can be split |
| 3 Entry points (8 programs) | medium |
| 4 Replace output (136 sites) | medium |
| 5 Crash journal and panics | small–medium |
| 6 Audit log | medium–large (schema migration, viewing events) |
| 7 Evidence record | medium–large (format, compatibility, four acquisition kinds) |
| 8 Diagnostic report | medium |
| 9 CI hardening | small |

## Rejected

- **Scrubbing error messages** instead of a projection: would remove paths from what the local
  user sees, where they are needed, and still miss foreign text. The projection keeps `Display`
  for the user and gives the sinks a separate, classified view.
- **Big-bang migration:** too large to review; the lint with temporary `#[allow]`s and the canary
  test make a crate-by-crate migration safe.
- **`tracing-subscriber` formatters as sinks:** they print any field; the class check must be in
  our own layer.

## Consequences

- Every phase lands behind the canary test; a leak found later is a test gap, fixed with a new
  canary position.
- New code cannot print diagnostics or log unclassified fields (lint, derive, sinks).
- Existing cases get an audit chain that starts at migration; earlier entries are covered once by
  the start hash, not individually.
- Existing images keep their old acquisition report; only new acquisitions get the sealed record.

## Open

- Whether `run.json` and `errors.jsonl` in the case folder become renderings of the audit/event
  stream as well, or stay separate case records.
- Exact size caps and rotation of the diagnostic log; behaviour on full disks.
- How the hub (behind a reverse proxy) exposes its diagnostic report to its operator.

## Addendum 2026-11-29 – deviations found during implementation

- **No `tracing`.** `flown6-log` is its own small core. In `tracing` field values are untyped, so
  a class could only be a naming convention; with own types the class is checked by the compiler
  (`tech()` does not accept a runtime `String`). Spans are thread-local and handed to other threads
  explicitly (`current_spans` / `enter_spans`). Phase 0.5 and ADR 0004 need no new dependency.
- **Dropping is routing, not an error.** One event goes to several sinks; a case field that a
  diagnostic sink drops is the intended behaviour, so there is no drop counter. Leaks are found
  by the canary test.
- **Lint as a script.** `clippy.toml` applies to every target of a package, including tests,
  examples and `build.rs`, which print legitimately. `tools/check_diagnostic_output.py` checks
  `src` of library and desktop code outside `#[cfg(test)]`, with an allow-list that only shrinks
  (CI `lint` job).
- **Projection without a derive macro.** Each crate implements `Diagnostic` in `src/diag.rs` with
  an exhaustive `match` (no wildcard), so a new variant must be classified to compile; no
  proc-macro crate. Where an error becomes text for the user (`map_err(|e| …)`), `report_any!(e)`
  records the projection if the type has one (resolved at compile time).
- **`ApiError` keeps its shape** (built at hundreds of sites). SQLite and case errors record their
  projection when they are converted; every server error is recorded as `view.api_error`.
- **Fault injection** reuses `FLOWN6_GUARD_TEST_FAULT` (`panic`, `abort`, `hang`, `oom`).
- **Event list:** `tools/gen_events.py` generates `docs/events.md` from the `codes!` blocks and the
  agent's `CODES`; `--check` in the CI `lint` job.

## Addendum 2026-11-30 – implementation of phases 3 to 9

- **Worker and agent write their own log** in the same folder instead of relaying events to the
  parent: simpler, and a crashed worker's events survive it. Program names: `flow-worker`,
  `flow-agent` (`FLOWN6_AGENT_LOG`, set by `flowN6 contribute`).
- **Operator output stays.** Text meant for the person at a terminal (server address, pairing codes,
  interactive questions, `flowN6 view --json`) goes through `flown6_log::say`; it is not diagnostics.
  Developer timings behind `FLOWN6_TIMING` stay terminal-only, because the SQL trace and the whisper
  debug line carry case contents.
- **Crash journal stays where it is.** The guard's journal keys keep the file path: the restart must
  skip exactly the file that crashed, and a numbering that changes between attempts would skip the
  wrong one. The journal is operational state of one run (owner-only, in the temp folder, deleted
  afterwards), not a log. What the diagnostic report needs comes from events instead: `log.panic`
  (location only), `guard.crash` and `guard.skipped` (attempt, activity kind, description id; never
  the file). A panic's message no longer reaches `errors.jsonl`, the API or a log.
- **Seals instead of a hash column.** Bulk writes of the activity log (`INSERT … SELECT` over millions
  of records) cannot chain row by row without losing their speed. `activity_seal` holds seals over
  ranges (`SHA-256(previous seal, entries)`), written after every `log` and when the sidecar closes;
  the first seal of an existing log covers it from its first entry. Same evidence, no migration of
  the entries.
- **Viewing is recorded best effort.** A read-only case (DVD, write-protected share) stays viewable; a
  failed entry is an event. Actions that change the case or export from it fail when their entry
  cannot be written; a sign-in at the browser access is refused when the node audit log cannot be
  written.
- **Acquisition reports are sealed, not re-rendered.** FLOW Acquire, `flowN6 image verify` and
  re-verification read the existing formats. Each report (disk, logical, RAM, live) gets a `seal`:
  SHA-256 over the report, its error log and its hash lists, chained over the saves of one
  acquisition. `flowN6 audit acquisition` checks it.
- **Diagnostic report on request.** It is offered in *About FLOW → Report a problem* and by
  `flowN6 diagnose`; an internal error tells the user that details are in it. No automatic dialog
  after a crash yet.
- **Build size.** Local test builds need `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and
  `CARGO_PROFILE_TEST_DEBUG=line-tables-only` as in CI; with full debug information the test binaries
  of the workspace take about 185 GB.

### Still open

- Anchoring the hash chains outside the machine (signature, trusted time stamps): the seal hashes are
  printed for noting down, nothing more.
- Free-text warnings of acquisition reports have no codes yet; the report's `error` has the code of
  its error in the diagnostic log only.
- Showing the diagnostic report automatically after a crash of the previous session.
