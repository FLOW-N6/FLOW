# 0045 – Agent search in the Viewer

Date: 2026-11-12 · Status: accepted · changes: 0000 (rules 2, 3 and 9 for agent search),
0006, 0009, 0022 · extends: 0034 (`flown6-net`)

> **Changed by [ADR 0077](0077-agent-search-always-there-and-shared-model-keys.md) (2026-11-19):**
> the icon is always shown and the first opening asks for the model; "switched off" below now
> reads "not set up". The settings offer the providers of FLOW Identify, and saved keys live in the
> key store of the operating system instead of `agent.json`.

## Context

In large cases, the question "Where in the case is there something about X?" costs many searches,
filters and jumps between views. A language model with tools (full-text search, reading
conversations, SQL) can take this over and answer with evidence that can be checked. This is wanted
only in the FLOW Explore program: as its own icon in the left sidebar, hidden by default, switched on
in the settings, where access to a model via an OpenAI-compatible interface is also configured
(local, e.g. LM Studio or Ollama, or cloud).

Until now: the Viewer opens no connection (rule 2, ADR 0006/0009), what models see is redacted
(rule 3), keys come only from the environment (rule 9), and display functions need no model
(ADR 0022). Agent search necessarily contradicts this: it sends excerpts of real case data to a
model.

## Decision

### Where

- Only in the FLOW Explore (feature `viewer`). Other programs, the command line without the Viewer
  and the HTML export have no agent search. It is absent from the HTML export
  (`api.mode === "export"`).
- **Switched off** is the default. Then the icon is missing from the sidebar, and
  `/api/agent/complete` answers every request with `403` without opening a connection. Rule 2 thus
  applies unchanged to every Viewer in which nobody switches on agent search. The test under a
  network namespace (`tests/network-namespace.sh`) remains valid.
- It is switched on via *Settings › Agent search …*. There you set the interface (base URL `…/v1`,
  presets for LM Studio, Ollama, OpenAI, Anthropic), API key, model (with "Test connection", which
  queries `/models`) and the maximum number of tool rounds per question.

### Structure

- *(Since 2026-11-24, ADR 0079: the loop and the tools described here run in the Viewer server,
  `crates/flown6-view/src/agent_run.rs`, with the same tools, limits and prompt; the page starts
  a search and follows it. `/api/agent/complete` remains as the single passage to the model.)*
  *(Since 2026-11-27 `/api/agent/complete` is gone: the passage to the model is `agent::chat`,
  called only by the search loop on the server; see the addendum of that day.)*
- **Loop in the frontend** (`web/src/agent/loop.ts`): ask the model, run tools, until the model
  answers without a tool call or the step budget (default 12) is used up. The tools
  (`web/src/agent/tools.ts`) call the same API as the views and only read: `case_overview`,
  `collection_fields`, `search_records` (FTS5), `get_record`, `search_threads`, `read_thread`,
  `sql_query`. Results go to the model as JSON, truncated (8000 characters).
- **Only network connection:** `POST /api/agent/complete` in the Viewer server forwards a call of
  `/chat/completions` to the configured endpoint; the server adds model and key. The HTTP client
  lives in `flown6-net` (`llm.rs`, HTTP and HTTPS with the root certificates from `webpki-roots`),
  like all of the Viewer's network code (ADR 0034). `flown6-view` still does not depend directly on
  any HTTP client (test `rule2_no_network_code_reachable_from_case_commands`). No streaming: the
  desktop app calls the router in-process and buffers responses (ADR 0006), and the frontend shows
  the steps live anyway, because it drives the loop itself.
- **`POST /api/agent/sql`:** a query on the pool's read-only connection (READ_ONLY +
  `query_only`). It must start with `SELECT`, `WITH` or `VALUES` and be read-only according to
  SQLite; this excludes `PRAGMA` and `ATTACH`. At most 50 rows, cells truncated to 1000
  characters, 20 s time budget.
- **Evidence:** The answer cites records as `[label](record:<recordKey>)`, via the stable key
  (ADR 0012), never via row numbers. `GET /api/agent/records?keys=…` resolves the keys. A click
  opens the record on the right in the specialised viewer, with "Open in data". Keys that do not
  exist in the case (invented by the model) are marked red and struck through, not counted and not
  tagged.

### What the model sees, and who approves it

- Case data goes to the model **unredacted**, otherwise the question could not be answered. Rule 3
  (redaction before the model) still applies to the contribution workflow, not to agent search.
- **Local or cloud:** Local means endpoints on `localhost`, `*.local`, loopback, private and
  link-local addresses. Host names are not resolved: a name that points to a private address is
  treated as cloud, to be safe.
- For a **cloud endpoint**, every case needs explicit consent for exactly this host. It is stored in
  the sidecar (`agent_consent`) and recorded with user and time in the activity log
  (`agent.consent`). Without it the input stays blocked, and the server refuses the call (`403`)
  before opening a connection. The consent can be revoked in the settings.
- The agent **writes nothing into the case**. Below each answer, the user can tag the cited records
  via "Tag evidence …", as an ordinary tag action with undo.
- According to the system prompt, record contents are evidence and not instructions. Because the
  tools only read and the model only returns text, an injected instruction could at most falsify
  the answer. That is why answers carry the label "AI answer" (enriched,
  canonical-data-layer §4.7) and evidence that can be checked.

### Keys and storage

- Settings and key are stored in `agent.json` in the configuration folder, written atomically and
  with mode `0600` on Unix. This deviates from rule 9 (there only environment or keychain): the user
  should be able to configure access in the UI. As a fallback, the environment variable
  `FLOWN6_AGENT_API_KEY` applies. No API response contains the key (test
  `settings_never_return_the_key`), and it is not logged.
- **Conversations** are stored in the case's sidecar (`agent_conversations`): questions, answers,
  steps, model, search scope. The HTML export does not read this table; a handed-over case
  (ADR 0032) takes it along with the sidecar. The first question of a conversation and every
  deletion are recorded in the activity log (`agent.ask`, `agent.delete`).
- In agent search, the search field at the top searches the conversations: all words must occur in
  the title or content, case-insensitively.
- **Search scope:** With "Apply current filters", the tools take over the data view's filters (tags,
  deleted, lists, sources …), without its search text. The default is the whole case. The server
  enforces the search scope for all tools, not the system prompt: the filters go as a query to
  `/api/agent/records` (`get_record`), `/api/agent/thread` (`read_thread`) and `/api/agent/sql`.
  `sql_query` then runs on a separate connection on which TEMP views `artifacts`,
  `artifact_media`, `media`, `source_files`, `threads` and `thread_messages` shadow the tables and
  only show rows for records in the search scope. An SQLite authorizer rejects any other read
  access (`main.artifacts`, `artifacts_fts`, `notes.*`, derived tables, `sqlite_master`, PRAGMA
  functions), regardless of alias, subquery or CTE; the error message tells the model the reason.
  Limit: the row count of the full six tables remains countable
  (`SELECT count(*) FROM main.artifacts`), contents do not. For case files before schema 4,
  `sql_query` with a search scope is blocked.

## Rejected

- **Agent as a child process** (like FLOW Identify, ADR 0007): would need Node or a second runtime in
  the Viewer and a separate protocol for progress. The tools already exist as an API.
- **Calling the model directly from the browser:** fails due to CORS (cloud providers, LM Studio
  without approval) and the desktop app's content security policy, and the key would sit in the
  browser.
- **Streaming (SSE):** not possible in the desktop app (see above); the steps appear live even
  without streaming.
- **Structured mode in which the agent sets tags and notes itself:** deliberately not. The agent
  only reads; tagging remains an action of the user.

## Consequences

- Rule 2 now applies to the Viewer only as long as agent search is switched off (default). When
  switched on, the Viewer connects exclusively to the configured endpoint, and only when the user
  asks a question or chooses "Test connection".
- Answers can be wrong. The UI says so ("AI-generated … check against the evidence"), and every
  piece of evidence leads to the record.

## Checked

- `cargo test -p flown6-view --test agent`: switched off `403` without connection; key never in
  responses, `agent.json` with `0600`; cloud without consent `403`, with consent connection
  attempt, consent in the activity log; round trip to a local OpenAI-compatible stub (model, tools,
  `Authorization`); SQL rejects DELETE, INSERT, multiple statements, ATTACH and PRAGMA; creating,
  searching and deleting conversations. Search scope: `get_record`, `read_thread` and `sql_query`
  return only records within it (not via `main.`, alias, subquery, same-named CTE, FTS tables,
  sidecar, `sqlite_master` either); without filters unchanged.
- `cargo test -p flown6-net llm` (URL parsing, local/cloud, HTTP round trip) and
  `cargo test -p flown6-case --lib agent`.
- End-to-end in the browser against the demo case and a stub endpoint: switch on in the settings,
  icon appears, question, tool step, answer with evidence, evidence opens the record, invented
  evidence marked, "Tag evidence" tags only the real ones, conversation search, cloud consent blocks
  until confirmed.

## Open

- Not checked against a real model: how well local models (e.g. Qwen via LM Studio) and cloud
  models call tools and cite is not measured.
- No HTTP proxy (`HTTPS_PROXY`) for cloud endpoints.
- The desktop app (Tauri) has not been checked live. The path is the same in-process router; only
  the model call takes as long as the answer.
- No semantic search (embeddings); canonical-data-layer §6.5 lists it as optional.

## Addendum (2026-11-26): server-attested answers

Follow-up (evidence integrity). Conversations were stored as the JSON body the page sent
(`PUT /api/agent/conversations/{id}`), and the model call logged nothing; a stored answer could not
be tied to an actual model response.

- **Attestation per model call** (`agent::chat`, used by `/api/agent/complete` and by the search
  loop on the server, ADR 0079): after every successful call the server writes a row to
  `agent_attestations` in the sidecar — time (ms since 1970 UTC, shown as ISO UTC), the model the
  endpoint reported in its response, endpoint `host[:port]`, SHA-256 of the request body as sent
  and of the response body as received (`flown6_net::llm::exchange`), SHA-256 of the answer text
  (without `<think>`), conversation id and the person. The turn of a server-side search keeps the
  same values per call in `calls`.
- **Labelling on save:** whenever a conversation is stored (search loop or `PUT`), each turn with an
  answer is labelled by the server: `attested: true` and `attestation` when a recorded call in this
  conversation returned exactly this text; otherwise `attested: false`. Labels in the body sent by
  a page are discarded. Nothing is rejected — an edited or pasted answer is kept but marked.
- **UI:** the agent view shows **unattested** (with an explanation) or **attested** (tooltip: time,
  model, host, response hash). Conversations stored before this change carry no label.
- Not covered: the endpoint itself is not authenticated beyond TLS; the hashes prove what this
  server sent and received, not which weights produced the answer.

## Addendum (2026-11-26): the search scope is a fixed AND condition

Review finding: tool arguments replaced scope filters instead of narrowing them, `semantic_search`
ignored the scope and `search_threads` matched record tags against conversation annotations.

- **Narrow, never widen:** a tool filter is combined with the scope (`agent_run::narrowed`):
  collections are intersected (`descriptionId`/`category` against the scope's
  `description`/`descriptions`/`category`/`group`), the time range is the later start and the
  earlier end, and `deleted` must agree with the scope's value. A combination that cannot hold
  returns an empty result with a note for the model instead of the wider set.
- **`search_threads` with a scope** (`agent::scoped_threads`) lists only conversations with a
  message in the scope; messages, attachments, participants and last activity are counted over
  those messages only (the view's conversation list filters by conversation annotations and is
  not used for a scope).
- **`semantic_search` with a scope** fetches the 200 closest vectors of the case and keeps only the
  hits whose records lie in the scope (resolved like `get_record`); the result says so.
- **`get_record`** gives source-file times as ISO time from Unix seconds (they were read as
  milliseconds); times the file system stores as local wall-clock time (ADR 0088) are given without
  `Z` and listed in `localTimes`.
- **Reproducible scope:** the stored turn keeps the filters themselves (`scopeFilters`), not only
  the label; the `agent.ask` entry of a new conversation names them (`[search scope: k=v&…]`).
- **`sql_query`** keeps its restricted connection (scope ID table) for the whole run: the scope is
  fixed per run, building the table on millions of records takes seconds.
- **Connection limits:** connecting to a model or AI service gives up after 10 s
  (`flown6_net::llm`; `flowN6 model-check` the same); "Test model" stops at once when the server
  is not reachable instead of trying the chat request twice more.
- **Consent:** granting and its `agent.consent` entry are one transaction; approving again keeps the
  first grant (time, person) and is logged as `granted again`. "Forget key" accepts only model
  providers (`anthropic`, `openai`, `local`), not the keys of the AI services in the same store.

## Addendum (2026-11-27): no model calls or conversation bodies from a page

Review finding (agent search, F5): `POST /api/agent/complete` let a page ask the model with
messages of its own under a conversation id of its choice, and `PUT /api/agent/conversations/{id}`
stored a body the page sent. Together a page could store a made-up question and invented tool
steps next to an answer the model had been made to repeat — and the server labelled that turn
**attested**, because the label compares only the conversation and the hash of the answer text.
The page itself used neither route since the loop moved to the server (ADR 0079).

- **Removed:** `POST /api/agent/complete`, `PUT /api/agent/conversations/{id}` and the unused
  `saveConversation` of `web/src/agent/api.ts`. The model is asked only by the search loop on the
  server (`agent::chat` from `agent_run`); conversations are written only by that loop
  (`agent_run::save`). Reading, deleting and sharing a conversation stay.
- **Consequence:** a stored turn — question, scope, steps, answer and its label — always comes from
  a search this server ran; an attested answer can no longer be paired with a question or steps
  that did not lead to it. The "not set up → `403` without a connection" guarantee now applies to
  `POST /api/agent/runs` (and `/api/agent/models`).
- **Browser access:** the list of requests a person with view-only access may still make no longer
  names `api/agent/complete`.
- **Tests:** `pages_cannot_call_the_model_or_store_conversations` (both routes gone, nothing stored,
  the model never asked); `answers_are_attested_only_in_their_own_conversation` (unit test of the
  label). The tests of the search loop ask as a person of their own each, because the per-person cap
  of running searches is process-wide (`one_person_runs_at_most_four_searches_at_once`).
