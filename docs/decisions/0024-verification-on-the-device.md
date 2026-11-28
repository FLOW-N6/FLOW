# ADR 0024 – Verify results on the device

- Status: accepted; addendum of 2026-11-16 planned, not implemented (see the end)
- Date: 2026-11-09

## Context

Whether a description reads correctly is currently shown by the ground truth in the catalog (test
devices, synthetic fixtures). Real cases, however, run on app and OS versions that no test device
covers. Whoever works on a case often still has the device at hand and can spot-check whether FLOW
shows what the device shows. These spot checks should be part of normal work. Collected, they show
how well a software version is backed.

Constraints:

- Rule 2: `run`, `view` and `export` open no outgoing connection. Network code exists only in
  `flown6-contrib` (ADR 0006, 0007).
- Contents of a case never leave the computer.
- The case file is not changed after `flowN6 run`. Work results live in the sidecar.
- Whether the device may be used for the comparison and how it is handled for it (airplane mode,
  log) is governed by the lab's process, not by FLOW.

## Decision

### Flow in FLOW Explore

- **Button "Verify results"**, clearly visible in the left sidebar, as long as no verification
  has been completed for the case (for merged cases: per source).
- Afterwards it becomes a **status**: "Verified 11/12" or "Verification not possible: <reason>".
  A click opens the log.
- **"Not possible because …"** is an equally valid answer: device not available, locked, broken,
  returned or another reason. The reason stays local.
- **Flow:**
  1. Device details: platform and OS version (prefilled from the run if detected) as well as
     the device's time zone.
  2. Checks one after the other. Each shows the artifact highlighted in the viewer. For messages
     the conversation appears with the marked bubble; times are shown in the device time zone and
     to the minute, as the device shows them.
  3. Completion: summary, preview of the submission, save or upload.
- **Answers per check:**
  - `ok`;
  - `deviation` with kind: missing, time, sender, direction, content, attachment, count, other;
  - `not_checkable`, e.g. deleted on the device in the meantime.
  - A free note is allowed. It always stays local.
- **App version** is asked once per app by the flow, read off the device (Settings › Apps). It
  often cannot be determined from the image (ADR 0011).

### Checks in both directions

| Check (`check`) | Direction | Content |
|---|---|---|
| `apps_complete` | device → viewer | List of decoded communication apps. Are all chat apps of the device among them? Missing ones are recorded by name (`app_missing`). |
| `thread_present` | viewer → device | A conversation (participants, number of messages, first and last message). Does it exist on the device? |
| `thread_count` | viewer → device | Number of messages, only for conversations up to 30 messages. Larger ones cannot be counted reliably on the device. |
| `thread_bounds` | viewer → device | For larger conversations: do the oldest and newest message match? |
| `message` | viewer → device | A marked message: time, sender, direction, text, attachment. |
| `message_lookup` | device → viewer | Pick a message on the device and search for it in FLOW (full text, restricted to the app). |
| `record` | viewer → device | Other descriptions: a marked record (main fields, time, thumbnail). |

Not checked are:

- **Deleted and recovered records** (Q3): the device does not show them.
- **File system descriptions** (`<platform>/filesystem/…`): they represent files, not app data.

### Sample and priority

- **Coverage key:**
  - `description_sha256`: the hash of the description file, not the FLOW version. A release that
    does not change a description keeps its verifications.
  - `variant`: the variant from `description_files` (ADR 0011).
  - `platform` and major version of the OS (`os_major`).
- **Selection:**
  - Only descriptions with records in the source.
  - Sorted by few confirmed reviewers for the key, then communication first, then more
    records.
  - At most 5 descriptions and 16 checks, about a quarter of an hour.
- **How well a key is backed** is stated in the **coverage snapshot** (`flown6-coverage/1`, format
  below). If it is missing, all keys count as unbacked.
- **Randomness:** records and conversations are drawn with a seed that is stored in the session. The
  sample is therefore reproducible.

### Local: sidecar

- **Tables** in `case.notes.db`:
  - `verification_sessions`: source, device, time zone, seed, plan, status (`open`, `done`, `not_possible`),
    submission;
  - `verification_results`: per check answer, deviation, note, editing and time.
- **Targets:** records via `r:<record_key>`, conversations via `t:<description>|<thread>`, as with
  annotations (ADR 0012).
- **Canonical data layer:** the results do not belong to it, just like the reports (§10). They only
  read the layer.
- **Activity log:** `verification.start`, `verification.done`, `verification.not_possible`,
  `verification.export`.
- **Reports:** a section "Verification on the device" with date, reviewer, number of checks and
  deviations.

### Submission `flown6-verification/1`

JSON, UTF-8. The file is the same for upload and for manual import via the website:

```json
{
  "format": "flown6-verification/1",
  "id": "<uuid>",
  "created_at": "2026-11-09T18:04:00Z",
  "tool": { "version": "0.1.0", "catalog_commit": "…", "catalog_content_hash": "…" },
  "device": { "platform": "ios", "os_version": "18.1" },
  "reviewer": {
    "alias": "lab-07",
    "public_key": "<Ed25519, Base64>",
    "identity": { "name": "…", "organisation": "…", "contact": "…" }
  },
  "results": [
    {
      "check": "message",
      "description_id": "ios/net.whatsapp.WhatsApp/messages",
      "description_version": 3,
      "description_sha256": "…",
      "variant": "v2",
      "app_version": "24.20.1",
      "outcome": "deviation",
      "deviation": "time",
      "app_name": null
    }
  ],
  "signature": "<Ed25519 over the canonical form without `signature`, Base64>"
}
```

- **Included** are OS version, app version, point in time, reviewer, software version and per check
  the result.
- **Never included** are chat names, participants, texts, hashes of contents, times of records,
  counts, paths, device identifiers, case name and notes.
- `app_name` exists only for `app_missing`: the name of an app that FLOW did not decode.
- **Strict schema** on both sides (`deny_unknown_fields`): whatever is not in the schema is rejected.
  Before saving and before uploading, FLOW Explore shows exactly the file that goes out.
- **Canonical form for the signature:** keys sorted, no whitespace, numbers as integers.

### Reviewers

- **Own key:** every reviewer has an Ed25519 key pair. It is created at the first completion in
  the configuration folder (`verification/reviewer.json`, readable only by the user), together with
  alias and identity.
- **Public** is only the alias. Name, organisation and contact are known only to the operator of the
  central DB, so that a verification is worth something.
- **Confirmation:** a new key counts as "unconfirmed" until the operator confirms it
  (`flown6-hub reviewers confirm`). In the coverage only confirmed reviewers count; unconfirmed ones are
  listed alongside.
- **Diversity of origin:** distinct reviewers are counted, not submissions. Whoever checks the same key
  ten times counts once.

### Online and offline

- **Storage:**
  - FLOW Explore writes the signed submission to `verification/outbox/` in the configuration folder.
  - On request it additionally saves it to a chosen location, for import via the website.
- **Sync with the central DB:** `flowN6 verification sync` uploads the outbox (then moves to `sent/`)
  and fetches the current snapshot to `verification/coverage.json`. The network code lives in
  `flown6-contrib`. FLOW Explore starts the CLI for this as a child process, only on button press, as with
  FLOW Identify (ADR 0007). The viewer itself stays without network (rule 2).
- **Offline:** a snapshot can be imported as a file. Without a snapshot and without network the flow
  still works, just without priority from the coverage.
- **Address of the central DB:** `FLOWN6_VERIFICATION_SERVER` or `--server`. If none is set, only the
  offline path exists.

### Central DB: `flown6-hub`

Separate program (`crates/flown6-hub`), axum with SQLite. It is not part of the case programs and may
therefore bind to a public address.

| Route | Purpose |
|---|---|
| `POST /api/v1/submissions` | Submission, at most 256 KiB. Checks schema and signature. Same `id` is idempotent. |
| `GET /api/v1/coverage` | Snapshot `flown6-coverage/1` |
| `GET /api/v1/stats` | Public overview with aliases |
| `GET /` | Website: explanation, upload of a file, overview |

A session that is reopened and completed again keeps its `id`: if it comes from the same key with
a newer `created_at`, it replaces the stored version including results; otherwise the hub rejects it
with 409, and it stays in the outbox.

Snapshot `flown6-coverage/1`:

```json
{
  "format": "flown6-coverage/1",
  "generated_at": "…",
  "entries": [
    {
      "description_id": "…", "description_sha256": "…", "variant": null,
      "platform": "ios", "os_major": "18",
      "reviewers": 2, "pending_reviewers": 1, "checks": 14, "ok": 13, "deviations": 1,
      "last_at": "…"
    }
  ]
}
```

The snapshot is not signed. A manipulated snapshot only shifts the order of the sample,
not a result.

### New dependencies

- **`ed25519-dalek`** (BSD-3-Clause) in `flown6-case`: signing and verifying the submission. Pure
  Rust code, no network.
- **`getrandom`**: randomness for key and seed. It is already in the tree.
- **`base64`** (MIT/Apache-2.0): encoding of key and signature. It is already in the tree.

## Consequences

- **Availability:** verification exists only in server mode. The HTML export (sql.js) is read-only
  and at most shows the log in the report.
- **Older sidecars** get the tables on the next open (`CREATE TABLE IF NOT EXISTS`).
- **Operating the central DB:** hosting, confirmation of reviewers and the privacy policy are still open.
  The code is prepared for it; no address is configured.
- **Backed only by samples:** deviations in the submission point to a description, but not
  to the cause. The error is still found by FLOW Identify or a human with the device; the submission
  deliberately contains no contents for that.

## Addendum 2026-11-16 – public repository instead of a hosted database

Status: planned, not implemented. Until it is, the sections "Reviewers", "Online and offline" and
"Central DB" above describe the code as it is.

### Why

- **No operation:** a hosted database needs hosting, backups, an address and someone on call. None
  of that exists yet (see Consequences).
- **Traceable by anyone:** submissions are small, signed, append-only and meant to be public. In a
  git repository every commit hash includes the whole history, so removing or changing a submission
  afterwards is visible to everyone who has a clone.
- **Reading needs no database:** FLOW never queries single submissions. It loads the coverage
  snapshot and decides locally. The snapshot grows with the catalog, not with the number of users.
- **Offline:** a static file can be mirrored and carried along.

A blockchain was considered and rejected: there is an operator who confirms reviewers anyway, and no
chain can show who stands behind a key or whether the comparison on the device was done honestly.

### Decision

- **Store:** a dedicated public repository on GitHub holds the submissions and the list of
  reviewers. Merging is the operator's acceptance.
- **Distribution:** the snapshot is built by an Action and published as a static file.
- **`flown6-hub` shrinks** from a server with SQLite to a tool with two subcommands that run in the
  Actions (`check`, `build`) and an optional stateless relay.
- **Format `flown6-verification/2`:** the identity leaves the signed submission, so that the file
  can be public as it is.

### Format changes

- **Submission `/2`:** `reviewer` contains only `alias` and `public_key`. Everything else stays as
  in `/1`, including the canonical form and the signature.
- **Registration `flown6-reviewer/1`:** new document with `alias`, `public_key`, `identity` (name,
  organisation, contact), `created_at` and `signature` by the same key. It goes to the operator over
  a private channel, once per key, and is never put into the repository.
- **`/1` is dropped:** no central DB was ever in operation, so there is nothing to migrate. Files
  still in a local outbox are rewritten as `/2` and signed again with the local key.

### Repository layout

```
submissions/<yyyy>/<mm>/<id>.json    one file per submission, name = `id`
reviewers/<key fingerprint>.json     alias, public_key, status (confirmed | revoked), since
```

- **Pending** is a key without a file under `reviewers/`. Only the operator writes there.
- **Replacement:** a completed-again session overwrites its file if it comes from the same key with
  a newer `created_at` (rule as before). The older version stays in the history.
- **Published, not committed** (Pages or release asset): `coverage.json` (`flown6-coverage/1`,
  unchanged), `stats.json` and `head.json`.

### Actions

| Workflow | Trigger | Does |
|---|---|---|
| `check` | pull request | `flown6-hub check`: only files under `submissions/`, path matches `id`, at most 256 KiB, schema, signature, replacement rule, alias belongs to the key, key not revoked. |
| `merge` | `check` passed | Merges on its own if the key is confirmed. Otherwise the pull request waits for the operator. |
| `build` | push to the main branch, bundled at most hourly | `flown6-hub build`: computes `coverage.json` and `stats.json` from all files, writes `head.json`, publishes. |

- **Same code:** `check` uses the checks from `flown6-case`, as FLOW Explore does.
- **Pull requests are data:** the workflows run the tool from the main branch and only read the
  changed files. No code from a pull request is run, and `check` has no secrets.
- **Reproducible:** `build` is deterministic (`generated_at` is the time of the head commit).
  Anyone can run it on a clone and compare.
- **Main branch protected:** no force push, changes only via pull request.

### Integrity

- **`head.json` (`flown6-head/1`):** head commit, number of submissions, SHA-256 of `coverage.json`,
  signed with an operator key. A later deletion contradicts an earlier signed head.
- **Optional, later:** have the head hash time-stamped externally (RFC 3161 or OpenTimestamps), if
  backdating is ever raised as an objection. This runs at the operator only; FLOW needs nothing for it.

### Submitting

- **Without a relay:** FLOW Explore saves the file as before. The reviewer uploads it in the
  repository through the web interface, which creates the pull request. This needs a GitHub account,
  and that account is publicly visible next to the alias.
- **With the relay (optional):** `flown6-hub relay` keeps `POST /api/v1/submissions`. It checks the
  submission and opens the pull request as a bot. No GitHub account is needed and only the alias
  appears. The relay holds no data; it needs a rate limit of its own.
- **No token in FLOW:** a built-in token could be extracted.

### Changes in the code

| Where | Change |
|---|---|
| `flown6-case/verification/format.rs` | Format `/2` without `identity`; registration document; rewrite of `/1` outbox files. |
| `flown6-case/verification/reviewer.rs` | `reviewer.json` keeps the identity locally, for the registration. |
| `flown6-hub` | `check` and `build` over the files; the existing aggregation can run on an in-memory database loaded from them. Server, website and reviewer tables go; `relay` optional. |
| `flown6-contrib/verification_sync.rs` | Fetch: static `coverage.json`, with `ETag`. Upload: only if a relay is configured, otherwise the outbox stays and the command says how to submit. |
| `flown6-view`, `web` | Completion step: save file and link to the upload; export of the registration. Texts in all languages. |
| `docs/cli.md` | `verification sync`, `flown6-hub`. |

Rule 2 is untouched: the network code stays in `flown6-contrib`, the viewer starts the CLI only on
button press.

### Order

1. Format `/2`, registration, `flown6-hub check` and `build`, tests.
2. Repository with `check` and `build`, publication; `sync` reads the static snapshot.
3. `merge` for confirmed keys, signed `head.json`.
4. Relay and time stamp, if needed.

### Open

- Name and address of the repository, and whether FLOW gets it as a built-in default (so far no
  address is configured).
- Channel for the registration and the privacy policy for it.
- Where the operator key for `head.json` is kept.
- Whether submissions from pending keys are merged at all before the key is confirmed.

## Addendum 2026-11-17 – abuse limits of the hub server

Until the server is replaced by the repository above, `flown6-hub serve` limits what anonymous
senders can do (all counters per client address, IPv6 per /64, only in memory, at most 10 000
addresses per counter; a full table refuses new addresses instead of forgetting counts):

- 300 requests per minute on all routes and 20 submissions per minute → `429 rate_limited` with
  `Retry-After`.
- 50 new submissions of unconfirmed (pending) reviewers per address and day, and at most 10 000
  stored submissions of unconfirmed reviewers in total → `429`. Confirmed reviewers and unchanged
  resubmissions are never limited.
- Request body at most `MAX_SUBMISSION_BYTES` (256 KiB); a larger declared `Content-Length` is
  refused before the body is read (`413`).
- Behind a reverse proxy the client address is the last `X-Forwarded-For` entry, only with
  `--trust-proxy`; otherwise every client would be the proxy. All values are options of `serve`.

Addendum 2026-11-26: IPv6 addresses count per /56 (the usual smallest customer block), not per
/64. A full counter table forgets the oldest tenth of its windows instead of refusing new
addresses (one sender with many addresses could otherwise lock out everyone else). A submission
over the per-address request or submission limits is still read: when it is signed by a
confirmed reviewer it is accepted (`Limits::confirmed_only`), otherwise `429 rate_limited` – a
shared address (lab NAT) or another sender's flood does not lock confirmed reviewers out. Other
routes stay limited per address.

## Addendum 2026-11-27 – one reviewer per server, set by its administrators

At the browser access of a server (ADR 0079) the reviewer identity, its Ed25519 key, the coverage
snapshot and the sync with the central DB live in the configuration folder of the node, i.e. they
belong to the machine, not to the person who signed in. Until now anybody who could work on a case
could set or replace them. Decision (review finding N7, option A): **one node-wide reviewer**;
`POST api/verification/reviewer`, `api/verification/coverage` and `api/verification/sync` are only
for the server's administrators (`403 admin_only` otherwise). Checks themselves (start, answer,
finish) stay with everybody who may work on the case and are signed by the node's reviewer. A
reviewer identity per person is a separate design question and not part of this change. The
desktop programs (one person, own configuration folder) are unchanged.
