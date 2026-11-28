# ADR 0077: Agent search always shown; one model form and one key store for Explore and Identify

Status: accepted, implemented (2026-11-19) · changes: 0045 (agent search: icon, settings, keys),
0007 (FLOW Identify: saved key), 0071 (AI services: keys), 0000 (rules 2 and 9) · extends: 0062
(configuration folder)

## Context

Agent search (ADR 0045) was hidden until someone ticked "Show agent search in the sidebar" in the
settings. Most users never found it. Its settings were a second, different model form: one
OpenAI-compatible endpoint with presets, a key that was always written to `agent.json`, and
"Test connection", which only listed models.

FLOW Identify (ADR 0007, addendum 2026-11-19) has the better form: provider Anthropic, OpenAI or
an own server, a note where the data goes, "Test model", and a key that is saved only on request.
That key lay unencrypted in `identify.json`; the addendum already named the system key store as
the open point for all saved keys.

So there were two forms, two files with keys in plain text, and a key had to be entered once per
program.

## Decision

### The icon is always there

- The rail of FLOW Explore always shows **Agent search** (not in the HTML export, as before).
- The first opening shows the model form in place of the conversation. The same form opens from
  *Settings › Agent search …* and by clicking the model name below the question box.
- The switch "enabled" is gone. What counts is **set up**: a provider is chosen and it is clear
  which model to ask. As long as that is not the case, `/api/agent/complete` (since 2026-11-27:
  `/api/agent/runs`, ADR 0045 addendum) and
  `/api/agent/models` answer `403` without opening a connection – the guarantee of ADR 0045, now
  tied to "not set up" instead of "switched off". **Remove setup** returns to that state.
- Nothing is set up implicitly: what FLOW Identify remembers is shown in the form as a proposal,
  but only **Save** sets agent search up.
- The approval per case for cloud endpoints (ADR 0045) is unchanged. It is not a credential: it is
  the recorded decision that this case may go to this host, and it is asked once per case and host.

### One form

- Agent search offers the providers of FLOW Identify: **Anthropic**, **OpenAI**, **Own server**
  (OpenAI-compatible, on this computer or elsewhere). The cloud providers are called through their
  OpenAI-compatible interface (`https://api.anthropic.com/v1`, `https://api.openai.com/v1`); the
  model name is optional there, with the same defaults as in FLOW Identify.
- The note below the fields says where the data goes: **Stays on this computer** (loopback), or
  **Leaves this computer: host** – for the local network without, for anything else with the
  approval per case.
- **Test model** (`POST /api/agent/test`) uses the values of the form, before anything is saved:
  it lists the models of the endpoint and sends one `/chat/completions` request with a tool, the
  same call a question makes. It sends nothing from the case and therefore needs no approval. An
  own server without a model name is only asked for its models.
- Provider and model stay per program (`agent.json`, `identify.json`): the search for artefacts
  and the chat may want different models. Keys are shared.

### Where keys live (crate `flown6-keys`)

- A key is saved only if the user ticks **Save key on this computer**. Not ticked, it stays in the
  memory of the process and is asked for again after a restart.
- A saved key goes into the **key store of the operating system**: Windows Credential Manager,
  macOS Keychain, Secret Service on Linux (crate `keyring`; entries "FLOW model key", account =
  provider). It is protected by the user's login; it is not protected from programs running under
  the same account.
- **Fallback:** where there is no such store (a Linux without a desktop session, WSL), the key is
  written to `keys.json` in the configuration folder (0600), unencrypted.
- A configuration folder set explicitly (`--config-dir`, `FLOWN6_CONFIG_DIR`) keeps its keys with
  it, in `keys.json`: the system store belongs to the user, not to a folder, and tests must never
  touch it. `FLOWN6_KEY_STORE=os|file|off` forces the choice.
- **Portable mode** never writes a key next to the program. With a system key store the key is
  saved there, on the computer it was typed on; without one it is not saved.
- `keys.json` is also the index: which provider has a saved key and, for the own server, the
  address it belongs to. A key is never sent to another address. With the system store the file
  holds no key.
- **The warning is always shown** when a key is or will be saved, directly below the tick box and
  without an extra confirmation: for the system store it names the store and says that programs
  under the same account can read the key and that a shared account is the wrong place; for the
  file it says in so many words that the key is unencrypted. (`KeySaveNote`, shared by both forms.)
- **Forget key** removes a saved key, in both programs.
- Keys that older versions left in `identify.json` and `agent.json` are moved into the key store
  on the first read and removed from those files. If the store does not take one, it stays where
  it is and keeps working.
- Order in which agent search looks for a key: typed in this run, saved, `FLOWN6_AGENT_API_KEY`,
  the provider's variable (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `FLOWN6_API_KEY`).

### Keys of the AI services (ADR 0071)

- The keys of the services for transcription and translation use the same store (entries
  `ai-transcription`, `ai-translation`, each bound to the address of its service). `ai.json` holds
  no key any more; `AiSettings::read` fills the keys in, `AiSettings::write` puts them away, so
  Processing, the command line and nodes work unchanged.
- These keys are **always saved** once entered – there is no "this session only": enrichment runs
  unattended and in other processes, where a key held in memory would not arrive. The same warning
  is shown at the key field as soon as a key is entered or saved.
- A node started with its own configuration folder (`flowN6 node --config`) keeps its keys in
  `keys.json` there, by the rule above; it often runs under another account than the user who
  set it up, and the system key store is per account.
- Portable mode on a computer without a system key store: a new key is refused with a message; a
  key an older version left in `ai.json` stays there and keeps working.
- Keys in `ai.json` of older versions move over when the settings are first shown or saved.

## Rejected

- **A warning only, keys stay in plain files.** A warning does not protect a file that ends up in
  a profile backup or on a copied disk. The system store does, at the price of one dependency.
- **Encrypting the file with a key of our own.** The key to the key would have to lie next to it.
- **An extra confirmation dialog when saving.** The user must tick the box anyway; a visible
  warning at that place is read, a second click is clicked away (same decision as for the network
  note in FLOW Identify).
- **One shared choice of provider and model for both programs.** Saves one selection, but couples
  two tasks with different demands on the model.
- **Dropping the approval per case** because access data is saved: it protects the case, not the
  key.

## Consequences

- Rule 2: FLOW Explore opens no connection until agent search is set up. After that it connects
  only to the chosen model, when the user asks a question or presses **Test model**. "Test model"
  itself connects to the address in the form on the user's explicit click, before setup.
- Rule 9 is met again for saved keys wherever the system offers a key store; the plain file is
  the declared exception with a warning.
- New dependency `keyring` (MIT/Apache-2.0) with `zbus`/`secret-service` on Linux (pure Rust, no
  libdbus), `windows-native-keyring-store` on Windows and `security-framework` on macOS. It talks
  to local system interfaces only.
- On Linux the first access may show the unlock prompt of the key ring; the calls run on their own
  thread with a time limit and never on a worker of the async runtime.

## Checked

- `cargo test -p flown6-keys` and `-p flown6-view --lib analyse`: file store binds a key to its
  address, 0600, nothing saved without a store, explicit folder → file, migration from
  `identify.json`.
- `cargo test -p flown6-ai --lib settings`: keys of the AI services in the store and not in
  `ai.json`, bound to the address, removed when deleted, moved over from older files; without a
  store an old key stays and a new one is refused.
- `cargo test -p flown6-view --test agent`: not set up → `403` without a connection, also with a
  proposal from `identify.json`; a typed key only in memory; "Save key" writes it to the store and
  never to `agent.json`; never in a response; key not offered to another address; "Forget key";
  "Remove setup"; settings of older versions are taken over and their key moved; "Test model"
  against a local stub saves nothing.
- `cargo test -p flown6-view --test launcher`: FLOW Identify shows the saved configuration without
  keys, keys of older versions move out of `identify.json`.

## Open

- The system key stores themselves are exercised only by the ignored test
  `cargo test -p flown6-keys os_store -- --ignored` (run it on the platform in question). On
  Windows the Credential Manager was checked with a separate round-trip program.
- Anthropic through its OpenAI-compatible interface is not tested against the real service.
