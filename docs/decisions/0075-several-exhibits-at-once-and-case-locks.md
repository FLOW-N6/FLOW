# ADR 0075: Several exhibits at once, locks of a case, appending the index in place

Status: accepted, implemented (2026-11-18) · extends: 0033 (case with several exhibits), 0034
(network mode, queue), 0065 (damaged exhibits)

## Context

"New case" in FLOW Process took one image per run. A search usually seizes several devices, so
the form had to be filled in once per device, and the case folder had to be chosen again each
time. Checking the code before adding a batch showed three problems that exist with single runs
too:

1. **Nothing coordinated the writers of a case.** `fall.json` is changed by the end of a run, the
   case node, the background index build of FLOW Explore, the case settings in FLOW, FLOW Identify
   and the CLI – partly in other processes (a run executes in a supervised child process,
   ADR 0065). Each read `fall.json`, added its exhibit and wrote the whole file back: two runs
   ending at the same time lost an exhibit.
2. **Two index builds at once destroyed each other.** Every build wrote to the same
   `fall.index.db.partial` and deleted it first. A build that started while another one ran
   (another run ending, the viewer's background build) removed the other's work; on Linux a
   half-written file could become the index, on Windows the second build failed.
3. **Every appended exhibit copied the whole index first.** Appending started with
   `std::fs::copy(fall.index.db, …partial)`: for the 51 GB index of a large case that is 51 GB
   per exhibit, before a single row of the new exhibit is copied.

A further, rarer case: a process that opened the case before another one added an exhibit built
the index from its stale `fall.json`; the index had more sources than its exhibits ("exhibit
removed") and was rebuilt *without* the newer exhibit.

Problems 1 and 2 were reproduced with tests (`concurrent_adds_keep_every_exhibit`,
`concurrent_builds_do_not_destroy_each_other` in `crates/flown6-view/tests/fall.rs`) against the
code before this ADR: the first lost A1, the second failed in the builds.

## Decision

### Locks of a case (lock files, operating-system locks)

All in the case folder, held via `std::fs::File::lock*` (released with the handle, also when the
process dies; works across processes and, on shares, across computers):

| File | Kind | Held by | Duration |
| --- | --- | --- | --- |
| `fall.lock` | exclusive | every change of `fall.json` (create, add/remove exhibit, supplement, case node, content index setting, reserving exhibits) | read – change – write |
| `fall.index.lock` | exclusive | every build of the case index, the content index completion | the build |
| `fall.readers.lock` | shared | FLOW Explore (for as long as the case is open), copying the index into a portable case, `flowN6 ai` | while the index is open |

- A change of `fall.json` reloads it under `fall.lock` first and checks identifiers against the
  state on disk. Nothing is lost when two runs end at the same time.
- A build that finds `fall.index.lock` taken says "Waiting for another update of the case
  index …" and waits; afterwards it usually finds the index up to date. Builds work on
  `fall.json` as it is on disk (reloaded under the lock), not on the state the caller opened.
- Nothing to do (index up to date): no lock is taken, so a write-protected case still opens.
- A case folder without write permission gets no lock file; nobody can write there either.

### Appending in place

When new exhibits are appended and nobody holds `fall.readers.lock` (tried without waiting, then
held until the end), the build writes into `fall.index.db` directly instead of copying it first.
The cost of appending is then that of the new exhibit, not of the whole case.

Safety without a journal (the build writes with `journal_mode = OFF` for speed):

- Before writing, the marker `fall.index.db.appending` is created (content: number of exhibits
  complete before). After the build the index is `fsync`ed, then the marker is removed.
- A marker without a running build (`fall.index.lock` free) means the append was interrupted:
  `index_plan` answers *Rebuild* ("an earlier update of the case index was interrupted"); the index
  is rebuilt from the exhibits' case files, which never change.
- While the marker exists and a build runs, the index is not read: `index_plan` answers *Append*
  without opening it, `immutable=1` is never used next to the marker, readers that do not wait get
  `IndexBusy` (FLOW Explore then shows the progress page instead of the previous index).
- If the in-place append fails (e.g. a damaged exhibit noticed while copying), the build falls
  back to a full rebuild into `.partial` (with the salvage of ADR 0065); the report says so.
- If a reader has the index open, the build appends to a copy as before (`fall.index.db.partial`,
  then rename, or `fall.index.next.db` on Windows). `FLOWN6_FALL_APPEND_COPY=1` forces the copy.

### Several exhibits at once (batch)

- **UI:** "New case" and "Add to case" have **Add another exhibit**. Every further exhibit has
  its own image with detection, encryption keys, keystore/keychain, ID and name; platforms are
  those detected for its image, otherwise those chosen under Options. The other options apply to
  all. A portable case is not offered with several exhibits (afterwards via "Hand over …").
- **API:** `POST /api/launcher/run-batch` (`fall`, `exhibits[]`, common options, `sequential`,
  default `true`). Everything a single run would refuse is checked for all exhibits first
  (images, duplicates, key files, keys, IDs, case folder inside an image folder); only then is the
  case created (new case) and are all exhibit folders reserved under `fall.lock`
  (`Fall::reserve_exhibits`: all or none). One normal Processing job per exhibit follows, with
  `fall.deferIndex = true` and `fall.batch = <id>`; each starts only after the previous one ended
  (`Waiting.after`, kept across restarts via `afterPrevious` in `queue.json`).
- **Index once:** a run with `deferIndex` adds its exhibit to `fall.json` but leaves the index.
  When the last run of a batch ends (done, failed or cancelled), the case index is built once.
  Another computer as case node (ADR 0034): it takes in the exhibits and builds the index itself.
- **Status / cancel:** `GET /api/launcher/batch/{id}` (runs with exhibit, phase, artefacts; the
  index), `POST /api/launcher/batch/{id}/cancel` (waiting runs drop out and release their folders,
  the running one stops; the exhibits already processed stay and are indexed). A run of a batch
  taken over after switching areas shows the whole batch.
- **Network mode:** `run-batch` needs the role Processor, is a submission (same engine and
  catalog), and its paths (`exhibits[].image`, `exhibits[].keyFiles[].path`, key files in
  `exhibits[].unlock[]`, `fall.dir`) must lie inside the node's shares. A batch runs on one node.

### Concurrent runs (2026-11-26)

Without network mode every submitted run started at once: a batch with `sequential: false` started
all its exhibits together, each with 90 % of the cores as workers and a result buffer sized to half
the free memory. Now every Processing run goes through the queue (ADR 0034), also locally:

- **Limit:** a node in network mode keeps its `processSlots`: a number, or automatic (`0`, the
  default of new nodes since 2026-11-26), which is the same automatic value as below. Otherwise
  the local limit applies:
  set by the user in FLOW's settings menu ("Concurrent runs", stored as `parallelRuns` in
  `<config>/processing.json`), otherwise `parallelRuns` of the organisation in `flown6-defaults.json`
  (ADR 0062; "Overwrite default settings" takes the user's value along and keeps other keys of
  the file), otherwise automatic. Values: `"auto"` or 1–64. `GET/POST
  /api/launcher/processing-settings` (local only, not for paired Orchestrators).
- **Automatic:** `min(cores / 4, available memory × 90 % / 4 GiB)`, at least 1, at most 8.
  Four workers per run is where a run's parallel phase still gains; about two thirds of a run is
  single-threaded (indexes, full text, derived structures), so several runs side by side use the
  machine better than one run with every core. 4 GiB is the budget for the measured peak of a run
  (3.2–3.4 GB, docs/performance.md). The memory is measured while none of the process's runs is
  going: a run grows its result buffer into free memory (`MemoryGauge`), so measuring during runs
  would throttle the queue by itself. At most 8: beyond that runs mostly compete for the same drives.
  Examples: 8 cores/16 GB → 2, 32 cores/46 GB → 8, 4 cores → 1.
- **Threads per run:** a run gets `default_threads() / runs active at its start` workers (at least
  4, and never more than its image's storage allows). A run that starts alone gets the whole
  machine; later ones get their share, so a full queue does not oversubscribe the cores several
  times. The first runs of a batch keep the larger count they started with (the engine decides
  its workers at the start); the overlap is temporary and only costs some context switches. The
  case file does not depend on the thread count.
- `queue.json` now also holds the locally waiting runs of FLOW, so they survive a restart.

### Index updates from FLOW's case list in the background (2026-11-26)

"Add exhibit", "Remove" and the index update of FLOW's case list (`/api/launcher/fall/add`,
`remove`, `index`) used to build the case index inside the HTTP request: up to half an hour for a
large case, without progress, and lost when the browser or a proxy gave up. Now the change of
`fall.json` happens in the request (errors such as a wrong schema come back at once), the index is
built in a background thread, and the answer carries a `job` with the fields of FLOW Explore's
background build (`mode`, `state`, `step`, `seconds`, `error`, `warnings`) plus `id`, `op` and,
when ready, the `report`. FLOW shows it under the case (`GET /api/launcher/fall/jobs/{id}`; the case
list carries the latest job per case as `indexJob`), errors included. One job per case and
process: a further change while it runs is folded into it (it builds once more). The lock files
above stay authoritative; the CLI (`flowN6 fall add|remove|index`) stays synchronous. Closing the
program while such a job runs asks for confirmation.

### Removing the content index without VACUUM (2026-11-26)

Switching the content index off ended with `VACUUM` of the case index: about the index's size as
temporary space (43 GB on the stress-test case) and readers blocked for the duration, only to
return the freed pages to the drive. The pages now stay free in the file and later appends reuse
them. `flowN6 fall index --compact` (`Fall::compact_index`, under `fall.index.lock` and
exclusive `fall.readers.lock`) gives the space back on request.

## Consequences

- Appending an exhibit costs time proportional to the exhibit, not to the case – also for single
  runs, not only batches.
- A crash while appending in place leads to a rebuild (hours for very large cases) instead of
  keeping the previous index; the evidence (case files of the exhibits) is never at risk.
- A batch is sequential by default: several large images in parallel on one machine compete for
  the same disks. `sequential: false` exists for the API; its runs still respect the limit of
  concurrent runs.
- Not done: distributing one batch over several nodes; a portable case directly after a batch.
