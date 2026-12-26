# ADR 0079: Server mode – many people on the same cases, in the browser

Status: accepted, implemented except for the points under “Open” (2026-11-23) · extends: 0034 (network mode), 0012
(record key), 0046 (tags and comments) · affects: docs/canonical-data-layer.md section 6

## Context

FLOW is to be usable by many people at once as a web application, with as little additional
code as possible and with the same features and the same UI as on a single computer.

The obvious setup for that (a central PostgreSQL, a search engine, a new backend) was weighed
and rejected:

- A case file is immutable after `flowN6 run`. Many readers on an immutable SQLite file is the
  cheapest concurrency there is; the speed at 26.7 million records comes from tuning for exactly
  this file.
- What changes (tags, comments, reports, lists) lives in the sidecar `case.notes.db`. It is
  attached to every read connection, so "tagged with X" is a join in the same query. Moving it
  to another store would cut through the query layer.
- The case node of network mode (ADR 0034) already is most of a server: several cases, one
  process that alone writes a case, a user per request.

What was missing: the state of a case was tied to one user, addresses had no place for a case,
browsers could not reach a node, and nothing stood between the routes and SQLite.

## Decision

Server mode is **network mode with one more door**: a case node also serves browsers. There is
no second application and no second data layer.

### One state per case, the person per request

- A case has one state in a process (`cases::OpenCases`): one connection pool, one set of caches,
  one revision counter. Everyone who has the case open shares it, so a tag set by one person
  invalidates what the others see.
- Who acts is part of the request (`api::Actor`), never of the state. Locally it is the user of
  the machine, from an orchestrator `user@orchestrator`, from a browser the sign-in name.

### An address names its case

- `/c/<handle>/…` is FLOW Explore for one case; everything the page asks for goes through that
  prefix (`web/src/base.ts`). The handle is derived from the path and reveals nothing about it.
- Without a prefix (desktop program, `flowN6 view`) nothing changes.
- A link to a record is `<address of the case>#r=<record_key>` (context menu "Link to this
  record"). It carries the stable key (ADR 0012), never the row number: after the case was
  processed again the link opens the same record. `/api/records/by-key` says which row that is
  today; the record opens in a panel over whatever view is active.

### Browser access (`net/browser.rs`)

- Off by default. It is a setting inside network mode ("Open cases in the browser"), available
  when the machine is shared as a node with the role Case. Local mode has no new step.
- A second listener: HTTPS on `0.0.0.0:<port>` (default 7347) without client certificate. The
  certificate is the organisation's (PEM files) or the node's self-signed one.
- Reachable through it: sign-in, the list of cases a person may open, and the case API under
  `/c/<handle>/`. Not reachable: file system, settings, jobs, other nodes
  (`/api/launcher/*`, `/api/net/*`, `/api/node/*`, `/api/ai/*`). Arguments naming a file of the
  server are refused (`api::NoLocalPaths`). Parts of the case API that change the machine or
  reach out of it (language model and keys, sharing with the catalog project, map sources) are
  for administrators.
- Sessions: random token in a cookie (`HttpOnly`, `Secure`, `SameSite=Strict`), kept under the hash of
  the token in `net/browser-sessions.json` (owner only) so that a restart signs nobody out,
  limited in time. Changing requests must come from the page itself (`Origin`). Sign-in
  attempts are throttled per (address, sign-in name), see "Many people, many cases".

### Sign-in: LDAP and Active Directory

- The directory checks the password (`flown6-net/src/ldap.rs`): bind as the person, either with
  a name pattern (`{user}@example.org`) or after a search with a service account. Nothing typed
  is stored.
- Only over TLS (`ldaps://` or StartTLS), certificate checked against the system's or a
  configured certificate authority. Typed names are escaped before they enter a filter. An
  empty password is refused before it reaches the directory.
- Groups come from `memberOf`, an own group filter, and for Active Directory from the
  "in chain" rule (groups reached through groups).
- A **local administrator** of the node (name and PBKDF2 hash in `net/browser.json`, readable
  by the owner only) exists for the day the directory is unreachable.

### Rights per case

- `net/browser.json` lists per case who may **work** on it (viewing, tagging, commenting,
  reports) and who may **only view** it: `user:<name>` or `group:<name or DN>`. `admins` may
  work on every case. Without an entry only administrators open a case.
- Viewing only lets through `GET` and the queries that are sent as `POST` because their
  arguments do not fit into an address (relations, evidence, enrichment lookup), asking the
  agent, and the person's own blur setting (`POST /api/settings/unblur`, stored per person, so it
  changes nothing anyone else sees); everything else answers 403 `read_only`. The UI shows
  "View only".
- Rights are checked on every request; a withdrawn grant ends access at once, without
  restarting the node. An unknown case and a case of others give the same answer.

### Agent search

- A search runs **on the server** (`agent_run.rs`): the page sends the question
  (`POST /api/agent/runs`), the server asks the model and runs the tools, and writes the turn
  into the conversation when it is done. Closing the tab or losing the connection does not end
  a search; a page that opens the conversation meanwhile follows it (`GET /api/agent/runs/<id>`).
  One search per conversation; `…/cancel` stops it. This is also how the desktop program works.
- Following a search is incremental and waits on the server:
  `GET /api/agent/runs/<id>?since=<n>&wait=<s>` answers with the turn whose `steps` hold only
  the steps from `stepsFrom` (= `n`, at most the number there is) on, and waits up to `s`
  seconds (at most 20) until the run changes (new step, model/tokens, end) — at once when there
  is already something new or the run is done. Each run has a change counter
  (`tokio::sync::watch`) the waiting requests sleep on. Without `since` the answer is the whole
  turn as before. The page asks with `wait=20` while it is visible and pauses 250 ms between
  answers (bundles a burst of steps); a background tab asks without waiting, at most every 10 s,
  and catches up when it becomes visible. Before, every open page fetched the whole turn every
  700 ms. A waiting request holds one of the browser's six HTTP/1.1 connections to the server
  for up to 20 s; only visible pages wait, so this is one connection per following window.
- A conversation with the agent belongs to the person who started it. The others see it only
  after its author shared it ("Share conversation"); reading a shared one and asking further
  starts an own conversation. At the machine itself and in a case that was handed on every
  conversation in the case is visible, as before.
- The key of the language model never reaches the browser; requests to the model go through
  the server.
- People who may only view a case can ask the agent: its calls only read. What it may not do
  for them (tagging) is refused where it would happen.
- Model, keys and the consent to send case data to a cloud model stay with administrators.

### Who did what

- The node appends to `net/browser-audit.jsonl` (owner only): sign-in, refused sign-in,
  sign-out, case opened, change refused. Time (UTC), name, address, case; never a password.
- At 10 MiB the file is renamed (`.1` … `.5`, older ones are dropped). The settings page and
  `flowN6 node browser --audit` show the newest entries.
- Opening a case is also written to the activity log of the case itself (`case.open`), so the
  record travels with the case.

### Without a window

`flowN6 node browser` shows and changes the settings on a server without FLOW's window
(`--enable`, `--admin`, `--ldap-*`, `--grant`, `--view`, `--revoke`, `--test <name>`).
Passwords come from environment variables or are asked for, never from arguments. A running
node notices the changed file within seconds.

### Personal settings

Language and appearance of a person who works through the browser are stored on the server per
sign-in name (`net/users/<name>.settings.json`) and follow them to every browser.

### Storage interface

- `store::CaseStore` is the interface between routes and data: **one method per query** of the
  read API and per change to annotations. Arguments and answers are the shapes of the API; who
  acts is an argument.
- The implementation is the SQLite case file with its sidecar, with its queries unchanged. A
  neutral SQL layer was rejected: it would have traded the tuning for an exchangeability nobody
  needs at the level of SQL.
- Another backend is a second implementation, accepted by comparing answers, the way the
  sql.js adapter of the HTML export is checked. None is built now.

### Tagging at the same time

- Annotations stay in one sidecar per case. One file per person was rejected: tags are shared
  work, a tag filter would have to unite all files, and comments hang on tag assignments
  (ADR 0046).
- While a viewer has the sidecar open on a local disk, it uses a write-ahead log: readers
  (running queries with tag filters) and the writer no longer wait for each other. On closing
  it is one plain file again, so copies and portable cases are unaffected.
- On network drives a write-ahead log is not reliable. There the journal stays as it was and
  the writer waits up to 20 s for readers instead of failing after 3 s.

### Many people, many cases

- **Reading annotations does not wait for writing.** While the sidecar has its write-ahead log,
  reads of tags, comments, conversations and consent run on read-only connections of their own
  (`flown6_case::notes::Readers`, `read_shared`); only writes take the one writer of the case.
  Before, every read of every person queued behind the writer, and tagging 100 000 records held
  all of them for its whole transaction. Without the log (network drive) reads stay on the writer.
- **A case opens once.** Requests that arrive while a case is being opened wait for that one
  opening instead of each opening the case themselves (all open tabs after a restart).
- **Idle cases close.** A case opened for others that had no request for 30 minutes is closed
  (pool, page caches, derived structures); its address stays and opens it again. The case opened
  in this window is never closed or evicted by this.
- **No one person takes everything.** At most 32 sessions per sign-in name (of 4096), at most 4
  agent searches per person at once (of 16), finished searches kept at most 256; scoped agent
  queries, which open connections outside the pool, at most as many at once as the pool is large.
- **Writes that change no cached answer do not invalidate the caches.** Saving, sharing or
  deleting an agent conversation and the blur setting do not raise the case's revision; every
  raise discards the cached counts of everyone on the case.
- **Blurring is per person** in the browser access (`unblur:<sign-in name>` in the sidecar): one
  person's "show all images" does not uncover them on everyone else's screen. People who may
  only view a case can therefore switch it too (round 2).
- **Sign-in is throttled per (address, sign-in name)** (round 2, `pairing::LoginThrottle`):
  behind a proxy, NAT or terminal server a whole office shares one address. Wrong passwords
  count and lock per address and name (the name compared like the directory compares it: case
  and domain ignored): two free, then 30 s doubling up to an hour; at most 5 attempts a minute
  per address and name. Per address there is only a generous rate of 60 attempts a minute over
  all names, against trying many names from one machine; an attempt refused for a locked name
  does not use it up. Both tables are bounded (4096 addresses, 16 384 address/name pairs): idle
  entries are forgotten, and when the pairs are full the unlocked one idle longest gives way, a
  lockout never does. Pairing of nodes keeps its own strict throttle per address
  (`pairing::Throttle`: 5 a minute, lockout after 3 wrong codes). Before, 5 people a minute
  could sign in behind one proxy and one person's typos locked out all of them.
  `tools/perfgen/load-server.mjs` signs every simulated person in on their own when `<user>`
  contains `{n}` (one account per person).
- **The listener** has as many threads as the machine has cores (4 to 16), serves at most 2048
  connections at once (further ones wait to be accepted), raises the limit of open files to the
  system's maximum, and does not spin when it runs out of them. Session changes are written to
  `browser-sessions.json` outside the lock every request takes; `browser.json` is compared with
  the file at most once per second.
- **HTTP/2** (2026-11-26). The browser listener offers `h2` and `http/1.1` via ALPN and serves
  both on the same port (`hyper_util::server::conn::auto`). Over HTTP/1.1 a browser opens about
  six connections per server, and every visible tab following an agent search held one of them
  for up to 20 s (long-poll `GET /api/agent/runs/{id}?since=&wait=`), so tiles and list pages
  queued behind each other. Over HTTP/2 all requests of a browser to this server are streams of
  one connection:
  - at most 128 streams per connection at once (2048 connections stay the cap; the queries
    themselves still wait for their place in the case's admission, `pool::admission`);
  - every stream is its own request future: a stream the browser gives up (`RST_STREAM`, new
    search, tab closed) drops only that future, which cancels its query (`sqlite3_interrupt`);
    the connection and its other streams go on (test
    `net::server::tests::http2_streams_are_independent_and_cancel_their_own_query`);
  - pings every 30 s (20 s to answer) find peers that vanished while a request of theirs waits;
    a connection with no open request for 60 s is closed with GOAWAY (HTTP/1.1 keeps its 30 s
    header timeout, which also closes idle kept-alive connections);
  - receive windows 1 MiB per stream, 2 MiB per connection: they only bound request bodies
    (small JSON here); downloads follow the browser's windows;
  - an HTTP/2 request is given the shape of an HTTP/1.1 one before routing (`Host` from
    `:authority`, path-only URI), so the origin check, the compression rule for remote hosts and
    the case routers see what they saw before;
  - stopping the listener asks open connections to close (GOAWAY) and waits at most 200 ms.
  Sessions, cookies, the body read-ahead (30 s, 4 MiB) and the per-request guard are unchanged:
  they work per request, whatever carries it. The node listener (orchestrator ↔ node) stays
  HTTP/1.1 only: its client opens one connection per request and speaks only HTTP/1.1, and
  nothing there waits behind a browser's connection limit.

## Security rule

"Viewer only on 127.0.0.1" becomes: **without network mode** the viewer binds only to
`127.0.0.1`. With browser access switched on, the case API is reachable from the LAN after
sign-in, over TLS, limited to granted cases. The tests in `tests/browser.rs` hold the boundary
(no data without session, nothing of the machine reachable, off by default).

Addendum 2026-11-26: the session cookie is `__Host-flow_session` (`Secure`, `Path=/`, no
`Domain`): browsers accept it only from HTTPS on exactly this host, so another host of the same
domain or a plain-HTTP page cannot set or overwrite it. The old name `flow_session` is ignored;
people sign in once more after the update. The browser listener holds at most 512 connections
and reads the body of a changing request (sign-in, settings, case API) within 30 s (at most
4 MiB); see the addendum of ADR 0034.

## Consequences

- One code base, one UI. A feature built for the viewer is there for the server.
- A case server needs its cases on storage it can reach; the fastest setup is a local disk.
- The self-signed certificate makes browsers warn; organisations set their own certificate.

## Open

- Storage interface for the remaining areas: list matching, similarity, verification, reports,
  agent queries, media, exports (streams and jobs; the file system view and relations are behind
  it).
- A search of the agent does not survive a restart of the server: its question stays in the
  conversation, marked as cancelled, with "Try again". Resuming it on its own after a restart
  would ask the model again unattended; that stays a deliberate click.
- Not tested against a real Active Directory.

## Addendum 2026-11-26 – review: sidecar at rest, paths, grants, certificate

- **Sidecar at rest.** On Ctrl+C or SIGTERM every open case is closed explicitly
  (`state::settle_for_exit`): background work stops, idle query connections close, and the
  sidecar is checkpointed (`wal_checkpoint(TRUNCATE)`) and set back to `journal_mode = DELETE`
  (`Notes::settle`). Before, background threads kept the cases alive, the drop never ran, and the
  tags written last stayed in `*.notes.db-wal` only. A sidecar inside a handed-over package
  (`SHA256SUMS.txt` up to three folders above it) is not switched to the write-ahead log at all:
  opening it alone no longer changes the file, so the package check does not report it as changed.
- **No paths of the server.** The case description (`api/meta`), the verification overview and
  every error answer of a case reached through the browser access name the case by its folder
  name, shares as `share:<name>`, the configuration folder as `[configuration]` and the home
  folder as `~`.
- **Grants name a case.** A new grant must be a case file or a case folder with `fall.json`; a
  folder with only `case.db` means that file. Anything else (typo, plain folder) is refused, in
  the settings page as in `flowN6 node browser --grant`. Stored grants stay as they are.
- **Resources from the command line.** `flowN6 node browser --memory-budget-mib`,
  `--max-open-cases` and `--vector-threads` are saved (they were dropped) and shown in the
  settings output.
- **Certificate.** Without a certificate of the organisation the browser access uses a
  self-signed certificate of its own (`net/browser-cert.json`, public part
  `net/browser-cert.pem`): it names the host, `localhost`, the loopback addresses and the address
  of the main interface, and is valid for 825 days (renewed at the start 30 days before it runs
  out or when the names change), so it can be trusted once on the clients. The node identity
  pinned by orchestrators is unchanged.
- **View only in the UI.** Viewers get no working verification start/cancel buttons; the "View
  only" badge sits in the case chip of the top bar instead of over the search field.

## Addendum 2026-11-27 – directory changes reach signed-in people

Review findings (network, N7 and N8): a person removed from the directory, disabled, or taken out
of a group kept the browser session for its full length (12 h by default), and anybody who could
work on a case could set the node's reviewer identity of device verification.

- **Looked up again.** A session of a directory account remembers when the directory last
  confirmed it (`checked` in `browser-sessions.json`; sessions of an earlier version have none and
  are looked up at their next request). After `DIRECTORY_RECHECK` (10 minutes) the person is
  looked up again with the service account (`flown6_net::ldap::lookup`: the user filter, the group
  filter and, for Active Directory, nested groups and `userAccountControl` "disabled"):
  - opening a case (`/c/<handle>/api/launcher/status`) waits for the answer;
  - every other request is answered at once and the look-up runs beside it (one per session at a
    time), so the directory does not slow down every click; a session it ends is gone from the next
    request on.
- **Verdict.** No entry or a disabled account: the session ends (`session ended (account removed
  or disabled)` in the audit log). A group of the sign-in is missing: the session ends (`session
  ended (group removed)`); signing in again shows what is left. More groups or another display name
  are taken over. The directory cannot be reached or answers with an error: the session stays and
  is asked about again a minute later — a directory server that is down for a moment does not sign
  everyone out. The reason goes to stderr for whoever runs the node.
- **Needs a service account.** The person's password is never kept, so only a configuration with
  `bindDn` can look people up after the sign-in. With a sign-in name pattern only (`userBind`
  without `bindDn`), directory changes still reach a signed-in person only when the session ends;
  the settings documentation says so. Local administrators are not looked up.
- **Device verification for administrators.** `POST api/verification/reviewer`, `…/coverage` and
  `…/sync` are in `administrators_only`: one reviewer identity per node (its signing key and the
  sync with the central DB belong to the machine; ADR 0024 addendum 2026-11-27). Starting,
  answering and finishing a check stays with everybody who may work on the case. The page shows
  people who are not administrators a note in place of the reviewer form and hides the snapshot
  import and the sync button.
- **Tests:** `directory_changes_reach_signed_in_people` (flown6-view `tests/browser.rs`, against the
  test directory of `tools/ldap-testserver-setup.sh`, like `ldap_live`),
  `directory_changes_end_or_update_a_session`, `stored_sessions_without_a_look_up_time_are_due`,
  `machine_settings_inside_the_case_api_are_for_administrators` (unit tests in `net/browser.rs`),
  `looking_up_again_needs_a_service_account` (flown6-net).
## Addendum 2026-12-26: repeated refusals are summed up in the audit log

A page or script of a person who may only view a case could repeat a refused change without end and
push the other entries out of the rotated log.

- The first refusal is an entry at once, as before, now with the kind of request (`request`: method and
  area, e.g. `POST api/tags`; no IDs or other parts the caller chooses). Further ones of the same session
  and address, case and kind within ten minutes are counted and become **one** further entry with
  `repeats` (their number), `first` and `last`. The next refusal after that starts anew.
- That entry is written when the ten minutes are over, at sign-out, when the directory check ends the
  session, when browser access is switched off and when the program ends in an orderly way. A session
  that merely expires is covered by the ten minutes. Only a crash or a kill loses the count; the first
  entry is there even then. If the log cannot be written, the count is kept and tried again.
- Entries are only appended, never changed; the chain (`prev`, `hash`) covers the new fields.
- Memory is bounded: 1024 groups (a full table writes one out early), 16 kinds of request per session and
  case (further ones share the kind `other`).

Tests: `net::refusals` (unit), `repeated_refusals_are_summed_up` (`tests/browser.rs`).

## Addendum 2026-11-27: Explore state in the address, Back stays in the case

- **What the address holds.** `#v=<view>&c=<group>/<category>/<description>/<app>&q=<search>&r=<record_key>`
  (each part URL-encoded, defaults left out; `#r=` alone, the record link above, still works).
  Column filters, the filter panel, sorting and periods are not part of it: they are many, change
  often and would make addresses long and brittle.
- **History.** Opening the case replaces its history entry with a guard and adds the current
  state on top. A change of view, tree selection or search adds an entry; the record opened in
  a view (data table, gallery, timeline, message list) only replaces the current entry. Back and
  Forward apply the entry's state; an entry whose record no view has open any more shows it in
  the record panel over the view. Reaching the guard puts the state on top again, so Back never
  leaves the case.
- **Sharing.** The hash never reaches the server. In server mode an address opens the same view
  for everyone who may open the case, with their own rights (the case is named by the path, the
  record by its stable `record_key`). Addresses built by the viewer (record links, history
  entries) never contain the access token (`?t=`, ADR 0086): it is removed from the query.
