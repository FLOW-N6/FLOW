# ADR 0081: Frozen HTML export, closed network guard, typed API records

Status: accepted, implemented (2026-11-23) · extends: 0007 (agent network level), 0013 (viewer
performance), 0079 (server mode)

## Context

Several structural risks were identified. Four were taken up now:

1. **Two query implementations.** The HTML export answers the viewer's queries with sql.js
   (`web/src/adapter/sql.ts`, `sqljs.ts`, together ~113 KB) next to the Rust server.
   `web/scripts/compare.mjs` checks parity for what it asks, but nothing forced a decision when the
   server gained a filter: the export ignored an unknown query key and showed **unfiltered rows**
   – for a forensic tool the worst kind of drift.
2. **The agent's network guard** (`agent/runner/net-guard.ts`) patched only
   `net.Socket.prototype.connect` and `fetch`. A probe showed that UDP datagrams, DNS queries for
   blocked names and TCP connections from worker threads still left the process at level `off`,
   and any child process was outside the guard. The model has only MCP tools (no shell), so this
   was defence in depth, not an open door – but the level is a promise to the user.
3. **`api.rs` had 5,800 lines** in one file.
4. **The store boundary is untyped** (`serde_json::Value`); the frontend's record types in
   `types.ts` were written by hand and could drift from what the server sends.

## Decision

### HTML export: frozen read-only core

- The export implements exactly the required methods of `DataAdapter`
  (`EXPORT_CORE_METHODS` in `sql.ts`). A new server feature is an **optional** method
  (`name?(`) that the sql.js adapter does not have; the UI hides it in the export.
- Every query key the server reads is classified in `sql.ts`: understood by the export, an
  endpoint argument (`ENDPOINT_QUERY_KEYS`), or **server-only** (`SERVER_ONLY_QUERY_KEYS`,
  today `enriched`). The sql.js adapter **refuses** a query that sets a server-only key
  (`ExportUnsupportedError`) instead of answering it unfiltered.
- `web/scripts/export-freeze-check.mjs` (part of `npm run check`, now in CI) reads the keys from
  the Rust sources and the adapter and fails on anything unclassified, and on a required adapter
  method outside the core list.
- Compiling shared query code to WASM was rejected: the logic is mostly SQL generation, and a
  Rust→WASM build adds packaging weight for little gain while the core is frozen.

### Network guard covers every way out

At `installNetGuard` the runner additionally patches: `dgram` send/connect (same host rule as
TCP), `dns` lookup/resolve*/reverse and the `Resolver` classes (blocked names fail without a
query), `worker_threads.Worker` (refused; the runner uses none) and all `child_process`
functions (only executables registered with `allowChildCommand` – the `flowN6 mcp` server;
never `exec` through a shell). `syncBuiltinESMExports` makes ESM named imports see the patches.
`flowN6 mcp` itself checks `FLOWN6_NET`/`FLOWN6_NET_HOSTS` before its own model call
(`ModelConfig::check_net_env`). Tests: `agent/tests/net-guard.test.ts` (probe that counts what
really arrives; a pi session with MCP tools still works under the guard) and the bundled check
in `npm run bundle:test`.

**Linux: network namespace for a model on this machine.** The guard patches the runtime from
inside; a wall the process cannot patch is better where the system offers one. When the model is
on loopback (level `local`, or `model` with a loopback model), `flowN6 contribute` starts the
runner with `unshare --user --map-root-user --net` and `ip link set lo up` (crate
`flown6-contrib`, `sandbox.rs`). The namespace has no route. The way to the model is a bridge:
`FLOWN6_NET_BRIDGE=<socket>|<port>`; the runner (`startBridge` in `net-guard.ts`, before the
guard) listens on the model's port at loopback inside and passes each connection to the Unix
socket; outside, `flowN6` connects each one to the model's host and port and to nothing else. The
`flowN6 mcp` child inherits the namespace, so its model call takes the same port. Where user
namespaces or `unshare`/`ip` are missing, the runner starts as before and stderr says why;
`FLOWN6_NET_SANDBOX=0` switches it off. Level `off` needs nothing (the agent does not run
without a model). A remote model (level `model`) gets no namespace: name resolution and TLS to
one host would have to be bridged, and the guard already pins that host.

**macOS: sandbox profile.** The same case on macOS starts the runner under `sandbox-exec` with a
profile that denies every network operation except connections to `localhost:<model port>` and
to the system's name service (which resolves `localhost`); no bridge is needed. `sandbox-exec`
is marked deprecated but ships with every macOS. A refused profile falls back to the guard alone
like a missing namespace; the macOS CI job runs `runner_in_sandbox_reaches_only_the_model_port`,
where a refused profile fails. **Windows** has nothing comparable for a normal user (an
AppContainer blocks loopback unless an administrator exempts it; program firewall rules need
administrator rights), so the guard alone applies there. Tests: `sandbox.rs` (only the model port leads out), the namespace test in
`net-guard.test.ts`, and `contribute_runner_runs_in_network_namespace_with_local_model` in
`crates/flown6-cli/tests/agent_commands.rs`.

### `api.rs` → `api/` modules

One module per area, along the existing section markers: `scan`, `meta`, `artifacts`, `csv`,
`detail`, `threads`, `locations`, `timeline`, `sidecar`, `reports`, plus `dto` and `tests`;
`mod.rs` keeps extractors, errors, routes and the shared row helpers. Behaviour unchanged (same
test results before and after).

### Typed records with generated TypeScript

`api/dto.rs` defines `ArtifactRow`, `MediaRef`, `ThreadRow`, `SourceFile`, `DescriptionRef`,
`TimelineCount(s)`, `GeoPoint(s)`, `Lanes`, `Histogram` and `ColumnValues`; `Tag`, `Note` and
`Activity` of the sidecar are typed where they live, in `flown6-case`. They are built as these structs where they are read from the case file. In test builds `ts-rs` (dev-dependency, MIT) writes their
TypeScript form to `web/src/adapter/generated/`; `types.ts` builds on it and adds only UI-side
optional fields. A renamed, added or removed field now fails `tsc` in the views and in the
sql.js adapter. CI checks that the generated files are committed. Values that a broken row could
deliver as NULL for a NOT NULL column (`sourceRef`, `path`, …) become empty text, matching the
type the frontend always assumed.

The trait `CaseStore` still returns `serde_json::Value`: the scan workers, the page cache and
`fill_media` pass rows on as JSON. Still untyped: the case meta (`CaseMeta`, a large object that
grows with every feature), the relations graph (built deep inside the analysis, compared with
its sql.js twin by `compare.mjs`) and the file system view; they follow when one is touched.

### Query layer as its own crate

`flown6-query` holds `query`, `catalog`, `carved`, `derived`, `content_hits`, `time` and the
query side of the folder filter (`folders`): filters, sort and paging as SQL over the case file,
without HTTP or the state of an open case. `flown6-view` re-exports the modules under their old
names (`crate::query::…` stays valid) and keeps what needs the open case: the folder filter's
resolution of folders through the file index (bound with `FolderSets::bind` as a closure, so the
query crate does not know `AppState`) and its counts endpoint. Errors of the query crate are
`rusqlite::Error`; the viewer turns them into `ApiError` as before. The relations analysis
(ADR 0030: facts, graph, excerpts, the row logs and their cache structure, with its tests) is
`flown6_query::relations`; `flown6-view/src/relations.rs` keeps reading the rows from the case
file, the caches of the open case and the handlers. `export-freeze-check.mjs` reads the query keys from both crates.

### Checked against the canonical data layer

The project rule says the viewer's data stays compatible with `docs/canonical-data-layer.md`.
`api/canonical.rs` maps every wire field of the typed records to a column or API field, a ground
rule (Q1–Q8), a section, or marks it viewer-only with a reason; an unmapped field, a stale entry
or a reference the document does not contain fails `cargo test`. The value rules (stable key,
`deleted` never null, provenance present, `ts` = milliseconds of `tsNs`, last activity of a
conversation = time of one of its messages) are checked on the API answers in
`tests/api.rs`.

### Parity in CI

The CI job `parity` builds the demo case with its HTML export, serves it and runs
`web/scripts/compare.mjs`: server and sql.js must answer the same queries identically.

## Not now

- **Server-mode state in SQLite** (sessions and audit are files; ADR 0079): only when teams
  beyond a few dozen people use one node. The agent loop runs on the server since ADR 0079; a
  search cut off by a restart offers "Try again" instead of resuming unattended.

## Consequences

- Adding a filter to the server now needs one line of decision in `sql.ts` (implement in the
  export or mark it server-only); CI enforces it.
- A new API field on a record is added to the Rust struct; `cargo test -p flown6-view --lib
  export_bindings` regenerates the TypeScript, and the build shows what has to follow.
- The agent may not start helper programs; a future agent base that needs some must register
  them explicitly.
