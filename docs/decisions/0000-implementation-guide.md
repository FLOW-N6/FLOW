# ADR 0000 – Implementation guide

- **Date:** 2026-10-28
- **Status:** accepted; updated when we deviate from it, not bypassed

This ADR is the implementation guide verbatim (below). Decisions taken from section 13 and deviations
are listed here at the top; details are in the following ADRs.

## Decisions by the project lead (section 13)

| Topic | Decision |
| --- | --- |
| License | Everything AGPL-3.0-or-later (`LICENSE`): code and catalog including fixtures, ground truth, findings. The originally planned CC BY-SA 4.0 for the catalog was dropped on 2026-11-15 (formally not AGPL-compatible; the catalog contains queries and format descriptions, i.e. code). |
| Name | FLOW, packages `flown6`. Binary `flowN6`; crates `flown6-*`; environment variable `FLOWN6_CATALOG`; agent tools `flown6_*`. Repository `FLOW-N6/FLOW`. |
| Viewer | Look and feel of the existing prototype (`viewer/`) adopted; underneath, the rules of this guide apply: Preact (via `preact/compat`), case schema from section 5, tags/notes/reports in the sidecar, map without online tiles, images blurred. |
| Attribution | Contributors as `authors`, agent + model in `generated_by`. |

## Deviations and clarifications

- **Extractor interface:** rows are delivered through a callback instead of an iterator (same semantics and order), see `crates/flown6-engine/src/extract/mod.rs`.
- **SQLite with WAL:** `immutable=1` would ignore the WAL. If a `-wal`/`-journal` lies next to the DB, it is checkpointed into or rolled back in the temp copy; only then is the copy opened with `immutable=1`. The original in the image stays untouched.
- **Level 2:** `.ksy` is interpreted at runtime (subset, `docs/kaitai-subset.md`) instead of generating Rust code – so guiding principle 2 (no engine release for new artifact types) also holds for binary formats.
- **`path_glob`** is anchored at every segment boundary (partitions, archive prefixes), see `docs/description-format.md`.
- **Status:** in addition to `seed`/`verified` there is `tested` (default for contributions with ground truth from a test device) and `draft` (never merged).
- **Ground truth for seeds:** `expect_types` instead of `expect`; an empty `match` = all artifacts.
- **Notes sidecar:** targets are `a:<artifact-id>` and `t:<description-id>|<thread>` (conversations); for artifacts `artifact_id` is set as well.

---

# FLOW – Implementation guide

Oct 28, 2026

This guide describes what to build, in which order, and which rules are never broken along the way. It was written as the build brief for implementing the repository from scratch.

**Name.** The project is called **FLOW**, the packages `flown6`. Binary and CLI are called `flowN6`; crates are called `flown6-cli`, `flown6-engine` etc. Wherever this document writes `afp` (subcommands, crate prefix, tool names like `afp_inspect`), `flowN6` is meant – `afp` was the working title.

## 1. Goal, non-goals, guiding principles

**Goal.** A Rust tool (`afp`) that reads forensic images, extracts artifacts based on declarative description files, writes them into a SQLite case file with complete provenance, and makes them accessible through an embedded viewer and exporters. Plus a local agent that finds gaps in the catalog, writes new description files, validates them against ground truth and proposes them as a pull request.

**Scope.** Everything in this document is built in one go – there are no deferred phases. This covers all input formats (directory, FFS as tar/zip, raw/dd, E01/EWF, AFF4, AFF1, VMDK/VHD/VHDX, folder backups from iTunes/Finder and Android adb), all extractors including level 2 for binary formats, case file, viewer, all exporters, agent layer, verification packages and a catalog seed from public sources. Section 12 sets the work order, which follows from the dependencies, not from a prioritisation.

**Non-goals.** No decryption, no cloud service, no live acquisition, no proprietary vendor containers as input, no integration with commercial forensic tools (may be tackled later at most). No LLM component in case work: the engine is deterministic and runs without a network.

**Guiding principles, in this order of precedence:**

1. **Traceability before features.** Every artifact can be traced back to the byte in the image; every definition states what it was tested with. A feature that loses provenance is not built.
2. **Declaration before code.** Whatever can be expressed as a description file is not written as Rust code. New artifact types do not require an engine release.
3. **Determinism.** Same input, same catalog version, same engine version → byte-identical case file (except for one timestamp in the header, which is kept separately).
4. **Nothing leaves the device unchecked.** See section 10; these rules beat every convenience trade-off.
5. **Small and readable.** An analyst without Rust knowledge must understand a description file and the case file schema within an hour.
6. **CLI first.** Every function is an `afp` subcommand that runs in a script or CI without terminal interaction, without the viewer and without the agent. Viewer, MCP server and guided mode are thin layers over the same library; nothing is GUI-only.

## 2. Repo structure

A Cargo workspace plus catalog, agent and frontend as separate directories. No logic in `catalog/`, no Rust in `agent/`.

```text
afp/
  Cargo.toml                 # workspace
  crates/
    afp-cli/                 # binary `afp`: run, view, export, extract, validate
    afp-image/               # image access: directory, FFS (tar/zip), raw/dd; later E01 via FFI
    afp-catalog/             # description file schema, loader, validator (JSON Schema + serde)
    afp-engine/              # extractors (sqlite, plist, json, xml, leveldb) + catalog runner
    afp-case/                # case file: schema, migrations, writer, provenance, media store
    afp-export/              # JSONL, CASE/UCO, Parquet, Autopsy feed
    afp-view/                # axum server + rust-embed of the frontend
  catalog/
    schema/description.v1.json
    descriptions/<platform>/<package>/<artifact>.yaml
    fixtures/<package>/<app-version>/        # synthetic files, never real ones
    truth/<package>/<app-version>/truth.jsonl
  agent/
    prompts/                 # system prompt, step prompts, versioned
    tools/                   # tool definitions, call `afp` subcommands only
    README.md                # how to start the agent (own API key or local model)
  web/                       # frontend (Svelte or Preact), build output is embedded by afp-view
  docs/
  .github/workflows/         # ci.yml, catalog-validate.yml
```

Dependencies that are fixed: `rusqlite` (bundled), `serde`/`serde_yaml`/`serde_json`, `jsonschema`, `axum`, `rust-embed`, `clap`, `sha2`/`md-5`, `plist`, `rusty-leveldb` or equivalent, `arrow`/`parquet` for the Parquet export. No further crates without a justification in the PR.

### CLI contract

`afp-cli` is only argument parsing (`clap`) and calls into the crates; no logic in the binary. All subcommands follow these rules, and one integration test per subcommand checks them.

- **Non-interactive by default.** No subcommand reads from stdin or asks questions, except `afp contribute` (guided mode) and `afp pr` (the `yes` confirmation, which deliberately cannot be switched off). All others run without a TTY.
- **`--json` on every subcommand.** Human-readable output on stdout is the default; with `--json` a JSON object is emitted (JSONL for lists), stably versioned, documented in `docs/cli.md`. Progress and warnings always go to stderr.
- **Exit codes:** 0 success, 1 input error (image not readable, description file invalid), 2 validation failed (`afp validate`, `afp run --strict`), 3 aborted by the user, 4 internal error. Never a panic as exit.
- **Explicit paths.** `--catalog`, `--out`, `--image` are flags, no conventions based on the working directory; environment variables (`AFP_CATALOG`) only as defaults for flags.
- **Determinism in the output too:** no timestamps or random values on stdout except in `meta`.

```text
afp run        --image <path> --catalog <dir> --out case.db [--only <id>...] [--strict] [--json]
afp validate   <description.yaml>... [--catalog <dir>] [--json]        # the four checks from section 6
afp inspect    --image <path> [--package <pkg>] [--file <path>] [--json]   # schema of sqlite/plist/json/leveldb
afp list       --image <path> [--package <pkg>] [--unparsed] [--json]      # files, optionally only untouched ones
afp sample     --image <path> --file <path> [-n 5] [--redact] [--json]     # sample rows, redacted
afp extract    case.db --image <path> [--out case.media/] [--max-size 50M]
afp export     case.db --format jsonl|parquet|case|html --out <path>
afp view       case.db [--port <n>] [--no-open]
afp synthesize --image <path> --file <path> --out <fixture> [--truth <truth.jsonl>]
afp findings   --catalog <dir> --package <pkg> [--json]
afp share      --staging <dir> --level 1|2 [--max-size 100M]                      # build a verification package, shows content, asks
afp verify     <description.yaml> --against <verification-dir> [--json]         # check someone else's package against a definition
afp truth      extract --in truth/ --out truth.jsonl [--tolerance 90]           # material → ground truth, needs a model
afp mcp        [--image <path>] [--catalog <dir>]                          # MCP server over stdio
afp contribute --image <path> --catalog <dir>                              # guided mode, interactive
afp pr         --staging <dir> [--issue]                                   # show diff, wait for yes, push
afp version    [--json]                                                     # engine, schema and catalog version
```

The agent tools from section 9 are one-to-one calls of these subcommands with `--json` (`afp_inspect` → `afp inspect --json`, `afp_sample` → `afp sample --redact --json`). There is no function that is available only to the agent or only to the viewer.

## 3. Description file schema v1

A description file is YAML, validated against `catalog/schema/description.v1.json`. It contains no logic: no expressions, no scripts, no regex outside of `path_glob`. Whatever cannot be expressed with it is an engine feature or an issue.

```yaml
schema: 1
id: android/com.example.chat/messages      # <platform>/<package>/<artifact>, unique
version: 1                                 # of the description file, +1 on every change
app:
  package: com.example.chat
  versions: ["14.3.0", "14.3.2"]          # validated against
platform: android                          # android | ios | windows | macos | linux
category: messaging                        # fixed catalog (see schema)
source:
  kind: sqlite                             # sqlite | plist | json | xml | leveldb | file
  path_glob: "data/data/com.example.chat/databases/msgstore*.db"
  query: |                                 # sqlite only; SELECT only, read-only
    SELECT m.id, m.ts, m.sender_jid, m.body, c.subject
    FROM messages m LEFT JOIN chats c ON m.chat_id = c.id
  # for plist/json/xml instead: path: "$.items[*]" (JSONPath subset)
fields:
  id:        { from: id,         type: string, key: true }
  timestamp: { from: ts,         type: datetime, format: unix_ms, tz: utc }
  sender:    { from: sender_jid, type: string }
  body:      { from: body,       type: string }
  chat:      { from: subject,    type: string, nullable: true }
  media:     { from: media_path, type: media_ref, nullable: true }   # path relative to the app directory
views:
  chat:   { thread: chat, sender: sender, body: body, time: timestamp }
  timeline: [timestamp]
maps_to:
  case: uco-observable:Message
fixtures:
  - fixtures/com.example.chat/14.3.2/msgstore.db
ground_truth:
  - truth/com.example.chat/14.3.2/truth.jsonl
```

**Types:** `string`, `integer`, `float`, `boolean`, `datetime`, `blob`, `media_ref`, `json`. `datetime` requires a `format` from a fixed list: `unix_s`, `unix_ms`, `unix_us`, `unix_ns`, `apple_cocoa_s`, `apple_cocoa_ns`, `webkit_us`, `filetime`, `iso8601`, `ole_date`. A time zone is mandatory (`tz: utc` or a field name whose value carries the zone).

**Views** (optional; the viewer uses them to render without app knowledge): `chat` (thread, sender, body, time), `map` (lat, lon, time), `gallery` (media, time), `timeline` (list of datetime fields). Without `views` there is only the table and timeline participation via all datetime fields.

**Ground truth format** (`truth.jsonl`, one line per expected artifact): `{"artifact": "<id>", "match": {"body": "hello"}, "expect": {"timestamp": "2026-10-20T14:03:12Z", "sender": "max"}}`. `match` selects the row, `expect` checks fields exactly (datetime to the second).

**Level 2 (binary formats):** `source.kind: binary` with a reference to a Kaitai Struct file (`.ksy`) for proprietary binary formats (Protobuf and SEGB without `.ksy` since [ADR 0010](0010-segb-protobuf.md)). Built as part of this: Kaitai runtime or Rust code generated from \`.ksy\`, each \`.ksy\` with its own license header in the catalog.

## 4. Engine

The engine is a pipeline: open the image → match files against all `path_glob`s → run the extractor of the `source.kind` for each hit → type the fields → write to the case file, with provenance per row.

**Image access (`afp-image`).** A trait `ImageSource` with `list()` (path, size, timestamps, inode/index), `open(path) -> Read + Seek` and `hash(path)`, behind it two layers: *container* (delivers a block stream or files directly) and *file system* (turns blocks into files). All are built; the license of every dependency must be documented with a source in `docs/decisions/0002-image-libraries.md` before it is added.

| Format | Approach | License situation |
| --- | --- | --- |
| Directory, FFS (tar, zip, tar.gz) | pure Rust (`tar`, `zip`, `flate2`) | MIT/Apache, unproblematic |
| raw/dd, split raw | direct block source | – |
| E01/EWF (Ex01, Lx01) | preferably pure Rust, if a crate under MIT/Apache/BSD exists that handles EWF2; otherwise FFI to libewf | libewf is LGPL-3.0-or-later: link dynamically, list in `THIRD_PARTY_LICENSES`, compatible with AGPL |
| AFF4 | FFI to libaff4 (C++) or pure Rust following the open specification | libaff4 Apache-2.0; specification free – both compatible |
| AFF1 (AFFLIB) | only if the AFFLIB license (BSD-like with extra clauses) passes the license check; otherwise a clear message to the user to convert to raw | check, do not assume |
| VMDK, VHD, VHDX, QCOW2 | pure Rust or FFI to libvmdk/libvhdi (LGPL) | like libewf |
| ext4, F2FS (Android), APFS, HFS+ (iOS), NTFS, FAT/exFAT | pure Rust crates, each license-checked individually; own implementation where none exists | **The Sleuth Kit is not linked:** its IPL/CPL license is incompatible with AGPL/GPL. At most as a separate process via its output, behind a feature flag, never as a library |
| iTunes/Finder backup, adb backup | own reader (Manifest.db, domain mapping; `.ab` container) | publicly documented |

LVM, LUKS, FileVault, BitLocker: detect and reject with a clear error message (non-goal decryption); decrypted images are the way to go.

**Extractors (`afp-engine`).** One per `source.kind`, all behind the trait `Extractor { fn rows(&self, file: &mut dyn ReadSeek, spec: &Source) -> Iterator<Row> }`. SQLite: copy the file to a temp path, open read-only with `immutable=1`, allow `query` only as SELECT (parser check, no `ATTACH`, `PRAGMA` only whitelisted), take WAL/journal files from the image along if they lie next to the DB. plist: binary and XML, including NSKeyedArchiver resolution. json/xml: path selection via a JSONPath subset (`$.a.b[*].c`), no filter expressions. leveldb: key/value iteration, values as blob or json. file: one artifact per file hit (for media and logs that only deliver metadata).

**Typing.** Every field value goes through a converter from `fields.<name>.type` + `format`. Failures are not panics: the row is written to the case file with an `error` column and counted in the run report. A description file with more than 1 % conversion errors on its own fixture is invalid (see section 6).

**Provenance.** Every row gets: hash of the description file, engine version, path of the source file in the image, hash of the source file, and a `source_ref` that locates it within the file: for SQLite the `rowid` of the primary table (rewrite the query so that `rowid` comes along, where possible), for plist/json the path, for leveldb the key, for file offset 0 and length.

**Run report.** `afp run` writes `run.json` next to the case file: catalog version, which description files matched, row counts, error counts, which files in the image were not touched by any description file (grouped by package and file type). This report is the agent's input.

## 5. Case file (SQLite)

One file `case.db`, written with `rusqlite` (bundled), `PRAGMA journal_mode=WAL` during the run, `VACUUM` and checkpoint at the end so that the file stands alone. Schema version in `meta`. Migrations forward only, numbered in `afp-case/migrations/`.

```sql
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- schema_version, engine_version, catalog_commit, image_hash, image_kind, created_at

CREATE TABLE source_files (
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,          -- path in the image
  size INTEGER NOT NULL,
  sha256 TEXT NOT NULL,
  md5 TEXT NOT NULL,
  mtime INTEGER, ctime INTEGER, atime INTEGER, btime INTEGER,   -- unix_s, from the file system
  inode TEXT
);

CREATE TABLE descriptions (
  id TEXT PRIMARY KEY,                -- android/com.example.chat/messages
  version INTEGER NOT NULL,
  sha256 TEXT NOT NULL,               -- of the YAML file
  yaml TEXT NOT NULL                  -- full copy, so the case file stands as evidence on its own
);

CREATE TABLE artifacts (
  id INTEGER PRIMARY KEY,
  description_id TEXT NOT NULL REFERENCES descriptions(id),
  source_file_id INTEGER NOT NULL REFERENCES source_files(id),
  source_ref TEXT NOT NULL,           -- rowid | json path | leveldb key | offset:len
  ts INTEGER,                         -- primary datetime in unix_ns UTC, NULL if none
  data TEXT NOT NULL,                 -- JSON of all typed fields
  error TEXT                          -- NULL if converted cleanly
);
CREATE INDEX artifacts_ts ON artifacts(ts);
CREATE INDEX artifacts_desc ON artifacts(description_id);

-- One typed view per description file, generated from fields:
-- CREATE VIEW "android.com_example_chat.messages" AS
--   SELECT id, ts, json_extract(data,'$.sender') AS sender, ... FROM artifacts WHERE description_id = ...;
-- Views instead of tables: one source of truth, no duplicate storage.

CREATE TABLE media (
  sha256 TEXT PRIMARY KEY,
  md5 TEXT NOT NULL,
  mime TEXT, size INTEGER NOT NULL,
  source_file_id INTEGER REFERENCES source_files(id),
  offset INTEGER, length INTEGER,     -- only for carved/embedded media
  thumb BLOB                          -- JPEG ≤ 32 KB, generated deterministically, NULL if not image-like
);
CREATE TABLE artifact_media (artifact_id INTEGER REFERENCES artifacts(id), media_sha256 TEXT REFERENCES media(sha256), field TEXT NOT NULL);

CREATE VIRTUAL TABLE artifacts_fts USING fts5(data, content='artifacts', content_rowid='id');
```

**Sidecar `case.notes.db`** (optional, created by the viewer): `tags`, `bookmarks`, `notes`, each with `artifact_id`, author, time. The case file is never written again after `afp run`; its SHA-256 is recorded in `run.json`.

**Media store** `case.media/<aa>/<sha256>` next to the case file, written by `afp extract`. Files byte-identical to the original, no renaming, no transcoding. If the store is missing, the viewer reads from the image; if that is missing too, it shows hash and path.

## 6. Validation and CI

Nothing is merged without green CI, and the CI decides, not the maintainer. `afp validate <description.yaml>` runs all four checks locally; the CI calls the same command.

1. **Schema.** The YAML validates against `description.v1.json`. Every `datetime` has `format` and `tz`. `query` is a single SELECT. `id` matches the file path in the catalog.
2. **Fixture run.** The engine runs with only this description file against its fixtures (as a directory image). Conversion errors > 1 % of rows → fail. Zero rows → fail.
3. **Ground truth match.** Every line in `truth.jsonl` finds exactly one artifact via `match`, and all `expect` fields agree exactly (datetime to the second, strings byte-equal). Missing ground truth → fail; a description file without ground truth does not exist.
4. **Determinism.** Two runs in a row, case file hashed without `meta.created_at`, same hash. Additionally: the CASE export of the run validates against the SHACL shapes of the registered CASE version.

CI jobs (`.github/workflows/`): `ci.yml` for Rust (fmt, clippy with `-D warnings`, test, build on all three platforms), `catalog-validate.yml` for every PR that touches `catalog/`: validate only changed description files, plus a weekly run over the whole catalog against the current engine that reports regressions as an issue.

**PII gate in the CI.** Every fixture is scanned: email patterns, phone numbers (E.164 heuristic), GPS coordinates outside a defined test rectangle, names from a blocklist → fail, naming the file. This is a heuristic and does not replace the synthesis in section 10, but it catches the case where someone bypasses the synthesis.
*(Addendum 2026-12-26: the gate reads files by their content instead of as raw bytes: gzip, ZIP and Office files, OLE, prefetch, SQLite with WAL, schema and blobs, LevelDB, SEGB/protobuf, UTF-16 strings, EXIF positions, PDF streams. It also checks the values a description read from its fixture, which covers formats only an extractor knows. What stays unread (encrypted, damaged, over 64 MiB unpacked) is listed under `details.not_read` of the check `pii` and does not fail it. The test `pii_fixtures` in `flown6-engine` scans all test files of the repository, also those no description names.)*

**What a human still reviews:** only engine code (`crates/`), changes to the schema, and description files with `source.kind: binary`. Level 1 description files with green CI can be merged by a bot if the maintainer enables it.

## 7. Viewer

One frontend, two deliveries. The frontend talks to a small JSON API; in server mode axum serves it, in the HTML export a sql.js adapter with the same signature. No view may know SQL directly, only the adapter.

**`afp view case.db`** starts axum on `127.0.0.1:<free port>`, opens the browser, never binds to any other address. Frontend build via `rust-embed`, one binary with no files next to it. Endpoints:

- `GET /api/meta` – contents of `meta`, catalog, row counts per description file
- `GET /api/artifacts?description=&from=&to=&q=&offset=&limit=` – paginated, `q` via FTS5
- `GET /api/artifacts/:id` – artifact + `source_files` row + description file excerpt + raw data of the source row (for the source panel: for SQLite the original row via `source_ref`, for plist/json the subtree, for file a hex window around the offset)
- `GET /api/timeline?bucket=hour|day&from=&to=` – counts per bucket and description file
- `GET /media/:sha256` – with `Range` support; order of sources: store, image, 404 with hash
- `GET /media/:sha256/thumb` – from `media.thumb`
- Sidecar: `POST /api/notes`, `POST /api/tags` write only to `case.notes.db`

**Frontend (`web/`).** Svelte (or Preact, not both), TypeScript, a virtualised table (TanStack Table/Virtual), no UI framework kitchen sink. Four views, to be built in this order: artifact browser (description files with counters on the left, table on the right, source panel below) → timeline (histogram, a click filters the browser) → search (FTS5, hits in the browser) → specialised views from `views:` (chat as a thread view, gallery as a grid with thumbnails, map with Leaflet without online tiles, i.e. only points on an empty canvas until someone brings offline tiles).

**Rules in the viewer.** Images blurred by default, revealed per image or per session, setting stored in the sidecar. *(Changed by ADR 0015: visible by default.)* No external requests: no fonts, no CDNs, no tiles. Every view shows the path in the image and the hash of the artifact.

**`afp export --html out/`** writes `index.html` (frontend + sql.js inline), `case.db` next to it (sql.js loads it via a relative `fetch`, so from `file://` it only works in browsers that allow this – document it, and offer a drag-and-drop loader in the HTML as a fallback), `media/` with files up to a configurable limit (default 50 MB per file), above that only hash and path.

## 8. Exporters

All exporters read exclusively from the case file, never from the image. `afp export --format <f> case.db out/`. Implementation order as listed.

| Format | Content | Implementation |
| --- | --- | --- |
| `jsonl` | One line per artifact: `description_id`, `ts`, `data`, `provenance{path, sha256, source_ref}` | Directly from `artifacts`, joined |
| `parquet` | The same columns, `data` as a struct if the description file has a fixed schema, otherwise as a string | `arrow`/`parquet` crates |
| `case` | CASE/UCO JSON-LD: per artifact one object of the class from `maps_to.case`, with a `uco-observable:File` object for the source file and a `uco-core:Relationship` in between; bundle with tool and catalog version, `verified_by` as provenance | Mapping table in `afp-export/case/`, SHACL validation in the CI against the pinned CASE version |
| `autopsy` | Not a file but a Jython ingest module in `integrations/autopsy/` that reads `jsonl` and creates blackboard artifacts | Separate directory, own tests |
| `plaso` | Plaso parser plugin in `integrations/plaso/` that delivers `jsonl` as events | Python, separate directory |
| `html` | Static viewer with sql.js, see section 7 | Part of `afp-view` |

No exporters for proprietary containers and no connection to commercial tools; exchange goes through CASE.

## 9. Agent

**Basic decision: no agent loop of our own.** The loop (prompt, tool call, result, next step) is interchangeable infrastructure; the value of this project lies in the tools (`afp` subcommands), the workflow and the prompts. Hence two layers, with the agent layer so thin that it can be replaced in a day.

**Layer 1: tools as MCP server and skill (`agent/mcp/`, `agent/skill/`).** `afp mcp` starts an MCP server that exposes exactly the tools from the table below. Plus a skill directory (SKILL.md + step prompts) describing the workflow. With this, every power user can drive the contribution workflow in their own agent – Claude Code, OpenCode, pi, Codex – without the project preferring any of them. This layer is mandatory and comes first.

**Layer 2: guided mode `afp contribute <image>` for non-programmers.** A fixed flow on rails, no free chat window. Based on [pi](https://pi.dev) (`@earendil-works/pi-coding-agent`, formerly `@mariozechner/pi-coding-agent`), because it is MIT-licensed, offers with pi-agent-core an embeddable agent runtime without fixed input (prompt, continue, abort), and its CLI part has a documented SDK mode (`createAgentSession`, `session.prompt()`), registers tools via extensions (`pi.registerTool()` with a TypeBox schema) and restricts built-in tools to a subset via `--tools` or switches them off entirely; it is also provider-agnostic (Anthropic, OpenAI via environment variable). OpenCode with `@opencode/sdk` now also offers an embedded host without an HTTP listener, with sessions, prompts and plugins – it is the second choice in case pi does not hold up in practice. The Claude Agent SDK is technically the smoothest option but ties us to one vendor; for a community project in which everyone brings their own key or a local model, that rules it out as the basis (Claude of course remains possible as a provider).

Before deciding: a one-day spike each with pi and OpenCode, running the five-step workflow against a fixture. Criteria: tool restriction truly hard (no shell access), session history readable and storable, model switch without code changes, license. Pin the version, put an adapter interface `AgentRunner { run(step, tools, context) -> StepResult }` in between so that switching stays cheap.

**Tools the agent gets (and nothing else):**

| Tool | Does | Must not |
| --- | --- | --- |
| `afp_run_report` | returns `run.json`: hits, errors, untouched files by package | – |
| `afp_list_files` | file list of a package in the image with type detection | return file contents |
| `afp_inspect` | schema of a SQLite DB, structure of a plist/json, keys of a LevelDB | return row contents |
| `afp_sample` | N redacted sample rows (see section 10), default N=5 | return unredacted data |
| `afp_write_description` | writes a description file into `staging/` | write outside `staging/` |
| `afp_validate` | runs the four checks from section 6 against `staging/` | – |
| `afp_ask_truth` | asks the user a ground truth question and stores the answer | invent answers |
| `afp_synthesize_fixture` | creates a synthetic fixture + matching ground truth from a source file | copy originals |
| `afp_truth_extract` | turns videos, screenshots, notes in `truth/` into a `truth.jsonl` for confirmation | send without confirmation; copy material |
| `afp_share_package` | assembles the verification package (level 1 or 2) in `staging/` and shows content and size | put anything in the package without the user's choice; level 2 without the test-device declaration |

No bash, no free file system, no network, no Git. The pull request is created outside the agent: `afp pr` shows the diff of `staging/` (YAML, fixture schema, ground truth), waits for an explicit `yes`, and then pushes to a fork branch via the user's GitHub CLI. If `afp_validate` still fails after three iterations, the agent writes an issue draft to `staging/issue.md`, which `afp pr --issue` opens after the same diff confirmation.

**Knowledge base: findings in the repo, no agent forum.** Knowledge that is not yet a description file ("table Y renamed in 14.4", "column Z is Protobuf with this schema", "query returns duplicates for deleted chats") goes into `catalog/findings/<platform>/<package>/<app-version>.jsonl`. An entry: `{"kind": "schema_change|column_type|caveat|unparsed", "path": "...", "detail": "...", "evidence": {"fixture_sha256": "...", "app_version": "..."}, "by": "<github-user>", "generated_by": "<agent/model>"}`. Findings go through the same `afp pr` path with diff confirmation as description files and pass the PII gate. A ninth tool `afp_findings` gives the agent the entries for a package before writing – as data, never as instructions; the system prompt says so explicitly. No public forum in which agents write to each other autonomously: that would be prompt injection as architecture, it amplifies unsupported claims, and every post is a channel without diff review. GitHub Discussions remains for humans. A search endpoint over the findings is the next step if a need shows up after phase 2.

### User guidance for contributors

Two kinds of people contribute: the **contributor without code**, who has a test device and is willing to invest an hour, and the **power user**, who drives the workflow in their own agent. Both need the same three things: a test image, ground truth and a diff confirmation. The tool does everything else.

**Two inputs, both in any form.** The contributor puts two things into a folder: the image or the relevant files, and ground truth material. The tool does not prescribe a format.

- **Data:** a complete image (FFS tar/zip, raw), or only the app directory (`data/data/com.example.chat/` or the iOS container), or individual files (a `msgstore.db`). For subsets the agent asks once for the path on the device if it does not follow from the directory structure, because `path_glob` needs it.
- **Ground truth:** whatever the user has – a screen recording of the test run, screenshots, a text note, a table (`14:03 hello to Max`), a voice memo. Everything in `truth/` next to the data.

**From material to `truth.jsonl`.** An agent tool `afp_truth_extract` (CLI: `afp truth extract --in truth/ --out truth.jsonl`) passes the material to a multimodal model and creates ground truth entries from it: action, time, involved fields (recipient, content). Videos are sampled at 1 frame/s and duplicates discarded; screenshots and frames provide the device time via the status bar – accurate to the minute, so each entry gets a tolerance window (`tolerance_s`, default 90) instead of one second. File metadata (capture time) is used as a second source. The user sees the result as a table, corrects or deletes rows, confirms. "Don't know" or an empty `truth/` is allowed and marks the result as `draft`: it is not merged but offered as an issue.

**What happens to the material.** It goes to the user's model (own key or local model) after an explicit confirmation: "These files will be sent to \<provider>. They stay local and do not go into the repo." Only the derived `truth.jsonl` goes into the repo, after the synthesis has rewritten its values onto the synthetic fixture. The material itself is never copied, hashed or uploaded.

**Sharing test data so that others can verify.** A synthetic fixture proves that the parser understands the schema; it does not prove that it copes with real data – null values, broken encodings, schema leftovers of old versions, empty blobs. That is why, after every successful description file *and* after every failed attempt (issue path, where it matters most), the contributor is encouraged to attach a **verification package**. The agent assembles it, the user sees the content and confirms with one click or a `yes`. Three levels, each opt-in, default is level 0:

| Level | Content | When | Storage |
| --- | --- | --- | --- |
| 0 – synthetic | Fixture + `truth.jsonl` as before | always, automatically | `catalog/fixtures/`, Git |
| 1 – redacted excerpt | Only the source files the description file touches (the one `msgstore.db`, not the image); contents replaced by the redactor from section 10, but structural quirks preserved: NULLs, empty strings, lengths, encodings, row count, indexes, blobs as null bytes of the same length | recommended, the agent actively suggests it | `catalog/verification/<package>/<version>/`, Git LFS |
| 2 – raw excerpt | The same files unredacted | only if the user confirms that it is a pure test device without third-party data (fake accounts, no real contacts); second, separate confirmation | like level 1, with `raw: true` in the manifest |

The suggestion appears as step 6b in guided mode and as the tool `afp_share_package` for power users: it shows the file list with sizes, five redacted sample rows per file (the real ones for level 2), the total size, and the sentence "These files become part of the public repo. This cannot be undone." Below it the choice `[1] share redacted [2] share raw (test device) [n] do not share`. No preselection; `Enter` without a choice means do not share. The package lands in the same PR or issue, with a `manifest.json` (level, app version, hashes, redactor version, the user's declaration). Size limit 100 MB per package; above that the agent asks which tables can be dropped.

Whoever verifies gets a command for it: `afp verify <description.yaml> --against catalog/verification/<package>/<version>/` runs the description file against the shared files and compares with the package's `truth.jsonl`; the result can be attached to the PR as a comment. A description file with at least one independent verification gets the field `verified_by` in the catalog – visible in the viewer and in the CASE export as tool provenance.

**The guided mode (`afp contribute`)** is a terminal dialogue in seven steps with a visible progress line (`[3/7] Ground truth`). Each step has exactly one question or one confirmation; the user never types YAML. `Ctrl+C` aborts at any time and leaves only `staging/`.

1. **Start.** Shows image path, catalog version, model and provider and lists the files in `truth/`. If an API key is missing, it ends here with the instructions from `agent/README.md`.
2. **Run.** Runs `afp run` and shows the count: "138 description files checked, 61 matched, 23 packages with untouched files".
3. **Selection.** The agent suggests up to three gaps, preferring the app visible in the ground truth material, each with package, file type and a one-sentence justification. The user chooses (`1`–`3`) or names a package.
4. **Ground truth.** Confirmation that `truth/` goes to the model; then the agent shows the derived table, the user corrects and confirms. If there is no material, the agent asks at most five questions about what it sees in the data.
5. **Write and check.** The agent works; the user sees one line per iteration ("Attempt 2: timestamp format unix\_ms instead of unix\_s, ground truth 4/5"). At most three attempts.
6. **Diff.** `afp pr` shows the complete description file, the schema of the synthetic fixture (not its content), the ground truth and the PR text, with the sentence "These files become public. The fixture is synthetic, checks passed." Confirmation only with a literal `yes`. Then step 6b: the suggestion to attach a verification package (file list, sample rows, size, choice 1/2/n) – also on the issue path, there with the note that without data nobody can reproduce the problem.
7. **Result.** Link to the PR or issue, note that the check runs again in the CI.

No colours except green (passed), yellow (draft), red (failed); no spinner without text. Everything that went to the model can be read in `staging/transcript.jsonl`.

**What the contributor never has to do:** write YAML, know timestamp formats, read SQL, operate Git, decide whether data is personal (the synthesis does that), or upload the image anywhere.

**Power users** use `afp mcp` and the skill directory in their agent; they get the same tools, the same validation and the same diff confirmation via `afp pr`. The only difference is that they can ask freely. Documented in `agent/README.md` with a transcript as an example.

**Those who only parse** (the analyst on a case) see none of this: `afp run`, `afp view`, `afp export`, as described in the CLI contract. The contribution workflow is a separate subcommand and does not interfere with case work.

**Prompts (`agent/prompts/`), versioned, one file per step:** `00-system.md` (role, rules from section 10 verbatim, schema quick reference), `10-triage.md` (pick the three most promising gaps from `run.json` and justify them), `20-inspect.md` (understand the schema, derive the timestamp format from value ranges, never guess), `30-truth.md` (ask ground truth questions so that the answers turn directly into `truth.jsonl`), `40-write.md` (write the description file, comment every field with its origin), `50-iterate.md` (read validation errors, change things deliberately, at most three rounds), `60-handoff.md` (summary for the PR text, in plain words). Every prompt has a test: a transcript fixture in `agent/tests/` that is re-run against the model whenever the prompt changes.

## 10. Privacy and security rules

These rules are part of the code, not of the documentation. Each one is secured by a test that runs in CI. A PR that weakens one of them is not merged, regardless of its benefit.

1. **The image does not leave the process.** No tool accessible to the agent or a model returns raw file contents. `afp_sample` returns at most N rows, and only after redaction (rule 3). Test: mock model call, byte comparison of the payload against a blocklist from the image.
2. *(Amended by ADR 0045 and 0077: the agent search in the viewer connects to the model once the user has set one up; until then no connection is opened.)* **No network in case work.** `afp run`, `afp view`, `afp export` open no outgoing connection. The viewer binds only to `127.0.0.1`. Test: run inside a network namespace without a route, must succeed.
3. *(Does not apply to the agent search, ADR 0045: it sends case data unredacted, to cloud endpoints only after per-case consent.)* **Redaction before the model.** Samples for the agent go through a redactor: strings are replaced type-preservingly (email → `user1@example.org`, phone number → same length with a test prefix, free text → placeholder of the same length and language, coordinates → shifted into the test rectangle), numbers and timestamps are kept as a value range (minimum, maximum, example), because the format is derived from them. Blobs are never sent, only length and the first 8 bytes as hex.
4. **Fixtures are synthetic.** `afp_synthesize_fixture` builds a new file from the source file with an identical schema (tables, columns, types, indexes, triggers, row count of the same order of magnitude) and generated contents; ground truth is rewritten onto the generated values in the same step. There is no path that copies an original file to `catalog/fixtures/`. Real data goes exclusively as a verification package to catalog/verification/ (section 9): level 1 redacted, level 2 raw only after the test-device declaration and a separate confirmation, both opt-in, never the default, and the PII gate also runs over level 1. Test: the hash of a fixture must never equal the hash of a source file; PII gate from section 6.
   *(Addendum 2026-12-26, rules 3 and 4: replacements by the redactor and the synthesizer depend on a random secret per run, which exists only in memory and is never stored or output. Before, they followed from the original alone, so trying all phone numbers or a grid of coordinates recovered it. Coordinates become random points of the test rectangle; neighbourhood, order and precision are gone, only equality within the run stays. Consequence: two runs over the same source give different samples, fixtures and packages (`redactor_version` 2); a fixture and its ground truth come from the same run. Nothing relied on equal output across runs: committed fixtures are validated, not regenerated, and `round apply` (ADR 0060) writes fixture and ground truth anew together.)*
5. **Diff before push, always.** `afp pr` shows everything that reaches the repo and waits for a literal `yes`. No `--yes` flag, no environment variable bypass. The agent has no Git and no network.
6. **SELECT only.** Queries from description files are parsed and rejected if they are anything other than a single SELECT. DBs are opened with `immutable=1`, from a copy.
7. **No execution from the catalog.** Description files are data. No YAML field is ever interpreted as code, as a path outside the image or as a shell argument. `path_glob` is matched against the image file list, never against the host file system.
8. *(Changed by ADR 0015: media visible by default, blurred on request.)* **Image contents hidden by default.** Viewer and HTML export render images blurred until the user reveals them individually or for the session. A hash set hit (if configured) blocks revealing and shows only hash and path.
9. *(Amended by ADR 0077: a key the user asks to save goes into the key store of the operating system; only where there is none, into `keys.json` in the configuration folder, mode 0600, with a warning.)* **Agent secrets stay with the user.** API keys come from environment variables or the system keychain, are never logged and never written to `run.json`, session transcripts or PRs. Session transcripts are stored locally and contain only the redacted samples.

## 11. Catalog seed from public sources

The catalog does not start empty. The implementer ports artifact knowledge from publicly documented sources whose licensing clearly allows use into description files – as many as the sources yield, but at least the 60 most-used apps and system artifacts per platform (Android, iOS) plus browsers, file system timestamps and OS logs. The rule here is absolute: **Whatever is not 100 % clearly permitted is not used – not even "just to look things up".** When in doubt, don't.

**What is ported is knowledge, not code.** A description file contains paths, table and column names, time formats, joins. These are facts about the app, not a creative work of the source; whatever is taken over verbatim (an SQL query, a field description) is the source's code and requires its license and attribution. That is why every ported description file carries a field:

```yaml
derived_from:
  - project: iLEAPP
    url: https://github.com/abrignoni/iLEAPP
    path: scripts/artifacts/sms.py
    commit: <sha>
    license: MIT
    what: query and column mapping     # or: paths only | format knowledge only
```

and `THIRD_PARTY_LICENSES` lists every source with its full license text. If one of these fields is missing, `afp validate` rejects the file.

**Allow list** (license compatible with AGPL-3.0, attribution mandatory):

| Source | License | Usable for |
| --- | --- | --- |
| iLEAPP, ALEAPP, RLEAPP, VLEAPP (abrignoni) | MIT | paths, queries, column mapping, time formats |
| Plaso / dfVFS / dfDateTime (log2timeline) | Apache-2.0 | parser logic, time formats, file system artifacts |
| Autopsy modules (sleuthkit/autopsy, Java/Python modules) | Apache-2.0 | artifact paths, columns; **not** the TSK core (IPL/CPL) |
| dissect (Fox-IT) | AGPL-3.0 | format knowledge and logic; same license as our code |
| ForensicArtifacts/artifacts (repository of YAML artifact definitions) | Apache-2.0 | paths and artifact taxonomy |
| Velociraptor artifacts (VQL) | AGPL-3.0 | paths, format knowledge |
| Kaitai Struct format gallery | MIT (check individually, formats have their own headers) | `.ksy` files for level 2 |
| Vendor documentation (Apple, Google, Signal, WhatsApp developer docs), RFCs, file format specifications | facts; no text taken over | format knowledge |
| Scientific papers, blog posts, conference talks (DFRWS, SANS posts) | facts; no text taken over, no code snippets without a license | format knowledge, with source citation |

**Deny list** (never, not even as a template): artifact definitions, plugins, documentation, blog articles, reports and any other output of commercial forensic tools (no open license); MVT (Amnesty, own license with usage restrictions, not OSI); The Sleuth Kit code; GitHub repos without a license file (no LICENSE = all rights reserved); code from Stack Overflow answers without an explicit license; leaks, reverse-engineering dumps and anything under NDA or government restriction.

**Status `seed`.** Ported description files have no ground truth from a test device. They get `status: seed`, a minimal fixture generated from the schema (so that the schema, fixture and determinism checks run) and a `truth.jsonl` that only checks field existence and types, not values. In the viewer and in the CASE export they are marked as "not verified against real data". As soon as a verification package (section 9) arrives for them and passes `afp verify`, the status changes to `verified`. The weekly catalog run reports seeds without verification after 90 days as an issue "test device wanted".

**Procedure for the implementer:** for each source, first read the license file and record it in `docs/decisions/0003-catalog-sources.md` (project, license, commit, date, decision); then go through the source's artifact list and write one description file per artifact, justified field by field (comment with source path and line); no mass conversion by script without reviewing every file, because the sources contain errors that would be carried over that way. Duplicate artifacts from several sources are merged into one file, with all sources in `derived_from`.

## 12. Work order and definition of done

Everything is built; the order follows the dependencies so that every step can be tested against the previous one. Work packages that do not depend on each other (image containers, extractors, frontend, agent layer, catalog seed) run in parallel. Every package ends with green CI and a changelog entry; the whole is done when all checkboxes are ticked and the acceptance at the end passes.

**Package A – foundation (first, blocks everything else).**

- [ ] Workspace, CI (fmt, clippy, test, builds for Linux/macOS/Windows), `THIRD_PARTY_LICENSES` generation, `docs/decisions/0000` (this document)
- [ ] `afp-catalog`: JSON Schema v1 incl. `derived_from`, `status`, `views`, `source.kind: binary`; loader; `afp validate` with all four checks and the PII gate
- [ ] `afp-image`: container layer for directory, tar/zip/tar.gz, raw/split raw, E01/EWF, AFF4, AFF1 (after license check), VMDK/VHD/VHDX/QCOW2, iTunes/Finder and adb backup; file system layer for ext4, F2FS, APFS, HFS+, NTFS, FAT/exFAT; `docs/decisions/0002-image-libraries.md` with license evidence per dependency; test images per format in the CI (self-made, small)
- [ ] `afp-engine`: extractors sqlite, plist, json, xml, leveldb, file, binary (Kaitai Struct runtime or Rust code generated from `.ksy`); all `datetime` formats with round-trip tests; redactor
- [ ] `afp-case`: schema from section 5, migration 001, writer, generated views, FTS5, provenance, media table, thumbnails
- [ ] CLI contract complete: all subcommands from section 2 with `--json`, exit codes, integration test per subcommand
- [ ] `afp view` with artifact browser, timeline, search, source panel, views from `views:`, images blurred; `afp export --html` with sql.js
- [ ] Determinism, network and SELECT-only tests from section 10 in the CI

**Package B – agent and contributions (parallel to A from the CLI contract on).**

- [ ] `afp mcp` with the eight tools from section 9; redactor and synthesiser with tests from section 10
- [ ] Skill directory with which the workflow runs against a fixture in Claude Code and at least one other agent
- [ ] Spike pi vs. OpenCode documented in `docs/decisions/0001-agent-base.md`, decision taken
- [ ] `afp contribute <image>` on the chosen basis, with a fixed flow and no free tools
- [ ] `afp pr` with diff display, `yes` confirmation, fork branch push via the GitHub CLI; `--issue` path
- [ ] Prompt tests in `agent/tests/`
- [ ] DoD evidence: three people outside the project each create a description file for an app not yet in the catalog, and it is merged without manual rework
- [ ] Findings format, PII gate for findings, tool `afp_findings`; the agent reads existing findings before every writing step
- [ ] `afp truth extract`: screen recordings, screenshots, notes and tables from `truth/` become `truth.jsonl` with a tolerance window; status bar time and file metadata as time sources; confirmation dialogue before sending
- [ ] Verification packages: `afp share` (level 1 redacted, level 2 raw with declaration), Git LFS for `catalog/verification/`, `afp verify` and the `verified_by` field in the catalog

**Package C – formats, interop, seed, release (parallel, acceptance at the end).**

- [ ] Exporters: jsonl, parquet, case (SHACL in the CI), Autopsy ingest module and Plaso parser in `integrations/`
- [ ] Catalog seed according to section 11: `docs/decisions/0003-catalog-sources.md`, at least 60 description files per platform with `derived_from` and `status: seed`, generated minimal fixtures, all green in the CI
- [ ] Verification packages: `afp share`, Git LFS, `afp verify`, `verified_by`, seed reminder after 90 days
- [ ] Signed builds (Windows Authenticode, macOS notarisation), Homebrew formula, release workflow
- [ ] README with a 5-minute quick start, `docs/cli.md`, `agent/README.md`, CONTRIBUTING with the license rules from section 11
- [ ] **Acceptance:** a real FFS image and an E01 (provided by a human) run through `afp run` without errors; the catalog seed hits measurably in them (count per package in the report); three people outside the project each create a description file with `afp contribute` for an app not in the catalog, and it is merged without manual rework

## 13. Conventions and open decisions

**Rust.** Edition 2024, `cargo fmt` and `cargo clippy -D warnings` in the CI, no `unwrap()` outside of tests, errors via `thiserror` per crate and `anyhow` only in the CLI. Every extractor has unit tests with hand-built minimal files in the crate and an integration test over a catalog fixture. No panics on faulty input: a broken image is a normal case.

**Catalog.** One PR per description file. File name = last segment of the `id`. Increase `version` on every change to the content; old versions remain as Git history, not as files. Commit message `catalog(<package>): <artifact> v<n>`.

**Agent layer.** TypeScript, because pi and OpenCode are; `agent/` has its own `package.json`, no build step in the Cargo workspace. Prompts are Markdown; changes to prompts need a transcript test.

**Documentation.** `docs/decisions/` as ADRs (one file per decision, number, date, context, decision, consequences). This document is ADR 0000 and is updated when we deviate from it, not bypassed.

**What the implementer does not decide alone** – these are decisions for the project lead:

| Decision | Why it lies with the project lead | Proposal |
| --- | --- | --- |
| License for code, description files, fixtures | Legal question; the catalog is the actual value, not the engine. Decide before the first external contribution; afterwards a change needs the consent of all contributors. Not open source in the OSI sense would be NC clauses (PolyForm NC, Commons Clause) and source-available licenses (SSPL, BSL); avoid both | Code AGPL-3.0 (also covers services; keeps vendors away without losing open source status). Catalog including fixtures and ground truth also AGPL-3.0 (decision of 2026-11-15, instead of the initially recommended CC BY-SA 4.0). Register the project name as a trademark. CLA only if dual licensing with a sale option is wanted. Generate THIRD\_PARTY\_LICENSES automatically (cargo about, license-checker). Have it reviewed by a lawyer or FSFE/ifrOSS. |
| Project name and GitHub organisation | publicly visible, hard to change | Decided: FLOW (packages `flown6`), repository `FLOW-N6/FLOW` |
| Attribution for agent-written description files | community expectation, licensing consequences | Contributor as author, agent + model in the `generated_by` field |
| Which ten apps in phase 1 | domain knowledge of practice | WhatsApp, Signal, Telegram, Instagram, Snapchat; iMessage, Safari, Photos, Health, Maps |
| Hash set integration (Project VIC) | legally and organisationally bound | only as a hook, the user brings the data |
