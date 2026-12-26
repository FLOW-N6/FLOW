# 0060 – New artifacts: local catalog, supplement source, verification before sharing

Date: 2026-11-14 · Status: accepted · extends: 0007 (analysis in the app), 0024 (verification on
the device), 0033 (case with exhibits)

## Context

FLOW Identify (`flowN6 contribute`, "Analysis" on the start page) finds files not covered by any
description file, writes a new catalog file, checks it against a synthetic fixture and then offers
a pull request. Three things were missing:

- The new file only took effect once the PR was merged and a new release was installed. In the case
  in which it was created, the data was still missing.
- Nobody checked whether it reads the **real** data correctly. The ground truth came from questions
  to the user, who in a real case was not at the device.
- It did not work without follow-up questions; a fully automatic run (script, lab pipeline) was
  impossible.

## Decision

### Flow

```text
Case (existing, open or not) ─► Agent: catalog file + fixture, validate
   ─► local catalog (status "local, not verified")
   ─► supplement source: run --only <new ids> against the exhibit's image, attached to the case
   ─► verification on the device (ADR 0024), only for the new descriptions
        ok                → ground truth from the verification, validate, "Share on GitHub" recommended
        deviation         → "New analysis round" (deviations as context) or "Cancel"
        not possible      → sharing possible, not recommended; catalog file stays local
```

### Target case

- `flowN6 contribute --case <case-folder | fall.json | case.db>`. The case does **not** have to be
  open in the Viewer; any existing case works. The image comes from the case (exhibit or
  `run.json`); `--image` is then not needed. `--exhibit <id>` selects one if there are several
  exhibits.
- In the UI: field "Case (optional)" in the analysis form. The currently open case is preselected;
  any other can be chosen.
- Without `--case` everything stays as before (ground truth questions, PR); there is then no
  supplement source and no verification.
- **A single case file becomes a case.** Supplement sources are attached to the case index
  (ADR 0033). If the target case is a single `case.db`, FLOW creates the case folder `<name>.fall/`
  next to it, with the existing case file as exhibit `A1` (it is neither moved nor modified; tags and
  comments go into the case's sidecar as with "Add to case"). From then on one opens the case.

### Staging in the case

- Working folder of an analysis: `<case>/contrib/<round>/<package>/` (instead of in the
  configuration folder). As before it contains `descriptions/`, `fixtures/`, `truth/`, `private/`
  and `transcript.jsonl` and is itself a catalog root. It belongs to the case because `private/` can
  contain real values from the case (ground truth from the verification) – it never goes into the
  repo, never into a PR.
- `<case>/contrib/<round>/round.json` (`flown6-contrib-round/1`): exhibit, supplement source,
  packages with description ID, version and `sha256`, status per package (`pending`, `verified`,
  `deviation`, `not_possible`, `rejected`, `shared`), timestamps.

### Local catalog

- After a passed `validate` (in auto mode without the `ground_truth` check, see below),
  `contribute` registers the staging folder in `<config>/catalog-local.json` (list of catalog roots
  with status). Processing (CLI `run`, UI) loads the catalog plus these roots;
  `--no-local-catalog` switches this off.
- **Format files count too (addendum, December 2026):** if a local description refers to `.ksy` files,
  their hash is registered with it (`+ksy:…` appended to its `sha256`); a format file changed since
  then is reported like a changed description. An older FLOW refuses such an entry.
- **Official wins:** If an ID already exists in the catalog, the local one is dropped (note in the
  report).
- **Labelling:** The case file records local descriptions in `meta.local_descriptions`
  (`[{id, version, sha256, status}]`). The Viewer shows "local description" and the status on their
  records. The records themselves are ordinary records of the canonical data layer; their origin is,
  as always, given via `description_id`/`sha256` in `descriptions`.
- On "Cancel" the entry is removed; with `rejected` the staging folder stays in the case for
  traceability.

### Supplement source

- `flowN6 run --only <new ids>` with the local catalog against the exhibit's image, target
  `<case>/asservate/<exhibit>-E<round>/case.db`. Only the records and source files of the new
  descriptions are produced, not the whole file inventory.
- Added like an exhibit, with `supplement: {of, round}` in the manifest; the case index attaches it.
  The existing case file stays unchanged (ADR 0024).
- "Cancel" or a new round detaches the supplement source (`fall.exhibit.remove`, reason in the log).
  Its case file stays in the folder.

### Verification as a prerequisite for sharing

- The same UI and the same checks as "Verify results" (ADR 0024). Differences:
  - The source is the supplement source; the sample comes only from its descriptions.
  - The limit of 5 descriptions is dropped (16 checks remain the upper bound, at least three per
    description if there are that many records); `apps_complete` is dropped.
  - The session carries `purpose: "contribute"` and the round.
- **Start:** If a round has status `pending`, the verification starts **by itself** when the case
  is opened in the Viewer (dialog; "Later" postpones it, the button in the bar remains). In the UI,
  the analysis then opens the case directly.
- **Result per package:**
  - **verified:** no deviation, at least three `ok` (with fewer records: all `ok`). The confirmed
    records become ground truth (`origin: "device"`) in `private/truth.jsonl`;
    `flowN6 contribute --finish` re-synthesises the fixture, rewrites the ground truth onto it and
    validates. Passed → catalog file `status: tested`, "Share on GitHub" is recommended
    (`flowN6 pr`, still with a literal `yes`; offline: export the PR package).
  - **deviation:** "New analysis round" starts `contribute --resume` with the deviations (kind and
    affected field, no values) as context for the repair step; "Cancel" discards. New rounds count
    against the same limit of three attempts.
  - **not possible:** the catalog file stays local; sharing is possible but not recommended, and
    the PR text says "not verified on the device" (status `draft`, not merged).
- Submission to the hub (ADR 0024) works as usual; if the PR is merged unchanged, the verification
  counts as the first evidence via `description_sha256`.

### CLI: fully automatic

- `flowN6 contribute --case … --auto`: no follow-up questions, no dialog. The agent takes all
  proposals of the selection (at most three packages), one staging folder per package; ground truth
  only arises during verification, so `validate` here applies without the `ground_truth` check.
- Result: local catalog, supplement source, `round.json` with status `pending`. No PR. Exit code 0
  if at least one package got that far; JSON summary with `--json`.
- The verification starts as soon as someone opens the case in the Viewer. After that it continues
  as in the UI.

## Trade-offs

| | chosen | rejected |
|---|---|---|
| new data in the case | supplement source via the case index | write into the case file (violates immutability, ADR 0024) |
| ground truth in a real case | from the verification on the device | questions to the analyst (was not at the device) |
| CLI test case | staging with synthetic fixture; real values only in `private/` in the case | real files next to the catalog file (violates R2) |
| staging location | in the case | configuration folder (real values would be outside the case) |

## Consequences

- A previously single case file becomes a case folder next to it on the first analysis.
- Local descriptions change the run's catalog hash; `run.json` lists them.
- Without a device there is no recommendation to share; this is intended.

## Addendum (2026-11-14)

- **Sharing directly in the Viewer.** The Viewer itself starts
  `flowN6 pr --ui json --staging <case>/contrib/<n>` as a session with a dialog
  (`POST /api/contrib/rounds/{n}/share`, events, questions and cancellation under
  `/api/contrib/session/{id}`), like "verification sync" in ADR 0024. Without network code in the
  Viewer: whatever goes onto the network is done by the CLI, and the user types the literal `yes` in
  the dialog. A pull request only with status `verified`; otherwise only as an issue (draft). After
  the PR, the round and the local entry are set to `shared`. The session logic (`cli_session`) is
  shared by the Viewer and FLOW Identify.
- **New analysis round stays in FLOW Identify.** It needs model, provider and API key; the form for
  that does not belong in the Viewer. The Viewer passes case and round (`#case=…&previous=<n>`).
- **`.ksy` of local descriptions.** Relative paths are resolved from the description's root (folder
  above `descriptions/`, `Loaded::root`), not from the official catalog: in the run, in the catalog
  hash and in the Viewer's source panel (root from this computer's local catalog).
- **The search knows the local catalog.** `run_report` includes local descriptions with status
  `pending`, `verified` or `shared` in the run; their files are no longer a gap, and the report
  lists them (`local_descriptions`). With `deviation` or `not_possible` they stay out: that is
  exactly what a new round is for. `flowN6 mcp --config-dir` passes this on to the agent's tools.
- **Label "local".** The case index takes over `meta.local_descriptions` per exhibit
  (`sources[].localDescriptions`); Viewer (source list, record) and report label records from local
  descriptions.
- **Portable case (ADR 0032).** Supplement sources go along as normal exhibits; `contrib/` (with
  `private/`: values confirmed on the device, details of the checking person) does not. A portable
  case displays, but does not verify or share.
- **Orchestrator (ADR 0034).** Local descriptions apply only on the computer that has them; jobs in
  network mode note this in the log. Distributing verified descriptions to nodes is a separate
  decision.

## Addendum (2026-11-26): what normal processing loads, hash check

Follow-up (evidence integrity). Before, Processing and `flowN6 run` loaded every entry of
`catalog-local.json`, including `pending`, `deviation` and `not_possible`, and loaded the file by
ID without comparing it to the registered hash.

- **Status filter** (`LocalCatalog::active`, `status::loadable`): normal processing loads
  `verified` and `shared` descriptions. `pending` only on explicit request — `flowN6 run
  --local-pending` (`FLOWN6_LOCAL_PENDING`), checkbox **Also use local description files not yet
  verified** in FLOW Process (`localPending` in the run request). `deviation` and `not_possible`
  are never loaded. Those held back are named in the run log. FLOW Identify's own search
  (`run_report`, `--case` rounds) keeps including `pending` (it must know what it already wrote).
- **Hash check** (`with_local`): the file's SHA-256 must equal `Entry.sha256`. A changed file is
  refused (`Merged::refused`) and named as a warning in the run log (CLI stderr, FLOW job log, and
  `localDescriptions.refused` in the job summary). An entry without a hash (only hand-written
  ones; registration always records it) is loaded and named as unchecked.
- **Rewrites keep the hash in step:** every code path that rewrites a registered description
  re-registers it with the new hash — accepting the round (`contribute --case`, step 6) and
  applying a verification (`round apply`: `staged()` again, then `register_local`). Status changes
  (`deviation`, `not_possible`, `shared`) do not touch the hash. Test:
  `registered_hash_follows_rewrites_and_refuses_later_edits` (flown6-contrib `case_mode`).
- **`meta.local_descriptions`** now carries `status` as registered when the run loaded it
  (`[{id, version, sha256, status}]`), as this ADR specified.

## Addendum 2026-12-26: a failed new round keeps the previous one

- A new analysis round replaces the previous one only once it is `pending`: check passed, supplement
  source attached, case index updated. If the check fails, the supplement source is not possible or
  the user cancels, the previous round keeps its status, supplement source and local catalog entry.
- The order makes this hold after a crash as well: supplement source, status `pending`, local catalog
  entry (one per description ID, so it points to the previous round until then), and only then the
  previous round is discarded. A failed round does not stay attached to the case.
- The next analysis in the case finishes what an interruption left half done: it detaches the
  supplement source of a round that was never recorded as `pending`, or completes the replacement. A
  round another process is working on holds `round.lock` and is left alone.
