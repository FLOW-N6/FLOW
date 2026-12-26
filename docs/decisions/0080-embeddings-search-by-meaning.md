# ADR 0080: Embeddings – search by meaning

Status: accepted, implemented except for the points under “Open” (2026-11-23) · extends: 0071
(AI services), 0045 (agent search), 0012 (record key), 0079 (server mode)

## Context

Full-text search finds words. It does not find a message that says the same thing in other
words or in another language, and it finds no image by what it shows. Language models that turn
a text or an image into a vector ("embedding") make both possible: what is close in meaning is
close as a vector.

Constraints:

- The case file is evidence and stays unchanged; annotations live in the sidecar. Vectors are
  neither: they can be computed again at any time from the case and a model.
- Row numbers change when a case is processed again; `record_key` does not (ADR 0012).
- Models of this kind need a graphics card. Labs run them as a service (vLLM and the like).
- Millions of records must stay workable.

## Decision

### A derived file per case

- Vectors live in **`case.vectors`** next to `case.db` (`flown6_case::vectors`), an SQLite
  file. It is never part of the evidence, never in the sidecar, and may be deleted and created
  again at any time.
- One vector per **distinct content**: a text by the SHA-256 of the embedded text, an image by
  the SHA-256 of the media file. Records point to vectors through their `record_key`
  (`refs`). A text that occurs in 10,000 records is embedded once.
- A file holds vectors of exactly **one model and length**; both are written into it together
  with the request form. Another model means computing again (`--redo`).
- Vectors are L2-normalised and stored as **one signed byte per dimension**. The dot product
  of two stored vectors is the cosine similarity to about two decimal places, at a quarter of
  the size of 32-bit floats (512 dimensions: 512 bytes per content).
- A **case with several exhibits** has one file of its own, `fall.index.vectors` next to the
  case index: its records carry the keys of the case, not those of the exhibit. Because a
  vector belongs to a content and not to a record, creating it takes over every vector an
  exhibit's `case.vectors` already holds (same model and length) and only asks the service
  for what is new. An exhibit added later needs only its own contents.
- Search is **exact**: every vector is compared, best first. No index structure that has to be
  built, can go stale or adds a dependency. If cases outgrow that, an approximate index can be
  added on top of the same file.
- The comparison runs **on several cores** (addendum 2026-11-26): the rows are split into
  ranges of row IDs (four per thread, taken in turn, so a thread whose ranges hold mostly the
  other kind does not hold up the rest); every thread reads its ranges on its own read
  connection and keeps its own best list; the lists are merged. Ties are broken by the row, so
  the hits are identical for any number of threads. Below 20,000 rows one thread. Threads per
  search: the cores, at most 8 (beyond that the scan is bound by memory bandwidth), configurable
  (`vectorSearchThreads` in `flown6-defaults.json`, `flowN6 view --vector-threads`); searches at
  the same time: cores ÷ threads (1–8). A search whose request is dropped (the client left, a
  new search replaced it) stops within a few thousand vectors.

### What is embedded

- **Text**: the text fields of a record's data, one per line with their field name, at most
  2,000 characters. Values that are no language (hashes, long identifiers, numbers) stay out.
  Records with fewer letters than `minChars` (default 20) are skipped.
- **Images**: the thumbnail the case already holds (`media.thumb`), so no image is read from
  the store or the image again and requests stay small.

### The service

- Settings: section `embeddings` in `ai.json` (FLOW › Settings › AI services): address, model,
  key (in the key store, name `ai-embeddings`), vector length, images yes/no, "after
  Processing". Off by default. The general AI switch applies.
- Interface: `POST <base>/embeddings` as OpenAI defines it. An address without a path gets
  `/v1`.
- Two request forms, tried in this order (`flown6_ai::embed`):
  - `messages`: one item per request, the instruction as system message. This is how
    multimodal embedding models (e.g. Qwen3-VL-Embedding on vLLM) are asked, and the only form
    that takes images.
  - `input`: a list of texts per request, for services that know nothing else. Images are then
    left out, with the reason in the summary.
- A stored item gets the instruction `Represent the user's input.`, a query
  `Retrieve images or text relevant to the user's query.` (both can be set).
- **Vector length**: the client shortens the vector to the wanted length (default 512) and
  normalises again. That keeps quality only with models trained for it (Matryoshka), which the
  settings say. `0` keeps what the model gives.
- Requests run in parallel (`endpoint.parallel`, default 8); the service batches them.
- Cloud addresses need the same consent as the other AI services; every run is written to the
  activity log of the case (`ai.embed`: model, length, host).

### When

- **FLOW Process**: option "Create embeddings for search by meaning", after AI enrichment (so
  transcripts and translations could be included later). A failure never fails the run.
- **`flowN6 run --embed`** and **`flowN6 embed <case.db | case folder>`** (`--only
  text|images`, `--redo`, `--limit`). A run continues where an earlier one stopped: content
  that already has a vector is not sent again.
- **Case with several exhibits**: after an exhibit was added with the option set (or, for a
  batch, after its one index build when the exhibits have embeddings or the settings ask for
  them after every run), Processing fills the file of the case.
- **FLOW Explore**: the panel "By meaning" offers "Create embeddings" for a case that has none,
  and "Complete embeddings" / "Compute again" for one that has (`POST /api/embed/run`,
  `/api/embed/cancel`; progress in `/api/embed/status`). The run is the same as on the command
  line, in the background of the viewer, one per case. At the browser access (ADR 0079) it
  needs the right to work on the case.
- **Waiting and cancelling**: the run first asks the service how it wants to be asked (phase
  `probe`, at most 60 s; long enough for a service that loads its model on the first request).
  Batches wait up to 5 min. Cancelling ends requests in flight within a quarter of a second, also
  on a service that accepts the connection and never answers; cut-off requests are not counted as
  errors.

### Using them (FLOW Explore)

- `GET /api/embed/status`, `/api/embed/search?q=…`, `/api/embed/similar?key=<record_key>`.
- Button "By meaning" next to the search box opens a panel with the closest records (summary,
  collection, time, similarity; images with their thumbnail). A hit opens through its record
  link (`#r=<record_key>`, ADR 0079).
- Context menu "Find similar content": from the stored vectors alone, no service needed.
- Agent tool `semantic_search`; with a search scope only hits within it (ADR 0045, addendum
  2026-11-26). Scores are clamped to [-1, 1] (int8 rounding could exceed 1).
- A query text is sent to the embedding service; nothing else leaves the machine. Hits are
  shown as what they are: a model's suggestion with a score, never a filter that hides
  records.

## Consequences

- No new dependency (SQLite, the existing HTTP client; `base64` was already in the tree).
- The file is not copied by "Hand over …" (portable case); it can be created again there.
- A case processed again keeps its vectors: `record_key` and content hashes are stable; only
  new content is embedded.
- Exact search reads the whole file per query: about linear in the number of distinct
  contents, divided by the threads of the search.

## Open

- Not run against the real service yet: the stand-in in the tests speaks both request forms,
  but the exact `messages` body for Qwen3-VL-Embedding on vLLM (system message,
  `add_generation_prompt`) follows the model card and is unverified.
- Transcripts and translations from the sidecar as text to embed.
- An approximate index for cases with tens of millions of distinct texts.
- Search by meaning as a filter of the data table (today: its own panel).

## Addendum 2026-11-27: "By meaning" without a service (geo-rel G14)

Without an embedding service the **By meaning** button is no longer hidden: it is shown as
switched off, its tooltip says that an embedding service is needed, and a click opens the panel,
which explains it and links to the AI settings. FLOW Explore now serves the AI settings and
models (`/api/ai/config`, `/consent`, `/test`, `/models…`) like FLOW and FLOW Process, but not
the AI service for other machines (`/api/ai/service/v1/…`); the browser access of the server mode
does not reach them. Where a server does not offer them (a build without AI), the panel names
FLOW instead of linking. After the settings close, the state is asked again.

## Addendum 2026-12-26: consent per case for a cloud service

Embeddings used only the consent in the settings (ADR 0071). They send the texts of all records, the
thumbnails of all images and every search text, so each case now needs its own consent as well, like
the enrichment and the agent search:

- Sidecar table `ai_embed_consent(host, author, granted_at)`, granted and revoked with an entry
  `ai.consent` ("search by meaning") in the activity log. It is separate from `ai_consent`: an
  approval of transcription and translation named voice messages and texts, not images, and does not
  cover embeddings even at the same host. The consent is for exactly the host; another one asks again.
- `flown6_ai::embed::run` and `query_vector` refuse before any connection, so Processing, FLOW
  Explore, the agent's `semantic_search` and the command line are all covered. "Similar content"
  needs no service and stays available. Local services need no consent, as before.
- **FLOW Explore:** the panel "By meaning" shows what would be sent and where, with **Approve for
  this case** and **revoke** (`POST /api/embed/consent {on}`, administrators only in server mode).
- **FLOW Process:** a checkbox under the option; the run request carries the approved hosts
  (`embedCloudHosts`), and the run records the consent for the exhibit and for the case.
- **CLI:** `--approve-cloud` for `flowN6 embed` (also `--query`) and `flowN6 run --embed`. Without it
  they fail and name the option; `run --embed` does so before the run starts.
- Cases with embeddings from a cloud service keep them; search by text asks for the consent once.
