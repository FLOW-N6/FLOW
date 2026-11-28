# 0007 – Analysis (guided mode) in the UI, agent in the portable app

Date: 2026-10-29 · Status: accepted, extended by [ADR 0009](0009-three-programs.md)

## Context

The start page is to have three entry points: **Processing** (catalog over an image, new case),
**Analysis** (agentic analysis of artifacts not yet supported, i.e. the guided mode from
section 9) and **Open case**. Until now the guided mode existed only as a terminal dialog
(`flowN6 contribute`), and the portable desktop app contained neither Node nor the agent.

Three existing commitments stood in the way:

- Section 9 describes the guided mode as a terminal dialog; `flowN6 pr` requires a
  literal `yes` (rule 5).
- Rule 2 (no network in case operation) and ADR 0006: the desktop app does not depend on
  `flown6-contrib`, the only crate with network code.
- The agent is TypeScript on pi (ADR 0001) with ~200 MB of `node_modules` and needs Node ≥ 22.18.

## Decision

- **No network code in the Viewer.** For an analysis, the start page launches the CLI alongside as a
  child process: `flowN6 contribute --ui json --net <level> …` (`flown6-view/src/analyse.rs`).
  `--ui json` emits every output and question as a JSON line and reads answers line by line
  (`flown6_contrib::prompt::JsonPrompter`). The flow, the seven steps and the literal
  `yes` before publishing are the same as in the terminal; the UI only passes them through and
  offers no button that sends `yes` on the user's behalf. `flown6-desktop` and `flown6-view` still
  do not depend on `flown6-contrib`; no port, not even for the agent (stdio).
- **Network level, chosen by the user.** `--net local` allows loopback only (local model),
  `--net model` additionally allows exactly the host of the model endpoint (e.g. `api.anthropic.com`).
  The CLI checks that the configured model lies within the level
  (`ModelConfig::allowed_hosts`) and passes it to the runner as `FLOWN6_NET`/`FLOWN6_NET_HOSTS`.
  The runner enforces it before loading the SDK (`agent/runner/net-guard.ts`: every TCP connection
  via `net.Socket.prototype.connect`, plus `fetch`). Internet access for the agent (e.g.
  web research) is deliberately not provided; that would need a new tool and a new level.
  Processing and Open case remain without network.
- **API key only in the environment.** The form sends the key once to the local server, which only
  puts it into the child process's environment (rule 9): not stored, not logged, not in
  events. Without input, the environment variables apply as before.
- **Agent in the portable app.** `npm run bundle` in `agent/` produces an ESM bundle (~4.7 MB) with
  esbuild; providers not offered (Mistral, Google, Bedrock) and optional native modules are
  replaced by stubs. The ZIP contains `agent/node.exe` (Node 24 LTS, pinned hash,
  `tools/fetch_node.py`), `agent/runner/run-step.mjs`, `agent/prompts/` and the bundle's license list.
  `flowN6 contribute` detects the bundle and starts it with the bundled Node.
- **Fallback:** If the CLI, agent or Node is missing, the start page shows "Analysis" as unavailable with
  the reason (`/api/launcher/analyse/check`); Processing and Open case are unaffected.

## Trade-offs

| | Child process `flowN6 contribute` (chosen) | `flown6-contrib` in the Viewer |
|---|---|---|
| Network code in desktop/Viewer | none | ureq/rustls in the Viewer |
| Flow | identical to the terminal, one code path | second code path needed |
| Processes | Viewer → CLI → Node → `flowN6 mcp` | Viewer → Node → `flowN6 mcp` |

Node as a single executable (SEA) or Bun would mean one program fewer in the folder, but change nothing
in principle; `node.exe` + bundle is easier to check and to update.

## Consequences

- The portable ZIP grows by ~35 MB (compressed; `node.exe` ~94 MB unpacked). `THIRD_PARTY_LICENSES` in
  the ZIP contains the Node license (covers V8, OpenSSL, ICU, libuv …) and the bundle's npm packages.
- Limits of the guard: it acts on TCP within the agent process; it does not cover UDP or child processes
  (`flowN6 mcp`) – the MCP server program has no network code. Anyone wanting stronger guarantees
  additionally runs the portable app in a sandbox with a firewall rule for the model host.
- A proxy (`HTTPS_PROXY`) must be listed in `FLOWN6_NET_HOSTS`, otherwise the guard blocks it.
- Publishing (`git`/`gh`) runs as before through the user's GitHub CLI after `yes`; without
  `gh` the analysis ends after the `yes` with a hint to install the GitHub CLI; `staging/`
  is kept, and `flowN6 pr` can be run later in the terminal.
- Section 9 of the implementation guide (terminal dialog) continues to apply to the CLI; this ADR adds
  the UI.

## Addendum 2026-11-19: the network level follows from the model, saved configuration, model test

- **The network level is no longer a choice.** The form offered "Local only" and "Model only", but
  there was never anything to choose: a cloud provider forced `model`, an own server on localhost made
  both levels identical, and an own server elsewhere allowed only `model`. Worse, "Model only" read
  like a restriction although it is the level at which data leaves the computer, and the provider
  "Local model" kept its name with a base URL on another machine. Now `analyse.rs` derives the level
  from the model's address – loopback → `--net local`, anything else → `--net model` with exactly that
  host – and the form only shows the consequence: **Stays on this computer** (green) or
  **Leaves this computer: <host>** (warning colour), in the model step, in the side column and as
  the badge of the running search. The boundary is "this computer", not "my network": a private
  address says nothing about whose machine it is. No extra confirmation; the note is enough. The
  provider is called **Own server** (OpenAI-compatible). CLI, runner and guard are unchanged.
- **Saved configuration** (`identify.json` in the configuration folder): provider, base URL and the
  model name per provider are remembered at every start. The API key is saved only with **Save key on
  this computer**; this replaces "API key only in the environment" above for users who ask for it.
  There is no user management in FLOW and none is needed: the boundary is the operating system
  account. The file is written with mode 0600 (on Windows it lies in the user's profile), the key is
  never returned to the page (`check` only says for which provider one is saved), never logged, and
  **Forget key** deletes it. A saved key of the own server belongs to its base URL: with another
  address it is dropped instead of being sent there. In portable mode the configuration folder
  travels with the program, so keys are not saved there at all. Not protected: other programs
  running under the same account, and reading the disk offline without disk encryption – the same
  limits as for the keys of the agent search (ADR 0045) and the AI services (ADR 0071); moving all
  three into the operating system's key store (DPAPI, Keychain, Secret Service) is open.
  *(Done for FLOW Identify and the agent search by ADR 0077: saved keys live in the system key store,
  `identify.json` holds none any more, and portable mode saves into the system store only.)*
- **Test model.** `flowN6 model-check --json` (new CLI command, `ModelConfig::check`) sends two tiny
  requests with the form's values, nothing from an image: a plain one (address, key and model name are
  right if it is answered) and one offering a tool. A model that answers but does not call the tool is
  reported as such, because the agent only works with tool calls – the most frequent reason for a
  failed round with small local models. The test goes through the Rust client, not the Node runner;
  it honours the same `--net` level and saves nothing (`POST /api/launcher/analyse/test`).
- **Smaller form.** The read-only catalog line is gone (the page already says so when no catalog is
  found), the "Staging folder" is called **Working folder** and says what it is for, and
  **Share round** is collapsed at the bottom: rounds are shared in FLOW Explore after verification
  (ADR 0060); the section in FLOW Identify remains only as the fallback its link opens.
- **Context window of an own server** (same day, after the first full run with a model in LM
  Studio). A local server loads a model with the window its user or its default sets – 8192 tokens
  in the tested setup, a fraction of what the model could take and less than one step's prompts.
  The runner assumed a large window. Now `ModelConfig::context_window` asks an own server (LM
  Studio `/api/v0/models`, Ollama `/api/ps`, llama.cpp `/props`; `FLOWN6_MODEL_CONTEXT` overrides),
  **Test model** and the first step show it, a search does not start below 16 000 tokens, and the
  runner derives its budgets from the window: a quarter for the answer, the rest minus the prompt
  for tool results. Unknown window of an own server: 32 768 is assumed. Cloud models keep the fixed
  budgets. Nothing is compacted still – a step that needs more than the window holds ends with
  what it has. Also: no 5-minute network timeout in the runner (a local model reads a long prompt
  for longer than that); the time limit of the step is the only deadline.
