# ADR 0071: AI services – transcription of voice messages and translation of texts

Status: accepted, implemented (2026-11-17) · extends: 0034 (network mode), 0045 (agent search),
0062 (default settings) · changes: rule 2 (no network) for the enrichment, like 0045

## Context

Mobile phones hold many voice messages and chats in foreign languages. Investigators listen to
and translate them by hand. An earlier prototype transcribed voice messages with Whisper and
translated chats with a language model; its measurements are the basis of the checks below:

- without speech detection, Whisper-type models invent text on silence, noise and music (“Thank
  you.”, subtitle credits), and with a wrong language they translate silently instead of
  transcribing;
- `large-v3-turbo` on the CPU runs at about real time; a graphics card is 15–60× faster.

Practice: several processing computers without a graphics card and one with. Air-gapped
networks are common. Results must be traceable to model and service.

## Decision

### 1. One client, three places where the work is done

Transcription and translation each choose (`ai.json`, AI settings in FLOW):

| Choice | What | Interface |
| --- | --- | --- |
| **Off** (default) | nothing | – |
| **Existing service** | a server in the LAN or the cloud | OpenAI-compatible `POST …/audio/transcriptions` (multipart, `verbose_json`); for translation LibreTranslate-compatible `POST /translate` or an OpenAI-compatible language model (`/chat/completions`) |
| **AI machine in the FLOW network** | a paired FLOW computer with the role **AI** | the same interfaces under `/api/ai/service/v1/…`, over the mutual TLS of network mode |
| **Install on this computer** | FLOW downloads models and runs them itself | in-process |

A FLOW node serves its local engine with the **same** interfaces FLOW uses for foreign services
(`flown6_ai::service`), so the client side is one path (`flown6_ai::remote::Transport`: endpoint
or node). The node uses only its own settings and models; the client never chooses its model.

### 2. Local engine: candle (pure Rust)

- **Whisper** (OpenAI checkpoints in safetensors: tiny … large-v3, large-v3 turbo) and **T5** in
  quantized GGUF (**MADLAD-400 3B**, Apache-2.0, 400+ languages) with
  [candle](https://github.com/huggingface/candle) and `tokenizers`. No C++ toolchain, no Python:
  `flowN6.exe` cross-compiles as before (checked with the mingw build).
- Graphics card: cargo features `ai-cuda` (NVIDIA, needs the CUDA toolkit to build) and `metal`;
  the default build computes on the CPU. A separate CUDA build is the way for the GPU machine.
- Rejected for now: whisper.cpp/llama.cpp (C++ build per target, Vulkan SDK; duplicate ggml
  symbols when linking both) – for transcription taken up in ADR 0084 as a separate helper process, CTranslate2 (C++ build, CUDA only), ONNX Runtime (large native
  library per platform). NLLB-200 is not offered locally: its licence is CC-BY-NC, and candle
  has no NLLB/M2M-100; it remains usable as an existing service.
- Mel filter bank computed (librosa/Slaney, tested against reference values) instead of shipping
  the binary filter file.

### 3. Models: catalog in the repo, files never

- `flown6_ai::catalog`: id, task, engine, repository and revision on the model host, files,
  approximate size and memory, licence, note, recommendation (CPU/GPU). The models themselves are
  never in the repository (size, licences, update cycle).
- Download (`flown6_net::download`): HTTPS with redirects (signed CDN URLs), resume with `Range`,
  every file checked against the size and digest pinned in the catalog for a fixed commit (see
  addendum 2026-11-26). Mirror for closed networks: setting **Download from**.
- Installed: `<models>/<id>/flow-model.json` (files, size, SHA-256). The **model hash** (SHA-256
  over the sorted lines `name:sha256`) is recorded with every result.
- Air-gapped: **Export …** writes a package (`.flowmodel`, uncompressed ZIP), **Import** checks
  every file against the manifest. An own folder (`config.json`, `tokenizer.json`, weights) can be
  imported as a model of an engine; it is marked as imported.
- No executable code is downloaded: the engine is part of FLOW, only weights are fetched.

### 4. Speech detection and plausibility (for every service)

- Decoding: WAV directly, everything else with ffmpeg (the same external program as for video
  thumbnails). Energy-based speech ranges, pieces of at most 28 s cut in pauses, quiet speech
  raised to about −24 dBFS.
- Whisper's own `no_speech` probability is unusable with `large-v3-turbo` (always ≈ 0, measured).
  The certainty of its language detection separates speech from non-speech instead: speech in
  0 dB noise and under music ≥ 0.98, noise, music, cello, dial tone 0.36–0.81 (measured on the
  prototype's test set). Pieces below 0.7 (below 0.5 for pieces under 3 s: one-second speech
  measured at 0.71) are not decoded and are kept as a note `no-speech:<p>`.
- Greedy decoding; fallback with temperature 0.4/0.8 and a fixed seed when a piece repeats itself
  (compression ratio > 2.4) or the model is unsure (log-probability < −1), as in the reference
  implementation; so the same input on the same model gives the same text.
- `flown6_ai::quality` on every transcript, also from foreign services: subtitle credits, a lone
  “you” and pure punctuation are removed; a lone phrase of thanks only if the engine doubts speech
  or the segment is longer than such a phrase can be (> 4 s, measured: dial tone 26 s → “Thank
  you.”); repetitions are shortened; too much text for the duration and doubtful parts are marked.
  Removed text stays as a note on the segment, never silently.
- Translation with MADLAD-400 sentence by sentence and longer sentences clause by clause: the
  model drops everything after the first sentence (measured: “… buluşalım. Parayı getir.” lost
  “bring the money”). Completeness before fluency.
- Language of texts: `whatlang` (no model). Texts in the target language and with fewer than
  four letters are not translated.

### 5. Results: in the sidecar, content-addressed

- `flown6_case::enrich`: tables `ai_transcripts` (key: SHA-256 of the audio medium),
  `ai_translations` (key: SHA-256 of the original text + target language), `ai_text_refs`
  (record key + field → text), `ai_runs`, FTS5 indexes over transcripts and translations.
- Content-addressed: the same voice message in two places or exhibits is transcribed once; a case
  with several exhibits (ADR 0033), `flowN6 merge` and the portable case (ADR 0032) take the rows
  as they are, only `ai_text_refs` is mapped with the record keys (like the annotations).
- Every row: status (`ok`, `empty`, `failed`, `unsupported`; translations `ok`, `same`,
  `failed`), language and certainty, segments with times, notes, engine, model, model hash,
  service, parameters, time, run.
- The case file is never written (tested). Results are enriched values (canonical-data-layer
  §4.7): the API returns `enriched: { kind: "transcript" | "translation", source, method }`.
- Each result is committed on its own; a cancelled run keeps what it did; a second run only does
  what is new; **Retry failed**; **Discard results** (`transcripts`, `translations`, `failed`,
  `all`). Every run and every discarding is in the activity log (`ai.enrich`, `ai.clear`) with the
  cloud hosts used.

### 6. What is enriched

- Recordings: audio media attached to chat messages (`thread_messages`), plus — scope **voice
  messages and recordings** — audio files recognised by path or name (voice-note folders, voice
  memos, recordings, call recordings, voice messages in downloads), without system, app and music
  folders; scope **all audio files**. Size limit as a stand-in for the length before decoding;
  the local engine also checks the length.
- Texts: the `views.chat.body` field of chat descriptions, and transcripts.
- Stops after five failures of the service in a row (service down, wrong key) instead of marking
  every item as failed.

### 7. When it runs

- **Processing**: phase **AI enrichment** after copying the media, before the case step (so the
  sidecar goes into the case with the exhibit). Option per run, default from the setting
  **Enrich new cases after Processing**. Media from the store, otherwise from the open image. An
  error never fails the run.
- **FLOW Explore**: **Settings › AI enrichment …** for an opened case or a case with several
  exhibits (media from all exhibits' stores and the image). Search and filters include the results
  immediately after the run.
- **CLI**: `flowN6 enrich <case|case folder> [--image] [--only] [--redo-failed]`,
  `flowN6 ai config|models|download|import|export|delete|transcribe|translate`.

### 8. Network, consent, keys

- Off: no connection, no model loaded. On, FLOW connects only to the configured services, the AI
  node, or (on **Download**) the model host.
- Local = loopback, private and link-local addresses, `localhost`, `*.local` (as ADR 0045); host
  names are not resolved. A cloud service needs consent **in the settings** for exactly that host
  (with author and time); without it every run is refused before a connection. Rationale for
  global instead of per case (ADR 0045): enrichment also runs in Processing, unattended, on nodes.
  The activity log of every enriched case names the hosts.
- *(Changed by ADR 0077: the keys live in the key store of the operating system, `ai.json` holds none.)*
  Keys in `ai.json` (mode `0600`), never in a response, never in a log or in the run settings of
  `ai_runs`.
- AI node: role `ai` in `net.json` (`flown6_net::Role::Ai`); `/api/ai/service/*` needs the role and
  the setting **This computer transcribes and translates for other FLOW computers**; all other
  `/api/ai/*` (settings, models) are blocked over the network. Jobs at the same time limited
  (`serve.parallel`, waiting up to 30 min, then 503). Audio goes over the TLS connection (no
  shares needed; voice messages are small).

### 9. Viewer

- Chat: transcript below the voice message (language, segments with times, notes), translation
  below the text (source → target language), ✦ and provenance in the tooltip; translations can be
  switched off. Record viewer: transcript below the player.
- Search covers transcripts, translated transcripts and translated texts (FTS5 in the sidecar,
  attached as `notes`); filter **AI enrichment**: only with transcript / only with translation.
  Both only when the sidecar has results (flag in `CaseCatalog`), so cases without enrichment
  keep their query plans.
- API: `GET /api/enrich/status`, `POST /api/enrich/lookup`, `POST /api/enrich/run|cancel|clear`;
  FLOW: `/api/ai/config|consent|test|models…`, service `/api/ai/service/v1/models|audio/transcriptions|translate`.
- Not in the HTML export (sql.js): it shows no enrichment.

## Consequences

- New crate `flown6-ai`; candle and tokenizers add about 15 MB to `flowN6` (measured on the
  Windows build). The viewer, Processing and the CLI contain the local engine.
- Rule 2 now also has an exception for the enrichment, under the same conditions as agent search:
  off by default, only configured endpoints.
- Without ffmpeg the local engine decodes only WAV; foreign services decode themselves.

## Checked

- `cargo test -p flown6-ai` (settings and keys, catalog, models: own folder, package round trip,
  tamper detection; WAV, resampling, speech ranges, pieces; plausibility; language detection;
  multipart; remote parsing; slots; mel filters against librosa).
- `cargo test -p flown6-case --lib enrich` (store, FTS, search incl. translated transcripts,
  filter, status, import with key mapping, clearing).
- `cargo test -p flown6-net` (download with redirect and resume).
- `cargo test -p flown6-view --test ai` — chat case with three voice messages and a ringtone,
  stub services: off → 403 without connection; only voice messages transcribed; “Thank you.” on
  “silence” removed; only foreign texts translated, the same text once; lookup, search (text,
  transcript, translated transcript, translation), filter, thread search; second run sends
  nothing; activity log; discarding; case file unchanged; cloud without consent refused.
- `cargo test -p flown6-view --test ai_node` — two FLOW instances over TLS: not offered → 503,
  `/models` of the node, engine error reaches the client, without role 403, settings not reachable
  over the network; with `FLOWN6_AI_TEST_MODELS` a real transcription through the node.
- Real models on a 32-thread CPU: Whisper large-v3
  turbo — German and Arabic (8 kHz Opus) FLEURS sentences correct, Polish voice message correct;
  MADLAD-400 — Russian, Turkish, Arabic, Polish to German; `flowN6 enrich` on a chat case end to
  end. Downloads of whisper-tiny, whisper-large-v3-turbo and MADLAD-400 with SHA-256 check.

## Open

- Not measured cleanly: speed on CPU (the machine was under heavy load); not tested on a real
  graphics card (no CUDA build made yet) and not between two physical machines.
- Thread count: candle uses all cores; measured, fewer threads (8–16) decode faster on the test
  machine. `RAYON_NUM_THREADS` sets it; no setting yet.
- No Silero VAD (would need ONNX); the language-certainty gate replaces it. Code-switching within
  one piece is transcribed in one language.
- Speaker separation (diarisation), word time stamps, and translating other text fields (e-mail,
  notes) are not part of this step.
- The viewer's audio player does not jump to a segment yet (times are shown).
- Translation keeps no context across messages of a chat (unlike a language model service).

## Addendum 2026-11-26: pinned model downloads

Until now every catalog model was fetched from the branch `main` and each large file was checked
only against the SHA-256 that the same host reported at download time. A changed repository or a
compromised host (or mirror) could therefore deliver other weights or another tokenizer, and the
check would pass.

- Every catalog entry is pinned: `revision` is a full commit id (40 hex digits), and every file
  carries its exact size and digest — the SHA-256 of the content for files kept in LFS/Xet
  (`lfs.oid`), the git blob id (SHA-1 over `blob <size>\0` + content) for small files kept in git
  (`oid`; the host publishes no SHA-256 for those).
- The download no longer asks the host's API for sizes or hashes; it fetches
  `<source>/<repo>/resolve/<commit>/<file>` and checks the result against the pin. A wrong size or
  digest discards the file (`.partial/<file>` is deleted) and the download fails; a leftover
  partial file larger than the pinned size is started over. A mirror (setting **Download from**)
  must serve exactly the pinned files.
- The manifest still records the SHA-256 of every file; the model hash is unchanged.
- A test checks that every catalog entry has a commit id and a full digest per file.
- Updating a pin (new model version): `GET <source>/api/models/<repo>/revision/main` → `sha`, then
  `GET <source>/api/models/<repo>/tree/<sha>` → `size`, `oid`, `lfs.oid` per file; the pins of
  2026-11-26 were read from both this listing and `…/revision/<sha>?blobs=true`, which agreed.
- Not re-tested with a real download after the change (the pinned values were not re-downloaded).

## Addendum (2026-11-26): earlier versions, consent per case

Follow-up (evidence integrity).

### Earlier versions are kept

A re-run, **Retry failed** or **Discard results** replaced transcripts and translations
(`INSERT OR REPLACE`, `DELETE`); a text cited in a report could no longer be retrieved.

- New sidecar tables `ai_transcripts_history` and `ai_translations_history`: the same columns plus
  `run_id`, `replaced_ms` and `replaced_by` (`rerun`, `clear`, `import`). Before a result is
  replaced or discarded, a row that has text goes there with its provenance (engine, model, model
  hash, service, parameters, time, run). Writing the same row again is not a new version; failed
  rows (no text) are not kept.
- `import` (case with several exhibits, `flowN6 merge`) copies the history, and keeps a source row
  that differs from the target's current one as an earlier version.
- The API returns the current result as before plus `history` (newest first); the viewer shows the
  current one and offers **n earlier versions** below it, each with model, run and when/why it was
  replaced. The tables are created with `CREATE TABLE IF NOT EXISTS` when a sidecar is opened:
  additive, older sidecars gain them on the next open.

### Consent per case for cloud services

The rationale for global consent (§8: "enrichment also runs in Processing, unattended, on nodes")
was checked. It explains why the settings carry the consent for a host, but not why one approval
should cover every case: enrichment sends the voice messages and texts themselves, more than agent
search sends. Each case therefore now needs its own consent, like agent search (ADR 0045), in
addition to the consent in the settings:

- Sidecar table `ai_consent(host, author, granted_at)`; granting and revoking is logged as
  `ai.consent`. `flown6_ai::enrich::run` refuses before any connection when a cloud host of
  transcription or translation has no consent of this case. Local services and AI nodes in the own
  network need none (unchanged).
- **FLOW Explore:** the enrichment dialog shows the missing approval with **Approve for this case**
  (`POST /api/enrich/consent {on}`, administrators only in server mode) and offers **revoke**.
- **Processing (unattended, also on nodes):** the consent is given when the run is started — the
  checkbox **Approve sending the content of this case to …** appears under the enrichment option
  when a cloud service is set (`enrichCloudConsent` in the run request); the run records it in the
  new case's sidecar with the starting person, then enriches. Without it the enrichment of that
  case is refused and logged; the run itself does not fail.
- **CLI:** `flowN6 enrich --approve-cloud`.
- Embeddings (ADR 0080) still use only the consent in the settings; not changed here.

## Addendum 2026-11-27: translation target at the first setup (agent-ai F15)

The default translation target is English (the product's default language) instead of German.
While no AI settings were saved on this machine (`ai.json` missing, `firstSetup` in
`/api/ai/config`), the settings dialog proposes the UI language as target (its ISO 639-1 code,
e.g. `zh-Hans` → `zh`), falling back to `en`. Saved settings are never changed.

## Addendum 2026-12-25: a run's consent names the host

A run can be carried out by another computer (FLOW node) whose AI settings name a different
service than the one shown when the run was started. The run request therefore carries the hosts
the person approved (`enrichCloudHosts`, in place of the yes/no `enrichCloudConsent`). The
executing computer records the consent only if its own service is one of them; otherwise it sends
nothing, says so in the run's log and completes the case without enrichment. The form shows the
host of the chosen node, taken from the node status; older nodes do not report it.

## Addendum 2026-12-26: embeddings, and no consent from an orchestrator

- Embeddings now need the consent of the case too (ADR 0080, addendum 2026-12-26).
- A run that an orchestrator submits to a node no longer carries approvals: the node drops
  `enrichCloudHosts` and `embedCloudHosts` (ADR 0034, addendum 2026-12-26). This replaces the part of
  the addendum of 2026-12-25 in which the form showed the host of the chosen node for approval. The
  form now says who can approve; the run completes without the enrichment and its log says the same.
