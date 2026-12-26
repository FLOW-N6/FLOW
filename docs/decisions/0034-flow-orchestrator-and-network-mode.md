# 0034 – FLOW Orchestrator, dashboard and network mode

Date: 2026-11-11 · Status: accepted, implemented · extends: 0014/0020 (FLOW), 0008 (parallel
processing), 0033 (case with several exhibits) · restricts: rule 2 of the implementation guide,
0006 (no network code in the desktop app)

## Context

FLOW (ADR 0014, 0020) is the overview from which Imager, Processing, Agent and Viewer are started.
Everything runs on one machine: the server binds only to `127.0.0.1` and only accepts
`Host: 127.0.0.1|localhost` (`launcher.rs`). Runs live only in the process's memory (`Jobs` in
`processing.rs`) and are gone after a restart.

In labs, imaging stations are often located elsewhere than the machines for analysis, and a case
has several exhibits (ADR 0033) that could be processed in parallel. Requirements
(2026-11-11):

- FLOW will be called **FLOW Orchestrator** from now on.
- The standard setup stays unchanged: everything local on one machine.
- Optionally, several Imager, Processing, Agent and Case nodes can be connected in the LAN.
- Next to the "Apps" view there is a **dashboard** with running jobs and overviews.
- Everything network-related sits under the setting **"Network mode"**. Only two things change in
  the existing user interface: a settings button and the Apps/Dashboard switch.

Answers to the open design questions:

| Question | Answer |
|---|---|
| Data between nodes | shared storage, configured when enabling network mode |
| Operating the Imager | on site **and** remotely from the Orchestrator |
| Network | the same LAN; no internet is the normal case |
| Several Orchestrators | share nodes, queue with priorities |
| Who sets priorities | every Orchestrator |
| Load distribution | one job per exhibit |
| Packaging | the same exe |
| Agent, Viewer | Agent also on nodes; for the viewer there are case nodes |
| Name | visible only; the exe stays `FLOW.exe` |
| Permanent failure of a node | resolved by a human; FLOW takes over nothing automatically |

## Decision

### Name

Visible name **FLOW Orchestrator**. Exe, feature, module and `--app flow` stay (as with the earlier
renamings).

**Superseded 2026-11-17:** the visible name is plain **FLOW** again. "Orchestrator"
below remains the name of the network *role* (the computer that pairs nodes and submits jobs).

### User interface

Exactly two new elements are added to FLOW's header:

- **Settings** (gear): language, appearance and, new, the section **Network mode**.
- **Apps / Dashboard switch.** The choice is stored in `settings.json`. Default is "Apps".

Everything else stays as it is. With network mode off, no view shows nodes, shares or network terms.

### Dashboard

The dashboard also works without network mode (then with the local machine as the only node):

- **Running jobs:** kind, case/exhibit, node, progress, throughput, remaining time, cancel.
- **Queue:** waiting jobs per node in order, priority changeable.
- **Recently finished:** successful, failed, cancelled; link to log and run report.
- **Nodes:** roles, reachable yes/no, version matching yes/no, CPU, RAM, free space on the shares.
- **Cases:** exhibits per case with status (imaging, processing, in the case index).

### Persistent jobs

Implemented with what already exists, instead of a new `jobs.db`:

- **Runs:** the status files `<config>/runs/<id>.json` (ADR 0014). Processing, Imager and FLOW Identify
  already write them; a run that was running when the process ended is marked `interrupted` there
  and is not restarted.
- **Waiting processing jobs:** `<config>/queue.json` (`flown6-queue/1`), with priority, submitter and
  time. After a restart they are queued again.
- States of a job: `queued`, `running`, `done`, `failed`, `cancelled`, `interrupted`.
- **Keys and passwords** (BitLocker, LUKS) are never stored in a file. A waiting job that needed keys
  is set to `interrupted` after a restart and must be resubmitted.

### Network mode

With network mode off, everything binds only to `127.0.0.1` as today. Network code is then not
executed.

**Node mode of the same exe.** `FLOW.exe --node` or `flowN6 node` starts a node without a window.
For starting with the system, `flowN6 node autostart` registers a scheduled task at system start on
Windows (account SYSTEM, highest privileges) and outputs a systemd unit on Linux. There is no real
Windows service (Service Control Manager); the scheduled task needs no additional code and no
additional dependency. A FLOW with a window can be a node at the same time ("Share this machine as a
node"). This is needed for the Imager operated on site. Roles per node, freely combinable:

| Role | Executes |
|---|---|
| Imager | `image` jobs; the node's drives are visible from the Orchestrator |
| Processor | `process` jobs: one exhibit → `asservate/<id>/case.db` |
| Agent | `agent` jobs (artifact search, ADR 0007); model endpoint in the LAN |
| Case | manages cases: builds `fall.index.db`, writes `fall.notes.db`, provides the viewer API |

**Shared storage.** Set up when enabling:

- A **share** has a logical name (e.g. `cases`). Each node enters its own path for it
  (`\\nas\cases`, `Z:\`, `/mnt/cases`).
- Jobs name paths as `share:<name>/<relative path>`. Only the executing node translates them into a
  local path.
- Images and case folders must be on a share for jobs on other nodes. A local path allows only local
  jobs, and the user interface says so.
- On connecting, a node checks whether it can read and write every registered share. Otherwise it
  accepts no jobs for that share.
- Only control data, status and queries go over the connection between nodes, never images.

**Connection and pairing.**

- Nodes are entered manually with address and port (default 7346). There is no automatic discovery,
  and no internet is needed.
- Every machine generates its own certificate (ECDSA P-256, `<config>/net/identity.json`, readable
  only by the owner). It is recognised by its SHA-256 fingerprint.
- The node shows a **pairing code** (12 characters, 60 bits). Procedure:
  1. The Orchestrator fetches a nonce from the node.
  2. It proves with an HMAC over the code, both fingerprints and both nonces that it knows the code.
  3. Then the node proves the same.

  Someone in the middle sees different fingerprints than the two ends. They would have to know the
  code during the handshake. The code is consumed by a successful pairing; wrong attempts are throttled
  (see addendum 2026-11-17). Instead of a
  PAKE the HMAC is sufficient: it needs no further dependency, and the code is used only once.
- After that only mutual TLS with pinned fingerprints applies.
- A node only accepts requests from paired Orchestrators. An Orchestrator can be removed again at
  the node.
- **Blocked for Orchestrators** are window functions and administration of the node:
  - Starting programs, file manager, "Open in FLOW Explore" on the node.
  - Settings and network mode of the node.
  - Requesting administrator privileges (UAC).
  - Clearing the list of runs, adding cases to the list.

  An Imager node that is to read drives therefore runs with the required privileges (autostart as
  SYSTEM).
- **Version check** on connecting: engine version and catalog hash must match exactly. Otherwise
  the node is listed as "incompatible" and gets no jobs, because results must be reproducible.

**Queue and priorities.**

- Each node keeps its own queue (`queue.json`). So there is no central server that can fail.
- The queue applies to processing. Image creation and FLOW Identify start immediately: both depend on a
  human (attached storage medium, the agent's questions).
- Orchestrators submit jobs with a priority: `low`, `normal`, `high`, `urgent`.
- Order: priority first; within a priority the submitters (Orchestrator and user, locally the user) take
  turns (round robin), each submitter's own jobs in submission order, so the exhibits of a batch stay in
  sequence. Jobs a submitter already has running count as turns taken. Before (2026-11-26) the order
  within a priority was the submission time alone: one person's batch of 77 exhibits blocked everyone
  else at the same priority for days. `position` in the queue and the node status follow this order.
- The node status (`/api/net/status`, polled by every dashboard) carries at most 200 waiting jobs
  (in start order, each with the last 20 priority changes) plus `queueWaiting`, the number of all
  waiting ones; the dashboard shows the rest as "+ n more" and counts with `queueWaiting`.
- **Every** paired Orchestrator may change the priority of every waiting job and cancel every job.
  Every change is recorded in the job with Orchestrator and user.
- Running jobs are not preempted.
- The number of slots is configurable per node: a number (1–16) or automatic. Automatic
  (`processSlots: 0` in `net.json`, the default of new nodes since 2026-11-26) is the automatic
  limit of concurrent runs of ADR 0075: `min(cores / 4, available memory × 90 % / 4 GiB)`, 1–8,
  measured while none of the node's runs is going. Each run gets its share of the cores. Before,
  a node worked on one job at a time by default (a run then used about 90 % of the machine,
  ADR 0008), which left most of a large machine idle. Existing `net.json` files keep their stored
  number (also the old default 1) until it is changed; the settings dialog offers
  "Automatic (n)", `flowN6 node --slots auto`. The node status (`slots`) carries the number that
  applies now and `slotsAuto`. Without network mode (or when this machine is not a node) the
  local limit of concurrent runs applies (ADR 0075, "Concurrent runs").
- **Assignment:** the header of each area has "Run on". The selection marks as "recommended" the
  reachable, compatible node with the matching role and the shortest queue. The choice is manual,
  because files are then picked in that machine's file system.
- **Implementation:** the Orchestrator forwards an area's requests unchanged to the node
  (`/api/net/n/<node>/…`). Processing, Imager and FLOW Identify thus run with the same user interface on
  another machine. "Open in FLOW Explore" translates the node's path via the share into a path on this
  machine.

**Failures.**

- Jobs continue on the node even if the Orchestrator is closed or the network drops briefly.
- The Orchestrator fetches the state on the next connection.
- The dashboard shows the jobs of all paired nodes, including those of other Orchestrators.

**Imager.**

- **On site:** as today in FLOW; the job appears in the Orchestrators' dashboards.
- **Remote:** the Orchestrator sees the node's drives, chooses source, format and target (a share)
  and starts.
- The person on site is responsible for the write blocker and for attaching the medium.

**Agent.** Agent jobs run on Agent nodes. The agent's network permission (model endpoint only or
more) is set per node. Without internet a model endpoint in the LAN is required.

**Case nodes and viewer.**

- A case on a share has at most **one** case node. It is recorded in `fall.json` as the additional
  field `caseNode` (`id`, `name`, `sinceMs`). The format stays `flown6-fall/1`, the field is
  optional. Without the field the previous rule applies: whoever works on the case writes.
- **Assigning:**
  - when creating a new case in processing (selection "Case node"), or
  - later in the case list with "Case node …".
- **Takeover:** if another node already manages the case, a takeover is only possible explicitly
  (`force`, note in the dialog). Whether the old node has failed permanently and will certainly no
  longer write is decided by a human. The takeover is recorded in the case's activity.
- Only the case node writes `fall.json`, `fall.index.db` and `fall.notes.db`. Thus two machines never
  write to one SQLite file over SMB at the same time. That is not reliable there, and it is slow.
- **Queued exhibit:** another machine processes an exhibit into such a case. It then does not write
  to `fall.json`, but puts `exhibit.pending.json` next to the finished case file. The case node takes
  in queued exhibits every 10 s and appends them to the case index (ADR 0033); afterwards the file is
  called `exhibit.done.json`. An error while adding remains in the queued entry and is visible in the
  dashboard.
- **Identifiers:** exhibit folders are created at submission. Thus two machines processing into the
  same case at the same time never assign the same identifier.
- The **FLOW Explore** opens a case on a case node via its viewer API: the same endpoints as locally
  (canonical-data-layer.md, section API). Queries run on the case node close to the data; the
  viewer only gets result pages and media.
- Notes, tags and lists of several investigators end up in the same `fall.notes.db` via the case
  node. The author is recorded as `user@orchestrator`. For this the case node keeps a separate
  state of the case open per user, at most 8 in total.

### Traceability

In network mode the run report (`run.json`) of an exhibit gets a section `execution` after the run.
Without network mode `run.json` stays as before (the same as with `flowN6 run`). It contains:

- Node identifier and name.
- Engine version and catalog hash.
- Submitting Orchestrator and user.
- Priority, times (queued, started, finished) and the image as a `share:` path.

The data in the case file does not change. canonical-data-layer.md is unaffected.

### Delimitation from rule 2 and ADR 0006

- **Engine:** the engine itself still opens no connection. `flowN6 run` remains runnable in a
  network namespace without a route, and the test stays.
- **New crate `flown6-net`:** network code (node server, client, TLS, pairing) lives in a new crate.
  Only FLOW, FLOW Explore (opening cases on case nodes) and `flowN6 node` depend on it.
- **Runtime:** with network mode off, no socket other than `127.0.0.1` is opened. A test ensures
  this.
- New dependencies: `rcgen` (certificate), `tokio-rustls`; `rustls`, `ring`, `hyper` and
  `hyper-util` were already in the tree. All are on the license allow list (MIT/Apache-2.0/ISC).
- The test `rule2_no_network_code_reachable_from_case_commands` checks the new rule:
  - Engine, case, export, image and catalog depend on no network crate.
  - `flown6-view` only optionally via the feature `net`.
  - `run`, `export` and `extract` do not reach `flown6-net`.

  `network_mode_is_off_by_default` checks that without network mode no server runs and no identity
  is created.

## Rejected

- **Transferring images over the connection between nodes.** Double storage requirement, and the
  network becomes the bottleneck. An E01 reader only manages about 110–130 MB/s anyway (ADR 0008).
- **Splitting one image across several nodes.** The run would have to be split into parts and the
  results merged deterministically. One job per exhibit is enough (see Context).
- **Central job server.** It would be an additional service and a point of failure. Queues on the
  nodes are sufficient for a LAN.
- **Viewer reads `fall.index.db` directly over SMB.** SQLite locks on network drives are unreliable,
  and several viewers on a large case already slowed each other down on a locally mounted drive.
- **Automatic discovery (mDNS).** Often blocked in lab networks. Manual entry is more traceable.

## Implementation

- `crates/flown6-net`: identity, TLS configurations, pairing, client, `net.json`.
- `crates/flown6-view/src/net/`:
  - `server.rs` (TLS server in its own thread)
  - `node.rs` (access, pairing, status)
  - `orch.rs` (settings, nodes, forwarding, overview, case node)
  - `casenode.rs`
  - `remote.rs` (FLOW Explore via the case node)
  - `status.rs`
- `processing.rs`: queue, priorities, `execution`, queued exhibits.
- CLI `flowN6 node`, `FLOW.exe --node`.
- User interface: `web/src/launcher/Network.tsx` (dialog, dashboard, selection, case node),
  adjustments in `Flow.tsx` and `Processing.tsx`.
- Tests: `crates/flown6-view/tests/net.rs` with real TLS on this machine. Covered:
  - pairing with wrong codes (throttled, then locked out), a restarted node and the correct code
  - foreign certificate, blocked functions, forwarding
  - processing on the node with case node and `execution`
  - queued exhibit, takeover only with `force`, FLOW Explore via the case node with author
  - node switched off

## Open

- Not tested on two real machines, only with two instances on one machine and with the Windows build
  (compiling).
  - Untested: Windows firewall rule for the port, scheduled task as SYSTEM, SMB shares with different
    drive letters.
- Portable case (ADR 0032) from a case on a case node.
- FLOW Explore only shows raw data from the image if the case node finds the image under its own
  path.

## Addendum 2026-11-17 – pairing throttle

Before, every attempt at `/api/node/pair` consumed the displayed code, so anyone on the network
could keep invalidating it, and nothing limited the attempts. Now (`flown6_net::pairing::Throttle`,
in memory, per source address, IPv6 per /64, at most 1024 addresses):

- At most 5 pairing attempts per address and minute.
- The first 2 wrong attempts of an address are free; every further one locks the address,
  30 s doubling up to 1 h. A locked address gets `429 rate_limited` with `Retry-After` also at
  `/api/node/hello`.
- The code is replaced after a successful pairing, after 10 wrong attempts in total (from all
  addresses) and on request; not after a single wrong attempt. Ten guesses against 60 bits stay
  negligible, and invalidating the code now needs many addresses or a lot of time.
- Switching the node off and on again (or changing its port) lifts all lockouts and shows a new code.
- A PAKE stays postponed.

## Addendum 2026-11-17 – remote paths only inside shares

A paired Orchestrator could list the node's whole file system (`/api/launcher/fs`) and name any
path as image, destination or key file. Now (`crates/flown6-view/src/net/access.rs`) every known
path argument of a request from an Orchestrator must lie inside one of the node's shares
(`net.json`). The path is mapped like the handler maps it (`share:` names, WSL drives), resolved
with symlinks (a path that does not exist yet: its nearest existing ancestor, the rest without
`..`), and compared with the canonical share roots. Relative paths, traversal and symlinks out
of a share get `403 outside_shares`; without any share every such path is refused.

- Checked: `fs` (empty path = first share), `mkdir`, `detect`, `run` (image unless quick preview,
  destination, case folder, portable folder, key files), `image` (target; the source is a device),
  `image/scan`/`browse` (key files), `portable/*`, `open`, `analyse` (case, image, truth, staging),
  `analyse/share`, `falls/adopt`, `cases/open`. Key specifications count only as paths for
  `bek:`/`keyfile:`.
- `/api/launcher/status` for an Orchestrator lists the shares as roots and the first share as home.
- FLOW Identify sessions (`/api/launcher/analyse/<id>`, `/answer`, `/cancel`) are visible only
  to the Orchestrator that started them (in memory; others get `404`).
- Local callers are not affected. Not covered yet: the catalog folder of `run`/`analyse`, the
  mount folder of a host-mode browse; checking and opening are two steps (a symlink swapped in
  between by someone with write access to the share).
- Sources of the Imager (`image`, `image/scan`, `browse`,
  `versions`, `select[].source`) must be a drive (Windows device name of a whole drive, volume
  or partition without a path below it; elsewhere a block device or `/dev/rdiskN`) or lie
  inside a share; `pipeline.process.outDir` of an acquisition is checked like a destination.
  `POST /api/tools/*` (choosing, downloading, removing ffmpeg) is blocked for Orchestrators.
  Responses relayed from a node keep its content security policy; pages without one that
  could run script (HTML, SVG, XML) get the sandbox of the media route, and all get `nosniff`.

## Addendum 2026-11-26 – remote imaging: listed drives, mount folders, system disk

The Imager requests of a paired Orchestrator (`image`, `image/scan`, `image/browse`,
`image/versions`, also every `select[]` part) are checked against the node's own device listing
(`flown6_acquire::list_storage`, read on the node at request time; `access.rs`):

- A drive must be in that listing (compared with links resolved, on Windows case-insensitive).
  Other names of a volume (`\\?\GLOBALROOT\…`, an unlisted `/dev/…`) are refused.
- Drives on the disk the node runs from (`system` in the listing; all partitions and volumes of
  that disk, and the member disks of a RAID/LVM volume holding the system) are refused unless the
  node setting **"Orchestrators may image this computer's system disk"**
  (`net.json`: `allowRemoteSystemDisk`, default off; network dialog, shown with the Imager role)
  is on. With it on, drives outside the listing are allowed again, as before.
- The `mount` folder of a host-mode browse or logical acquisition (the files are read through
  the node's own file system) must be a mount point the listing reports for that same drive;
  otherwise it must lie inside a share. Before, `{"source": <any disk>, "mount": "/"}` read the
  node's whole file system.

## Addendum 2026-11-26 – connection limits

The node's TLS listener and the browser access each accept at most 512 open connections
(`net/server.rs`, `MAX_CONNECTIONS`); further connections wait in the operating system's queue
until one closes. Requests to `/api/node/pair` (reachable without pairing) and all changing
requests of the browser access read their body ahead within 30 s and at most 4 MiB
(`body_deadline`; `408`/`413` otherwise) – the header timeout of the connection does not cover
the body.

## Addendum 2026-11-26 – review: queue restart, case node, attribution, headless node

- **Queue after a restart.** `queue.json` is written only after it was read back at the start
  (`processing::restore_queue`, flag `Jobs::restored`). Before, applying the network mode ran a
  scheduling pass that wrote the still empty queue over the file, so every restart of FLOW or a
  node lost the waiting jobs and the `interrupted` entries of keyed jobs. An unreadable
  `queue.json` is kept as `queue.json.unreadable`.
- **A case of another case node is never opened or changed locally.** `flowN6 view <case>`, a
  viewer started from the dashboard (recent cases, "Open") and the case management of FLOW
  (content index, add/remove exhibits, index update) look at `fall.json` `caseNode` first: a
  case maintained by another machine opens through that node (as `POST /api/launcher/open`
  already did) and is refused with the case-node message (`409`) when it cannot be reached; the
  management endpoints answer `409`, and the case list disables "Content index" and "Case
  settings …" for such cases. A viewer started from FLOW gets FLOW's configuration folder
  (`--config`), so it sees the same network mode.
- **Cancelling is attributed.** Cancelling a job or a batch records `{ms, by: {orchestrator,
  user}, action: "cancel"}` in the job's history and names the person in the log line and in the
  status file (`cancelledBy`, shown in the dashboard's "Recently finished"). A job cancelled while
  waiting gets a status file too, so it no longer vanishes without a trace.
- **Catalog of a run.** `execution.catalog` in `run.json` names the catalog the run used (a
  catalog given in the request, otherwise the node's own). A paired orchestrator may name only the
  node's own catalog or one inside a share (`catalog`, `pipeline.process.catalog`; `access.rs`).
- **Headless node.** `flowN6 node peers [--remove <id|name>]` lists and removes paired
  orchestrators; `flowN6 node code --new` replaces the pairing code. A running node rereads
  `net.json` when its time stamp changed (at most every 2 s, `NetState::config_fresh`), so a
  removed orchestrator is refused within seconds, and uses a code replaced in `pairing-code.txt`
  for the next pairing. After a pairing (and after too many wrong codes) the node prints the new
  code.
- **Dashboard with a hanging node.** The overview waits at most 1.5 s for the nodes; a node that
  answers later shows its last known state with `checking: true`, and only one status check per
  node runs at a time.
- **Shutdown.** Ctrl+C and SIGTERM end the viewer, FLOW and `flowN6 node` in an orderly way: the
  sidecars of all open cases return to one plain file (ADR 0079). A processing worker whose
  parent is gone (stdin closed) stops and exits after at most 10 s instead of running on until its
  next cancellation check.

## Addendum 2026-11-27 – `flowN6 node` shares only while it runs

Review finding (CLI): one run of `flowN6 node` wrote `enabled` and `serve` into `net.json`, so
every later start of FLOW or `flowN6 view --app flow` listened on `0.0.0.0:<node port>` as well,
with only a line on stderr; a node whose port could not be bound left those settings behind too.

- **Only while it runs.** `flowN6 node` (and `FLOW.exe --node`) switches network mode and sharing
  on, and takes over `--name`, `--port`, `--roles`, `--share` and `--slots`, for this process only:
  the values are laid over `net.json` whenever the process reads it (`net::TRANSIENT`) and never
  written. FLOW and `view --app flow` see the file as it is. What the running node saves itself
  (pairings, adopted cases, browser access settings) is written as before.
- **`--persist`** writes these settings into `net.json` (the behaviour up to now), e.g. for a
  machine that should be a node whenever FLOW runs. Autostart (`flowN6 node autostart`) does not
  need it: every start of the node switches sharing on for itself.
- **Nothing is left behind when the start fails.** When the server does not start (port in use,
  no identity), the transient settings are dropped and, with `--persist`, `net.json` gets back
  the exact bytes it had (or is removed when there was none). The error is printed once: the
  server no longer prints its own "listening on"/error line when `flowN6 node` reports the start.
- **Visible notice.** FLOW shows a notice on the start page and the dashboard while network mode
  with sharing is on ("LAN sharing is on: paired orchestrators can reach this computer on port
  …", with a button to the network settings). `flowN6 view --app flow` prints a `NOTE:` line
  with the node port (and the browser access port, if on), and its JSON output carries
  `lanSharing` (`null` when nothing listens in the LAN). `flowN6 node --json` reports
  `persisted`.
- **Tests:** `node_settings_apply_only_while_the_node_runs`,
  `a_failed_node_start_leaves_net_json_as_it_was` (flown6-view, `tests/net.rs`),
  `the_lan_notice_names_the_ports` (flown6-cli).

## Addendum 2026-12-26 – settings and consent only at the node itself

Decision: an orchestrator cannot change settings of a node, give consent to a cloud service there or
set up its agent search. The node's settings were blocked, but not everything behind the case API and
in run requests. Refused now, on the node, whatever the orchestrator's interface shows:

- through the case API of a case node: consent for the agent search, the enrichment and the
  embeddings (`/api/agent/consent`, `/api/enrich/consent`, `/api/embed/consent`), and the identity and
  coverage snapshot of device verification, which are one per computer. The settings of the agent
  search and the map were blocked before.
- in a run request: approved cloud hosts are dropped. The run goes ahead; enrichment and embeddings
  with a cloud service are left out unless a person at the node approved the case before.

The message names the node and says that it can be done at that computer. There, in FLOW and FLOW
Explore, nothing changes; administrators of the browser access (ADR 0079) can still do it as well.
A case that was approved at the node can be searched and enriched from an orchestrator.
