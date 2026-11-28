# ADR 0001 – Agent base for guided mode (`flowN6 contribute`)

- **Number:** 0001
- **Date:** 2026-10-28
- **Status:** accepted

## Context

ADR 0000 (implementation guide, section 9) states: no agent loop of our own. The loop
(prompt, tool call, result, next step) is replaceable infrastructure; the value lies in the
tools (`flowN6` subcommands via `flowN6 mcp`), the workflow and the prompts. Guided mode still
needs an embedded agent base. Proposed are **pi** (`@mariozechner/pi-coding-agent`) as first
choice and **OpenCode** as second choice; the Claude Agent SDK is ruled out as a base because it
ties us to one vendor (Claude remains possible as a provider).

Criteria from section 9:

1. **Truly hard tool restriction** – the model gets only the `flown6_*` tools, no shell, file
   or network tool, not even through local configuration or plugins.
2. **Readable and storable session history** – everything sent to the model ends up in
   `staging/transcript.jsonl` (section 9), without keys (rule 9).
3. **Model switch without code changes** – Anthropic, OpenAI and a local OpenAI-compatible model
   via environment variable.
4. **License** compatible with AGPL-3.0-or-later.

In addition: pin the version, put an adapter `AgentRunner { run(step, tools, context) -> StepResult }` in between.

## Approach

Instead of a one-day spike against a real model, both
candidates were installed, their type definitions, docs and source in `node_modules` were read,
and an **offline spike** was built for pi: `agent/tests/pi-spike.test.ts` drives a real pi
`AgentSession` with the faux provider from `@mariozechner/pi-ai` (scriptable model responses, no
network) against a fake MCP server that offers an additional `evil_shell` alongside the eleven
FLOW tools.

## Findings

### pi – `@mariozechner/pi-coding-agent` 0.73.1 (with `pi-agent-core` 0.73.1, `pi-ai` 0.73.1)

| Criterion | Finding | Evidence |
| --- | --- | --- |
| Embeddable | `createAgentSession(options)` → `session.prompt(text)`, `session.subscribe(ev)`, `session.abort()`, `session.dispose()`; no HTTP listener, runs in-process | `dist/core/sdk.d.ts`, `docs/sdk.md`; spike runs |
| Tool restriction | `tools: string[]` is an **allowlist** over built-in, extension and custom tools (`sdk.js`: `allowedToolNames = options.tools`); custom tools via `customTools`/`defineTool` (JSON Schema instead of TypeBox is accepted, `pi-ai` validates both). `DefaultResourceLoader` with `noExtensions`, `noSkills`, `noPromptTemplates`, `noThemes`, `noContextFiles` loads nothing from `~/.pi` or the project. CLI equivalent: `--no-tools`/`--no-builtin-tools`/`--tools` | **Spike:** in every turn the model sees exactly the allowed tools; calls to `bash` and `evil_shell` end as tool errors, nothing is executed; `PiRunner` additionally aborts if a disallowed tool is active after start |
| Session history | Own JSONL format (version 3, tree via `id`/`parentId`, `docs/session-format.md`), `SessionManager.create(cwd, dir)` or `inMemory()`; events `message_end`, `tool_execution_end` | We use `inMemory()` and write the history ourselves to `staging/transcript.jsonl` (`runner/transcript.ts`), with keys replaced beforehand – so nothing ends up under `~/.pi` |
| Model switch | Provider-agnostic (`pi-ai`: Anthropic, OpenAI, Google, Mistral, Bedrock, OpenAI-compatible via `baseUrl`); keys from environment variables or `AuthStorage.setRuntimeApiKey` | `FLOWN6_PROVIDER`/`FLOWN6_MODEL`/`FLOWN6_BASE_URL` → `runner/pi.ts`. The pinned `pi-ai` version does not know the newest model IDs; unknown IDs are mapped to a known model of the same API (only the ID changes) |
| License | MIT (`license` field in all three `package.json`; the npm packages contain no LICENSE file, the repo `badlogic/pi-mono` is under MIT). 187 transitive packages: MIT 112, Apache-2.0 36, BSD-3-Clause 15, ISC 13, BSD-2-Clause 5, BlueOak-1.0.0 5, 0BSD 1 – all permissive | `npm view`, evaluation of `node_modules/**/package.json` |
| Size | ~200 MB `node_modules` (including provider SDKs, TUI) | `du` |

### OpenCode

- `@opencode-ai/sdk` 1.19.5 (MIT): `createOpencode()` starts the `opencode` CLI as an **HTTP server** on
  `127.0.0.1:4096` (`dist/server.js`, `cross-spawn opencode serve`) and talks to it over HTTP. Needs
  a separately installed `opencode` binary; a local listener does not formally contradict the goal
  "no network except to the model", but it is additional attack surface.
- `@opencode/sdk` 2.2.0 (MIT) is the in-process host mentioned in section 9 ("executes Server's
  assembled HTTP router in memory, opening no listener"). It brings ~390 packages (`effect` 4, `@opencode/*`)
  (~420 MB). Sessions with a database (`database.path`), plugins per session. How the built-in tools
  (bash, edit, write, webfetch) are hard-disabled in the embedded host is not documented in the
  README; in the CLI configuration it works via `tools: {bash: false, …}` or permissions. **Not
  verified**, because it cannot be checked without a running host and model.

### Not verified

- A real run against Anthropic, OpenAI or a local model (no key in the build environment). The
  prompt tests (`agent/tests/prompts.model.test.ts`) run this as soon as `ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY` or `FLOWN6_BASE_URL` is set.
- pi's behaviour with image inputs via the runner (not needed for `truth extract` – that calls
  the model directly from Rust).
- OpenCode tool disabling in the in-process host (see above).

## Decision

**pi** (`@mariozechner/pi-coding-agent`, `pi-agent-core`, `pi-ai`, pinned to exactly **0.73.1** in
`agent/package.json` and `package-lock.json`) is the base of guided mode. All four criteria are
met; the hard tool restriction is proven by a test that runs without network in CI.

OpenCode remains the second choice behind the same adapter (`agent/runner/opencode.ts`, currently a
documented stub). We switch if pi does not hold up in practice (e.g. model quality via pi-ai worse
than direct, maintenance discontinued).

Architecture:

```text
flowN6 contribute (Rust, fixed flow, all questions go to the user)
  └─ per step: node agent/runner/run-step.ts   (protocol v1: JSON on stdin, StepResult on stdout)
       ├─ AgentRunner: PiRunner | OpenCodeRunner | FakeRunner   (FLOWN6_AGENT_BASE)
       ├─ McpClient → flowN6 mcp   (only the step's tools; foreign tools are not passed through)
       └─ transcript.ts → staging/transcript.jsonl   (without keys)
```

## Consequences

- The runner is thin (~570 lines of TypeScript without tests); prompts, tools and flow do not belong to pi.
  Switching the base means a new `AgentRunner` implementation.
- `agent/` needs Node ≥ 22.19 (type stripping, no build step; pi 1.x requires 22.19) and `npm ci`; the Cargo workspace
  is unaffected.
- New model IDs that the pinned `pi-ai` version does not know go through the mapping in
  `runner/pi.ts`; a pi version update requires a green run of `npm test` (including the spike) and
  of the prompt tests.
- pi ships built-in file and shell tools. They are disabled by the allowlist; the spike test
  fails if a pi version changes this behaviour.
- Power users are not tied to pi: `flowN6 mcp` + `agent/skill/SKILL.md` work in any
  MCP-capable agent.

## Addendum 2026-11-26: switched to `@earendil-works/pi-*` 1.5.2

pi's packages were renamed: `@mariozechner/pi-coding-agent`, `pi-ai` and `pi-agent-core` are
continued as `@earendil-works/pi-coding-agent`, `@earendil-works/pi-ai` and
`@earendil-works/pi-agent-core` (MIT). 0.73.1 had advisories without a fix in the old names
(predictable temp paths when installing extensions, a race when writing `auth.json`, `extract-zip`);
they are fixed from 0.78.1 on. We switched to **1.5.2** (2026-11-10), all three pinned exactly, not
to the newest 1.6.1: that one was one day old at the switch, and for a dependency in this position we
only take releases that are about two weeks old (minimum age against compromised fresh releases).
1.6.1's undici update (8.12.3 → 8.12.4, security fixes) is applied to 1.5.2 by a scoped npm
override (`@earendil-works/pi-coding-agent` → `undici` 8.12.4; pi loads undici only for the CLI's
HTTP dispatcher, which the runner does not use; `npm ls` reports openai's optional undici peer as
"invalid" because of it, `npm ci` is not affected). `npm audit --omit=dev` reports nothing; the npm
`overrides` for `basic-ftp`, `glob` and `minimatch` are no longer needed. The clipboard and
`extract-zip` packages are no longer dependencies. The API notes below were checked against 1.5.2
and 1.6.1 alike.

API changes adapted in `runner/pi.ts`:

- `AuthStorage`/`ModelRegistry` are gone; `createAgentSession` takes a `modelRuntime`. The runner
  builds one with `ModelRuntime.create({ credentials: new InMemoryCredentialStore(), modelsPath:
  null, modelsStore: new InMemoryModelsStore(), allowModelNetwork: false, refreshOnCreate: false })`
  and sets the key with `setRuntimeApiKey` – still nothing under `~/.pi`.
- A model's provider must be known to the runtime: an own server (`flown6-local`) is registered
  with `registerProvider`, the test's faux provider with `registerNativeProvider`
  (`fauxProvider()` instead of the global `registerFauxProvider()`).
- `getModel` moved to `getBuiltinModel` (`@earendil-works/pi-ai/providers/all`). The catalog now
  knows the default `claude-opus-5-5`; because it cannot switch thinking off, pi-ai 1.x would turn
  thinking level "off" into adaptive thinking at effort "low". The runner sends it as before:
  without `thinking` and effort (`reasoning: false`), and without pi-ai's native mid-conversation tool
  changes for Anthropic models (no extra placeholder tool; the tools of a step are fixed).
- Providers receive the tool declarations inside the transcript (`getCurrentTools`); the spike
  test reads them from there.

New default behaviours, switched off: prompt cache warming (`cacheWarming: "off"`; pi would send
extra requests during and up to 30 minutes after a run), install telemetry and provider
attribution headers (`enableInstallTelemetry: false`, `PI_TELEMETRY=0`), automatic network activity
such as model catalog refreshes from pi.dev and helper tool downloads (`PI_OFFLINE=1`,
`allowModelNetwork: false`), the version check (`PI_SKIP_VERSION_CHECK=1`). The CLI-only built-in
extensions (MCP, codemode, tool search) are not loaded by SDK sessions; `noExtensions` stays set.
`tests/net-guard.test.ts` runs the spike under `FLOWN6_NET=off` with a fresh home directory and
fails if pi attempts any connection of its own (with the catalog refresh switched on it shows the
blocked request to pi.dev) or writes anything below the home directory.

Unchanged and verified by the existing tests: the tool allowlist (no built-in tools active; `bash` and
`evil_shell` end as tool errors), `noExtensions`/`noSkills`/`noContextFiles`, in-memory sessions and
settings, the network guard with and without bundling (`npm run bundle:test`).
