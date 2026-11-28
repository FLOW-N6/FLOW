# FLOW Identify

The agent finds gaps in the catalog, writes new description files, checks them against ground truth and
prepares a pull request. It runs **locally**, with **your** model (your own API key or a local
model) and gets only the `flown6_*` tools – no shell, no free file system, no network, no
Git. You submit the pull request yourself, after a literal `yes`.

Two ways:

| Who | How |
| --- | --- |
| Contributors without code | `flowN6 contribute --image <image> --catalog <catalog>` – guided mode, seven steps |
| Power users | `flowN6 mcp` + [`skill/SKILL.md`](skill/SKILL.md) in your own agent (Claude Code, OpenCode, pi, Codex) |

## Requirements

- `flowN6` (this repo, `cargo build --release`)
- Node.js ≥ 22.19 (runs the TypeScript files directly, no build step) and once
  `npm ci` in `agent/`
- a model, via environment variables:

| Variable | Meaning |
| --- | --- |
| `ANTHROPIC_API_KEY` | Anthropic; default model `claude-opus-5-5` |
| `OPENAI_API_KEY` | OpenAI; default model `gpt-4.1` |
| `FLOWN6_BASE_URL` | local OpenAI-compatible model, e.g. `http://localhost:11434/v1` (Ollama, llama.cpp, LM Studio) |
| `FLOWN6_API_KEY` | optional key for the local endpoint |
| `FLOWN6_PROVIDER` | `anthropic` \| `openai` \| `local` – only needed if several are set |
| `FLOWN6_MODEL` | another model of the same provider (switching models without code changes) |
| `FLOWN6_MAX_TOKENS` | output tokens per answer for the local model (default 32768; thinking models need a lot) |
| `FLOWN6_MODEL_CONTEXT` | context window of the model in tokens. `flowN6 contribute` asks an own server for it (LM Studio `/api/v0/models`, Ollama `/api/ps`, llama.cpp `/props`) and sets it; set it yourself if the server does not say. Without it an own server is assumed to have 32768, cloud models are not limited. A quarter of the window stays free for the answer, the rest minus the prompt is the budget for tool results (one result: a third of it). Below 16000 the search does not start |
| `FLOWN6_STEP_TIMEOUT_S` | time limit per runner step in seconds (default 3600); after that the step ends with `ok: false` |
| `FLOWN6_STEP_MAX_TOOL_CALLS` | at most this many tool calls per step (default 200) |
| `FLOWN6_STEP_MAX_TOOL_CHARS` | at most this many characters of tool results per step (default 240000 ≈ 60–100k tokens). The conversation is not compacted, so every result stays in every later request; beyond the budget the agent is told to deliver its result. With a known context window (`FLOWN6_MODEL_CONTEXT`) the budget follows from it; setting this variable overrides that |
| `FLOWN6_TOOL_RESULT_MAX` | largest tool result in characters that goes to the model and into the transcript (default 60000); `flown6_list_files` also returns at most 2000 entries |

For `flowN6 truth extract` (videos, screenshots) the model needs image input; for videos also
`ffmpeg` in the `PATH`.

Keys come only from the environment (or the keychain that your shell setup exports). They are never
logged and never written into `run.json`, `staging/transcript.jsonl` or PRs (rule 9).

### Local model, example Ollama

```bash
ollama pull llama3.2-vision
export FLOWN6_BASE_URL=http://localhost:11434/v1 FLOWN6_MODEL=llama3.2-vision
flowN6 contribute --image ~/testdevice/ffs.tar --catalog ~/flown6/catalog
```

Small local models often do not manage the writing step within three attempts; then an
issue draft is created instead of a PR. That is intended.

## Guided mode

```bash
cd agent && npm ci && cd ..
export ANTHROPIC_API_KEY=…
flowN6 contribute --image ~/testdevice/ffs.tar --catalog ./catalog
```

Put a folder `truth/` next to the image with whatever you have: screen recording, screenshots, a
note like `14:03 hello to Max`. None of it goes into the repo; it goes to your model only after your
confirmation. Results and intermediate states are in `staging/`; `Ctrl+C` aborts at any time and leaves only
`staging/` behind.

`flowN6 contribute` starts `node agent/runner/run-step.ts` for each step (protocol below). The
runner uses [pi](https://github.com/earendil-works/pi) (`@earendil-works/pi-coding-agent`) as the agent base (decision:
[`docs/decisions/0001-agent-base.md`](../docs/decisions/0001-agent-base.md)) and connects to
`flowN6 mcp`; the model sees exclusively the tools of the respective step.

## Analysis for an existing case

```bash
flowN6 contribute --case ~/cases/2026-17 --catalog ./catalog          # guided
flowN6 contribute --case ~/cases/2026-17/case.db --catalog ./catalog --auto   # without questions
```

With `--case` the agent does not ask for ground truth – in a real case nobody was at the test device. It
writes the description file and the synthetic fixture to `<case>/contrib/<n>/`, adds it to the
local catalog (from now on it runs with every processing) and attaches the new records as a
supplement source `<exhibit>-E<n>` to the case. When the case is opened in the viewer, the
verification on the device starts for exactly these records. Confirmed records become ground truth (only locally
under `private/`, in the catalog only rewritten to the fixture); only then does FLOW recommend sharing the
description file on GitHub. If there are deviations, there is a new analysis round with the
deviations as context, or "Cancel". Details:
[ADR 0060](../docs/decisions/0060-new-artifacts-supplement-and-verification.md).

## Power users: MCP + skill

```bash
claude mcp add flown6 -- flowN6 mcp --image ~/testdevice/ffs.tar --catalog ~/flown6/catalog --staging ~/flown6-staging
```

Other hosts: [`mcp/`](mcp/). Then load the skill [`skill/SKILL.md`](skill/SKILL.md) (Claude Code:
copy or link it to `.claude/skills/flown6-contribute/`). You get the same tools, the same
validation and the same diff confirmation via `flowN6 pr`; the only difference is that you can ask
freely. For this session, switch off your agent's built-in file/shell tools
(`opencode.json` shows this for OpenCode).

### Example transcript (Claude Code, shortened)

```text
> Read agent/skill/SKILL.md and contribute a description for the chat app from the image.

● flown6_run_report()
  → 138 description files checked, 61 hit; untouched: com.example.chat (sqlite 1, image 2), …
● flown6_findings(package: "com.example.chat")  → []
● flown6_inspect(file: "data/data/com.example.chat/databases/msgstore.db")
  → messages(id INTEGER PK, chat_id, ts INTEGER, sender_jid TEXT, body TEXT, media_path TEXT) 6 rows;
    chats(id, subject) 2 rows
● flown6_sample(file: "…/msgstore.db", n: 5)
  → messages.ts: "<int>", range 1760968992000–1760969412000 → 13 digits = unix_ms (Oct. 2026)
● flown6_ask_truth(question: "Which message did you send first, and when (time of day)?")
  ← "hello, 16:03, group Mountain Tour Planning"
● flown6_write_description(yaml: "schema: 1\nid: android/com.example.chat/messages …")
  → staging/descriptions/android/com.example.chat/messages.yaml
● flown6_synthesize_fixture(file: "…/msgstore.db", package: "com.example.chat", app_version: "14.3.2")
  → fixture 6 rows, ground truth 3 rows rewritten
● flown6_validate()
  → schema ok, fixture ok (6 rows), ground_truth 3/3, determinism ok, pii ok

Done: the description file passes all checks. Next step for you:
  flowN6 share --staging ~/flown6-staging --level 1   (optional, verification package)
  flowN6 pr --staging ~/flown6-staging
```

## What goes where

| What | Where to |
| --- | --- |
| File contents of the image | nowhere; the model sees the schema and **redacted** samples (rules 1, 3) |
| `truth/` material | to your model only after confirmation; never into the repo, never copied or hashed |
| Fixture | synthetic, generated from the schema (rule 4) |
| Verification package | only if you choose it with `flowN6 share` (level 1 redacted, level 2 raw only with a test device declaration) |
| everything that went to the model | `staging/transcript.jsonl`, local, without keys |
| Pull request | only via `flowN6 pr` after a literal `yes` (rule 5) |

## Layout

```text
agent/
  prompts/   00-system.md (role, rules from section 10 verbatim, schema quick reference) + one file per step
  tools/     tools.json – the eleven tools, each with the flown6 subcommand it calls
  runner/    run-step.ts (protocol), pi.ts (base), opencode.ts (second choice, stub), fake.ts (tests),
             mcp-client.ts, transcript.ts, net-guard.ts (FLOWN6_NET)
  scripts/   bundle.mjs, bundle-test.mjs (bundle for the portable app)
  skill/     SKILL.md for power users
  mcp/       configuration examples
  tests/     offline tests, transcript fixtures per step, prompt tests against a model
```

Every prompt carries a `<!-- prompt-version: n -->` comment; it is increased with every change of
content. The prompts are in English since prompt version 3 (system), 4 (triage, write), 3 (inspect,
iterate) and 2 (truth, handoff); the rules from section 10 are a verbatim translation of the
implementation guide.

### Runner protocol (version 1)

`flowN6 contribute` starts `node agent/runner/run-step.ts` per step (replaceable with
`--agent-runner "<command>"`) and writes **one** JSON request to stdin:

```json
{"protocol": 1, "step": "triage", "attempt": 1, "prompt_dir": "/…/agent/prompts",
 "tools": ["flown6_run_report", "flown6_list_files"], "context": {},
 "mcp": {"command": "/…/flowN6", "args": ["mcp", "--image", "…", "--catalog", "…", "--staging", "…"]},
 "transcript": "/…/staging/transcript.jsonl"}
```

The last line on stdout is the result `{"ok": …, "summary": "…", "data": {…}}`; everything else goes
to stderr. Steps: `triage`, `truth_questions`, `truth`, `write`, `handoff` (which `data` each one
returns is stated in the matching prompt). Base via `FLOWN6_AGENT_BASE=pi|opencode|fake`;
`fake` plays back `FLOWN6_FAKE_SCRIPT` (`{"<step>": StepResult | [StepResult, …]}`) – for tests without
a model.

### Network (`FLOWN6_NET`)

The runner installs a network guard before anything else (`runner/net-guard.ts`); the portable app
sets the level chosen by the user:

| Variable | Meaning |
| --- | --- |
| `FLOWN6_NET` | `off` (no TCP connection, not even loopback) \| `local` (only `localhost`, `127.0.0.0/8`, `::1`) \| `model` (default: loopback + `FLOWN6_NET_HOSTS`) |
| `FLOWN6_NET_HOSTS` | comma-separated host names for `model`, exact and without wildcards, e.g. `api.anthropic.com`. If it is missing, the host of the configured model applies (`api.anthropic.com`, `api.openai.com` or the host of `FLOWN6_BASE_URL`) |

FLOW Identify does not ask for the level: it follows from the model's address (loopback → `local`,
anything else → `model` with that host) and the form shows whether data leaves the computer.
`flowN6 model-check [--net <level>] [--json]` tests the configured model before a run: does it answer,
and does it call tools (see [docs/cli.md](../docs/cli.md))?

`net.Socket.prototype.connect` is patched (net, tls, http(s), `fetch`); IPC paths are allowed. A
blocked connection ends with `Network access blocked (FLOWN6_NET=<level>): <host>`, once per host
on stderr. The level is printed on stderr at start and in the `system` entry of the transcript (`net`). With a
proxy (`HTTPS_PROXY`) the connection goes to the proxy: its host must be listed in `FLOWN6_NET_HOSTS`.
The other ways out are closed too ([ADR 0081](../docs/decisions/0081-architecture-follow-ups-export-freeze-typed-api.md)):
UDP follows the same host rule, DNS queries are only made for allowed names, worker threads are
refused, and child processes may only start the registered `flowN6 mcp` server (no shell). That
server checks `FLOWN6_NET`/`FLOWN6_NET_HOSTS` itself before its own model call.

On Linux, when the model runs on this machine (level `local`, or `model` with a loopback model),
`flowN6 contribute` additionally starts the runner in its own user and network namespace
(`unshare -rn`, needs `ip`). Inside there is only a loopback device; `FLOWN6_NET_BRIDGE=<socket>|<port>`
tells the runner to listen on the model's port at loopback and pass each connection to a Unix socket,
which `flowN6` connects to the model and nothing else. The `flowN6 mcp` child shares the namespace.
Without user namespaces the runner starts as before (message on stderr); `FLOWN6_NET_SANDBOX=0`
switches the namespace off. A remote model (level `model`) gets no namespace.

On macOS the same case runs the runner under `sandbox-exec` with a profile that allows network
access only to `localhost:<model port>` and the system's name service; no bridge is needed.
Windows has no comparable isolation without administrator rights; the guard alone applies there.

### Bundle for the portable app

```bash
cd agent && npm ci && npm run bundle:test   # bundles, then tests the bundle
```

`npm run bundle` (esbuild) writes `dist/`: `runner/run-step.mjs` (one ESM file, ~7.5 MB, needs no
`node_modules`; Mistral, Google and Bedrock are stubs that only throw when used),
`package.json` (pi reads its own package.json upwards from the bundle), `prompts/` and `LICENSES.json`
(name, version, license of every bundled package, for THIRD_PARTY_LICENSES). The build aborts if a
license is not permissive. `npm run bundle:test` rebuilds `dist/`, runs the pi spike bundled and `dist/` as a copy in
a temp directory without `node_modules` (without key, with `FLOWN6_AGENT_BASE=fake`).

## Tests

```bash
cd agent && npm ci && npm test
```

- **Offline (always):** prompts present and versioned, `00-system.md` contains the nine rules from
  section 10 verbatim and the findings sentence, exactly eleven tools, protocol round trip with the FakeRunner
  (transcript without keys), MCP bridge filters foreign tools, pi spike with the faux provider (the model sees
  only allowed tools; `bash` and a smuggled-in `evil_shell` go nowhere), the same spike under
  `FLOWN6_NET=off` with a fresh home directory (pi makes no connection of its own and writes nothing
  there: no model catalog refresh, cache warming or telemetry). If a built
  `flowN6` exists (`FLOWN6_BIN` or `target*/debug/flowN6`), `flowN6 mcp` is additionally checked against
  `tools.json`.
- **Prompt tests (with model):** `tests/fixtures/<step>.json` are transcript fixtures (context +
  expected properties of the answer). If `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `FLOWN6_BASE_URL`
  is set, `tests/prompts.model.test.ts` runs every step against the model (tools from a fake MCP
  server); otherwise they are skipped. Every prompt change needs a green run (section 13).
