# The canonical data layer: specification for adoption

This document describes the canonical data layer in enough detail for an
application to rebuild it. The user interface then runs on it unchanged. The
FLOW Explore keeps its data compatible with this layer; a reference
implementation on PostgreSQL with a search index serves as the template.

It is written for an agent or developer who does **not** know the reference
implementation. Everything needed is in here.

**As of:** 2026-10-29. Based on the baseline migration
`0001-baseline-2026-10`. Canonical projection version 5, search index mapping v6.

---

## 0. Summary

- Every evidence source (a device, an export) is mapped onto **three tables**:
  `source_collections` (navigation), `artifact_records`
  (records) and `artifact_threads` (conversations).
- The user interface knows **no source format**. Lists, search, viewer,
  timeline, map, gallery, tagging, reports and export work
  exclusively on these tables and what is derived from them.
- A record is identified by the pair **`(source_id, record_key)`**.
  `record_key` is unique within the source and **stable** across
  re-imports. Annotations hang on it.
- The user interface speaks a **read API** (section 6). Whoever rebuilds the
  layer must serve these routes with the same shapes.
- Format knowledge lives exclusively in the **adapter** (importer). It writes
  the three tables. Everything after that is format-free.

```
 Raw source data ──▶ Adapter ──▶ source_collections ─┐
 (any format)    (format-specific)  artifact_threads ───┼──▶ Derivations ──▶ Read API ──▶ User interface
                                   artifact_records ───┘   (counters, search index,
                                                             texts, previews)
```

---

## 1. Terms

| Term | Meaning |
|---|---|
| **Case** (`case_group`) | The investigation file. It groups several sources. Permissions are granted per case. |
| **Source** (`source`, table `cases`) | An imported evidence source, e.g. a device or an export. Its identifier is `source_id` (UUID as text). |
| **Collection** (`collection`) | One artifact type within a source, e.g. "WhatsApp messages" or "Call log". Key: `(source_id, kind)`. In `artifact_records` the key is called `collection_key`. |
| **Category** | The top-level category of the navigation (section 3.1). |
| **Record** (`record`) | One artifact, e.g. a message, a call, an image, a location or a web entry. |
| **Thread** (`thread`) | A conversation that groups messages. Key: `(source_id, collection_key, thread_key)`. |
| **Origin type** (`source_type`) | Where the source comes from. The adapter assigns it, e.g. `mein-format`. |
| **Engine** (`source_engine`) | Storage form of the source. One is enough for a rebuild: `canonical-only` (section 7). |
| **Enriched** | Everything that does not come from the source: OCR, translation, computed hash, AI result, geocoding. The user interface marks such values. The API must therefore deliver them in a distinguishable way. |

---

## 2. Ground rules (binding)

| No. | Rule | Why |
|---|---|---|
| Q1 | `record_key` MUST be stable across re-imports. | Tags and comments hang on it. A new key makes work results silently disappear. |
| Q2 | Points in time are `timestamptz` with the correct zone. What the source delivers without a zone counts as UTC, unless the source states an assumption (`source_details.assumedTimeZone`). `time_label` records the raw text. | A zone error shifts entire sequences of events. |
| Q3 | Deleted records are taken over and marked with `is_deleted = true`, never left out. | Recovered data is often the most important. |
| Q4 | Provenance is preserved: `source_table`, `source_record_id`, `path`, `raw_ref`. | Without provenance a finding is not reliable. |
| Q5 | Skipped records are reported (`cases.import_error`, `import_skipped_count`), never silently discarded. | Gaps must be visible. |
| Q6 | Values are not invented. If a direction is missing, it is `unknown`. If a name is missing, the field stays empty. Empty strings are stored as `NULL`. | The user interface presents values as fact (bubble left or right). |
| Q7 | Coordinates exist only as a valid pair. Half a pair, a non-finite value or a value outside the valid range yields `latitude = longitude = NULL`. | Half a point makes a wrong map. |
| Q8 | A `path` is only served if, after `realpath`, it lies under a root of the source (section 4.6). | The file comes from a foreign export. No escaping from the source directory. |

---

## 3. Data model

The types are PostgreSQL types. Another database is possible as long as
semantics and keys stay the same. All tables live in the schema
`app_public`. Every canonical table has a foreign key
`source_id → cases(id) ON DELETE CASCADE`. When a source is deleted,
its entire canonical data set disappears with it.

### 3.0 `cases`: the source (only the part the layer needs)

| Column | Type | Meaning |
|---|---|---|
| `id` | text PK | `source_id` |
| `case_group_id` | text | Case |
| `case_name`, `source_name` | text | Display names of case and source |
| `source_type`, `source_engine` | text not null | Origin type and storage form. Lowercase letters, digits and `-` are allowed. |
| `source_path` | text | Import path. Its directory is a file root (section 4.6). |
| `source_details` | jsonb `{}` | Free-form details from the adapter. Evaluated are `fileRoots: string[]` (additional file roots), `assumedTimeZone` (IANA), `importBalance` and `intake`. |
| `imported_at` | timestamptz | Time of the import |
| `import_status` | text `idle` | `idle` \| `queued` \| `running` \| `completed` \| `failed` |
| `import_substep` | text | `extraction` \| `source_collections` \| `canonical_artifacts` \| `elastic_index` \| custom phases |
| `import_progress_current/_total` | int | Progress |
| `import_error`, `import_skipped_count`, `import_error_samples` | | Warnings (Q5) |
| `import_heartbeat_at` | timestamptz | Sign of life, at least every 20 s. If it is missing for 3 minutes, the import is considered crashed. |
| `search_backend_status` | text | `pending` \| `ready` \| `degraded` |
| `preview_warmup_status` | text | `pending` \| `running` \| `ready` \| `degraded` |

### 3.1 `source_collections`: navigation

Primary key: `(source_id, kind)`. There is one row per collection of a
source.

| Column | Type | Required | Meaning |
|---|---|---|---|
| `source_id` | text | yes | |
| `kind` | text | yes | Key of the collection, corresponds to `artifact_records.collection_key`. It should be the same across sources of the same type, so that "the same collection" merges across sources. |
| `label` | text | yes | Label in the sidebar |
| `category_key` | text | yes | `communication` \| `locations` \| `media` \| `documents` \| `web` \| `technical` \| `activities` \| `other` |
| `category_label` | text | yes | Label of the category |
| `category_order` | int `999` | | Order of the category |
| `item_order` | int `999` | | Order within the category |
| `adapter_key` | text | yes | Identifier of the adapter (free-form) |
| `viewer_kind` | text `generic` | | Which viewer shows the record (section 3.6) |
| `layout` | text `standard` | | `standard` (table) \| `messages` (chat view). `messages` only together with `viewer_kind = messages` and written threads. |
| `item_count` | int `0` | | Counter in the sidebar |
| `default_sort_column` | text | | Default sort (API column name, usually `eventAt`) |
| `default_sort_direction` | text `desc` | | |
| `time_start_column`, `time_end_column` | text | | Time fields for time filter and timeline |
| `field_order` | text[] `{}` | | Order of the raw fields in the detail view |
| `source_table`, `source_artifact_id` | text | | Back-reference into the source (Q4) |
| `metadata` | jsonb `{}` | | See below |
| `classification_provenance` | jsonb | | Who decided the classification, e.g. `{ "decidedBy": "adapter" }` |

**`metadata`: keys the user interface reads**

| Key | Type | Effect |
|---|---|---|
| `subcategoryKey` | string | Groups collections within a category into an expandable block, e.g. `chats`, `call-logs`, `contacts`, `email`, `instant-messages`. |
| `subcategoryLabel` | string | Label of the block. If missing, the key is shown. |
| `subcategoryOrder` | number | Order of the blocks |
| `appFamily` | string | App identifier (`whatsapp`, `signal`, `telegram` …). Collections from **different sources** with the same `appFamily` appear as **one** entry in the app sidebar. The conversation view merges them. |
| `hidden` | boolean | The collection remains queryable but is not shown in the sidebar or in any category or "All" list (helper tables). |
| `conversationCount`, `messageCount` | number | Counters on chat collections |
| `columnPreset` | string | Named column preset of the user interface (optional) |

A view `artifact_collections` renames the columns (`kind →
collection_key`, `label → collection_label`, `category_key →
semantic_category_key`, `viewer_kind → artifact_type`, `item_count →
record_count`). Only `source_collections` is written.

**Fixed subcategories of `media` and `documents`**

In these two categories `subcategoryKey` is not free-form. It follows the file type of the record
(MIME type detected from content, `semantic_fields.MimeType`), not the app the file comes from.
This way chat attachments (section 4.4) sit next to the files from the file system.

| Category | `subcategoryKey` | Label | File type (MIME) |
|---|---|---|---|
| `media` | `images` | Images | `image/*` |
| `media` | `video` | Video | `video/*` |
| `media` | `audio` | Audio | `audio/*` |
| `media` | `media-other` | More | everything else, including no detected type |
| `documents` | `word` | Word | `application/msword`, `…wordprocessingml.document` (doc, docx), `application/rtf` |
| `documents` | `excel` | Excel | `application/vnd.ms-excel`, `…spreadsheetml.sheet` (xls, xlsx) |
| `documents` | `powerpoint` | PowerPoint | `application/vnd.ms-powerpoint`, `…presentationml.presentation` (ppt, pptx) |
| `documents` | `writer` | OpenDocument Text | `application/vnd.oasis.opendocument.text` (odt) |
| `documents` | `calc` | OpenDocument spreadsheet | `application/vnd.oasis.opendocument.spreadsheet` (ods) |
| `documents` | `impress` | OpenDocument presentation | `application/vnd.oasis.opendocument.presentation` (odp) |
| `documents` | `pdf` | PDF | `application/pdf` |
| `documents` | `text` | Text | `text/*` |
| `documents` | `documents-other` | More | other document formats, e.g. `application/vnd.apple.*` |

Rules:

- The order of the table is the order of the blocks (`subcategoryOrder`). A subcategory
  without records does not appear.
- An adapter either creates one collection per file type with this `subcategoryKey` or writes one
  shared collection; in the second case the read side derives the subcategory per record from the
  MIME type. The result must be the same.
- A record with files of different types (a message with an image and a video) counts in every
  matching subcategory, and once in the category.
- Default view: `media` as gallery, `documents` as table. The documents gallery shows the
  thumbnail of the first page, where one is available (section 6.3, `thumbnail`).

### 3.2 `artifact_records`: records

Primary key: `(source_id, record_key)`. Required fields are in bold.

| Column | Type | Meaning |
|---|---|---|
| **`source_id`** | text | |
| **`record_key`** | text | Stable key (Q1). Recommended: `<collection_key>:<source id>`. |
| **`collection_key`** | text | Must match a row in `source_collections`. |
| **`artifact_type`** | text | Domain type, e.g. `message`, `call`, `email`, `contact`, `location`, `image`, `video`, `audio`, `document`, `web-history`, `note`, `file` |
| **`semantic_category`** | text | Category, like `category_key`. The collection's category takes precedence (the API delivers `coalesce(c.category_key, t.semantic_category)`). |
| **`title`** | text not null | Display title. It comes from the source: subject, name, file name, start of the text. As a last resort it is `<collection name> <source_record_id>`; the user interface marks this form as a placeholder. |
| `summary` | text | Short summary without HTML |
| `body_preview` | text | Text preview. Up to about 1,200 characters is sensible; `semantic_fields` holds the full text. |
| `event_at` | timestamptz | **The** point in time. It feeds the timeline, time filter and default sort. |
| `time_start`, `time_end` | timestamptz | Time span (call start and end, appointment). `event_at` remains the start. |
| `time_label` | text | Time text of the source in raw form, not converted |
| `event_at_field` | text | The field `event_at` was taken from when the record's primary time field is empty and `event_at` fell back to the next time field with a value (section 4.2). NULL when `event_at` comes from the primary field or is NULL. |
| `local_times` | text[] | Time fields of the record that hold local wall-clock time without a zone, kept as if UTC (section 4.2). NULL if there is none. |
| `direction` | text | `incoming` \| `outgoing` \| `unknown` (default `unknown`, never NULL) |
| `thread_key` | text | Assignment to `artifact_threads.thread_key` of the same collection |
| `sender_name`, `recipient_name` | text | Display names of the parties. Multiple values joined with `, `. |
| `sender_id`, `recipient_id` | text | Technical identifier: phone number, account ID, address |
| `account_id` | text | Own account on the device |
| `location_label` | text | Only real place or address information |
| `latitude`, `longitude` | double | WGS84, only as a pair (Q7) |
| `path` | text | Absolute file path. Content, preview and text come from here (section 4.6). |
| `url` | text | |
| `hash`, `hash_algo` | text | Hash in lowercase. Algorithm: `md5` \| `sha1` \| `sha256`. Without an algorithm, duplicate detection finds nothing. |
| `source_hash`, `source_hash_algo` | text | Hash from the source, when `hash` is a computed SHA-256 |
| `hash_origin` | text | `computed` if the application computed the hash itself (enriched) |
| `hash_note` | text | Why the hash does not cover the whole file: `not hashed: <reason>` (`hash` is NULL, e.g. a fully sparse file of several GB) or `partial: <reason>` (the hash covers only the first readable bytes, e.g. a recorded size larger than the allocated data plus the volume). The file keeps its record with name, size and times. NULL when the whole file was hashed. Such a partial hash is never used for duplicate detection. |
| `attachment_count` | int `0` | Number of attachments |
| `participant_count` | int `0` | Number of participants |
| `is_deleted` | bool `false` not null | Q3 |
| `semantic_fields` | jsonb `{}` | Domain fields, keys in PascalCase (section 3.7) |
| `raw_field_names` | text[] `{}` | Names of the raw fields |
| `raw_ref` | jsonb `{}` | Raw fields or a reference to the raw row (Q4) |
| `raw_values` | jsonb | Raw value per field where the stored value differs from what the source held: a failed conversion, a code mapped to a word, a placeholder made empty. Complements `time_label` for fields that are not times. NULL if there is none. |
| `origin` | text | Where the content was read from if not simply from the source file: `wal` = only in the SQLite write-ahead log next to the database, not in its main file. NULL otherwise. Never changes `record_key` or `source_record_id`. |
| `source_table`, `source_record_id` | text | Origin table and ID in the source. `source_record_id` is needed for previews and for jumps to a record. |
| `preview_kind` | text | `image` \| `video` \| `audio` \| `pdf` \| `text` \| `binary` \| NULL. Decides whether the gallery shows the record. Derive it from the MIME type or file extension. |
| `preview_strategy` | text | Always `canonical-path` for a rebuild |
| `preview_status`, `container_format`, `payload_codec` | text | Optional. State and packaging of the content. |
| `thumbnail_placeholder` | text | Optional: small placeholder (e.g. Blurhash) while the thumbnail loads |
| `image_width`, `image_height` | int | Image dimensions, once known |
| `event_group_key` | text | Optional, derived: the same message, mail or call from several stores within the same source (section 5) |
| `similar_key_strict/_normal/_loose`, `low_detail`, `icon_score` | | Optional, derived: similarity index of the gallery. NULL is allowed (section 5). |

**Indexes without which large sources (millions of rows) are not
usable.** Excerpt from the reference implementation; the sort pattern is `event_at DESC NULLS
LAST, record_key` everywhere:

- `(source_id, collection_key, event_at desc nulls last, record_key)` for
  lists per collection.
- `(source_id, event_at desc nulls last, record_key)` and `(source_id,
  coalesce(event_at, time_start, time_end))` for timeline and time filter.
- `(source_id, collection_key, thread_key, event_at)` for threads.
- `(lower(btrim(hash)), source_id, collection_key) where hash is not null`
  for duplicate detection.
- `(source_id, event_at desc nulls last, record_key, latitude, longitude,
  collection_key) where latitude is not null and longitude is not null` for
  the map.
- `(source_id, collection_key) where is_deleted` for the deleted counters.
- `(source_id, source_record_id)` for jumps via the source ID.
- A trigram index over the concatenated expression of `title`, `summary`,
  `body_preview`, `sender_name`, `recipient_name`, `account_id`, `url`,
  `path` and `location_label`. It serves as the search fallback.

### 3.3 `artifact_threads`: conversations

Primary key: `(source_id, collection_key, thread_key)`. The table is
only needed for collections with `viewer_kind = messages`.

| Column | Type | Meaning |
|---|---|---|
| **`source_id`, `collection_key`, `thread_key`** | text | Key. `thread_key` must match `artifact_records.thread_key` of the same collection. |
| **`artifact_type`, `semantic_category`, `title`** | text | As for the record. `title` is the conversation name. |
| `participants_summary` | text | Participants line in the list |
| `participant_count`, `message_count`, `attachment_count` | int `0` | Counters |
| `time_start`, `time_end` | timestamptz | First and last message. `time_end` feeds "last activity". |
| `time_start_label`, `time_end_label` | text | Raw time texts |
| `semantic_fields` | jsonb `{}` | Among others `ChatType` (`group` \| `direct` \| …), `ConversationTitle`, `Source` (app name) |
| `raw_ref` | jsonb `{}` | |

A thread without records appears as an empty conversation. Records with a
`thread_key` but no thread row end up in a substitute conversation with the
key as its title. Both are permitted, but count as findings (section 8).

### 3.4 `artifact_collection_stats`: counters (derived)

Primary key: `(source_id, collection_key)`. The table is computed from
`artifact_records` when the import completes or after every
rebuild.

| Column | Meaning |
|---|---|
| `semantic_category` | Category |
| `record_count`, `deleted_count` | Records, and how many of them are deleted |
| `min_event_at`, `max_event_at` | Time span |
| `updated_at` | Time of the computation |

Lists without a restricting filter take their `total` exactly from here and
do not count live (section 6.2). Navigation, counters and dashboard also
read from here.

### 3.5 Annotations (tags, comments)

Annotations belong to the case and point to a target:

| Field | Values |
|---|---|
| `target_type` | `artifact_record` \| `artifact_thread` \| `filesystem_node` |
| `target_source_id` | Source |
| `target_key` | `record_key` (record) or `thread_key` (thread) |
| `target_parent_key` | For a record, the `thread_key` of its thread, otherwise NULL |

Tables:

- `annotation_tags`: `id`, `case_group_id`, `label`, `color` (default
  `#6b7280`), `sort_order`.
- `annotation_tag_assignments`: target plus `tag_id`.
- `annotation_comments`: target plus `body`, `tag_id`, author and times, plus revisions.

Tags and comments are merged: every comment hangs on a tag assignment.
`tag_id` is required and, together with the target, refers to the assignment for the same target in
`annotation_tag_assignments`.

- Comment without a tag given: it gets the case's "Kommentar" tag (color `#6b7280`,
  case-insensitive; created if needed). The assignment is always created along with it.
- Assignment removed (individually, in bulk or together with the tag): its comments go with it. The wording
  remains traceable (revisions or log). Removing an assignment that has comments
  requires explicit confirmation (`deleteComments: true`), otherwise `409`.
- Comment deleted: the assignment stays.

Because of this link via `record_key`, Q1 is the most important rule.

### 3.6 `viewer_kind`: assigned values

| Value | Viewer | Expects |
|---|---|---|
| `generic` | Detail table (default) | nothing |
| `messages` | Chat bubbles with thread | `thread_key`, thread rows, `direction`, `sender_name` |
| `emails` | Header, text, attachments | `sender_name`, `recipient_name`, `body_preview`, full text in `semantic_fields.Body` or `HtmlBody`, header lines in `Headers` |
| `calls` | Call details | `direction`, parties, `time_start`/`time_end` or the duration in `semantic_fields` |
| `locations` | Map and detail | Coordinate pair |
| `web` | URL, title, excerpt | `url` |

An unknown value is not an error: the user interface falls back to
`generic`.

Media (image, video, audio, document) need no `viewer_kind` of their own.
There, `preview_kind` selects the viewer.

### 3.7 `semantic_fields`: keys with a fixed meaning

All other keys are free-form and appear in the detail view.

| Key | Meaning |
|---|---|
| `ParentRecordKey` | For an attachment: `record_key` of the message it belongs to (section 4.4) |
| `MimeType` | Media type of a file record |
| `Identifier` | App-specific message ID, jump target of `ReplyToRecordKey` |
| `ReplyToRecordKey` | Reply reference |
| `QuotedMessage`, `QuotedMessageTime` | Quoted message |
| `Reactions` | Reactions (text) |
| `ChatType` | On the thread: `group` \| `direct` \| … |
| `ConversationTitle` | Title of the thread according to the source |
| `Source` | App name, as the source calls it |
| `Body`, `HtmlBody`, `Headers` | Full text, HTML body and header lines of an email |
| `Partners` | Counterparties (dashboard "Top Messaging Parties") |
| `SourceLocation` | Location in the source, e.g. `Table: X (Id: 42)` |
| `CoordinatePlausibility`, `CoordinatePlausibilityReason` | Check result for the coordinates (null island, value range) |
| `LocationType` | Type of a location |
| `FileSize`, `FileExtension`, `Filename`, `ImageFormat` | File details for gallery and viewer |
| `IsCarved` | Recovered from unallocated space |
| `TimeZoneAssumed` | The time was read with an assumed zone (Q2) |

---

## 4. Relationships and rules in detail

### 4.1 Keys

- A record: `(source_id, record_key)`. For lists spanning several sources
  the user interface sends keys as a pair `<sourceId>:<recordKey>`. A
  bare key applies in every requested source.
- A collection: `(source_id, kind)`. Across sources the user interface
  merges collections with the same `kind`
  (`NavigationSection.items[].collectionKeys`), apps additionally via
  `appFamily`.
- A thread: `(source_id, collection_key, thread_key)`. Across sources
  it is called `conversationKey`. The server assigns its form; the user interface
  treats it as an opaque string.

### 4.2 Time

- What counts for time filters is `coalesce(event_at, time_start, time_end)`.
- Intervals are half-open: `timeFrom` inclusive, `timeBefore` exclusive.
  `timeTo` (inclusive) remains for old callers. Both together yield `400`.
- `undated=include|only|exclude` controls records without a point in time.
- Hour and weekday filters (`hoursOfDay`, `weekdays`) apply in the
  zone `tz` (IANA, default UTC). The user interface sends its display zone.
- Timestamps go out as ISO text with offset (`event_at::text`).
  Fractions are truncated to milliseconds.
- Epoch values are only read with an explicitly stated unit. The
  unit is never guessed from the order of magnitude.
- File-system times that the file system stores as local wall-clock time
  without a zone (FAT, exFAT entries without the offset flag, classic HFS)
  are kept as if they were UTC and flagged: `local_times` of the source file
  names the affected times (`mtime`, `ctime`, `atime`, `btime`). The user
  interface marks them "local time, zone unknown" and does not convert them
  into the display zone.
- The same applies to time fields of a record whose source writes local
  wall-clock time without a zone (syslog without a year and zone, chat
  exports, trash info files, connection logs, EXIF capture time without an
  offset): they are kept as if they were UTC, `local_times` of the record
  names them, and they appear on the timeline marked "local time, zone
  unknown", never converted. A value that carries its own offset is not
  local.
- `event_at` is the first time field of the record with a value: when the
  primary time is empty, the next time field in timeline order takes its
  place and `event_at_field` names it (shown in the detail view). This is the
  same rule as `coalesce(event_at, time_start, time_end)`.
- File-system times keep their sub-second part where the file system has one
  (NTFS, ext4, XFS, Btrfs, APFS, F2FS: milliseconds; FAT and exFAT: 10 ms).
  NTFS keeps a second set of times in `$FILE_NAME`; they are kept next to the
  `$STANDARD_INFORMATION` times as `fn_times` (`fn_mtime`, `fn_ctime`,
  `fn_atime`, `fn_btime`). A difference between the two sets is a sign of
  changed time stamps (timestomping).
- Where a source stores different units or epochs in the same column without
  any schema signal, a unit chosen by the order of magnitude is a documented
  exception: the description names the reason, and the untouched value goes
  into `time_label`, never the scaled one.

### 4.3 Deleted

`is_deleted` is visible and filterable (`onlyDeleted`, `includeDeleted`;
default: deleted records are shown as well). The navigation shows `deletedCount`
per entry.

### 4.4 Attachments

An attachment is a **record of its own** in the same source with these fields:

- `semantic_category = 'media'`, or `'documents'` for documents; the subcategory
  (Images, Video, Audio, Word, PDF …) follows the file type, see section 3.1;
- `path` (absolute, within a file root), `hash`, `hash_algo`,
  `preview_kind`;
- `semantic_fields.ParentRecordKey` = `record_key` of the message;
- `thread_key` = thread of the message.

The message itself carries `attachment_count`.

This way attachment resolution, content, thumbnail, gallery, search,
map and report work without a special path.

### 4.5 Back-reference attachment → message

The detail route delivers `parentMessage` with `{ recordKey, collectionKey,
collectionLabel, threadKey, title, eventAt, via }`. `via` is
`parent-record-key`, `source-attachment` or `same-record`.

### 4.6 File access (`path`)

The server only serves a file if `realpath(path)` lies under one of
these roots:

1. the directory of `cases.source_path`, or `source_path` itself if
   it is a folder;
2. every root from `source_details.fileRoots`;
3. the source's extraction directory in the cache.

A symlink that points outside counts as outside. A relative,
missing or outside path yields `404`, never a foreign file.
The same applies to thumbnail, text, Office preview, warmup and report.

### 4.7 Enriched values

Values that do not come from the source are delivered by the API separately or
marked:

- `recognizedText` (OCR);
- `credentialFinding`;
- `hashOrigin = computed`;
- `titlePlaceholder: true`;
- translations with `enriched: { kind: "translation", source, method }`;
- `extracted-text` with `enriched: true`;
- linked contacts with `enriched: { kind: "linked" }`.

The user interface uniformly labels them as "enriched".

---

## 5. Derived structures

They are computed from the three tables and are never input from the adapter.
Each one except the counters is optional. If one is missing, the user interface must
still work.

| Structure | Content | When | Required |
|---|---|---|---|
| `artifact_collection_stats` | Counters per collection (3.4) | Import completion, rebuild | **yes** |
| Search index per source | One document per record with `title`, `summary`, `body_preview`, `sender_name`, `recipient_name`, `account_id`, `url`, `path`, `location_label` plus the filter fields. The hit ID is `artifact_records:<sourceId>:<recordKey>`. | Import completion, substep `elastic_index` | no. The fallback is the database search over the same concatenated expression. The source then reports `searchBackendStatus: degraded`. |
| `record_texts` | Extracted document text and OCR, PK `(source_id, record_key, kind)`, `kind` = `document` \| `ocr`, `status` = `ok` \| `empty` \| `failed` \| `unsupported` | Background job | no. Without it there is no content search and no `recognizedText` column. |
| Thumbnails | WebP cache per record, key `recordKey`, sizes 150/320 etc. | On demand and through warmup | no. Generation on demand is sufficient. |
| `event_group_key` | Same message (direction, counterparty, text, ≤ 3 s apart), same email (Message-ID), same call (counterparty, start ≤ 3 s apart) from several stores | Rebuild | no. Without it `dedupe=within-source` has no effect. |
| Similarity index | `similar_key_*` (PDQ/vPDQ and color signature), `low_detail`, `icon_score` | Background job | no. Without it the gallery behaves like hash deduplication. |
| Embeddings | Vectors for semantic search (`artifact_record_embeddings`, `…_media_…`, `…_thread_…`) | Background job | no |

---

## 6. Read API for the user interface

All routes are case-scoped (`/api/cases/:caseId/…`). They check whether the
requested sources belong to the case and the user has access. A
foreign or unknown source yields `404`, never `403`, so that nothing is revealed
about its existence.

**General conventions**

- Error shape: `{ "error": "<text>", "code": "<identifier>", "details"?: …,
  "requestId": "…" }`. The user interface evaluates `code`. Identifiers:
  `auth_required` 401, `forbidden` 403, `not_found` 404, `validation_error`
  400, `sort_too_large` 400, `conflict` 409, `rate_limited` 429, `timeout`
  503 with `Retry-After`, `internal_error` 5xx.
- List response (`PagedRowsResponse`): `{ columns: string[], rows: T[],
  total, totalIsLowerBound?, offset, limit, hasMore }`.
  - `includeTotal=false` delivers `total: -1`; `hasMore` then follows from
    `limit + 1`.
  - `limit=0` only counts.
  - Filtered counts stop at 100,000, then
    `totalIsLowerBound: true` applies.
- A weak `ETag` and `Cache-Control: private, no-cache` are provided on
  navigation, counters, collections, lists, single record and threads. With
  `If-None-Match` the server answers `304`. The user interface relies on
  this to avoid loading twice; without an ETag it still works.
- **Long queries:** every list, counter, timeline and map route
  is additionally available as `POST <route>/query`. The body is a JSON object
  with the same parameters. The user interface switches to this form itself from 6,000 characters
  of URL length.
- Sorting: empty values come last in both directions. Text columns
  sort case-insensitively. For a sort without an index
  over ≥ 200,000 rows without a filter, the server answers with `400
  sort_too_large` (`sortColumn`, `rowCount`, `maxRows`). The user interface
  then sorts locally.
- Fields go out in **camelCase** (`record_key → recordKey`).

### 6.1 Navigation

| Route | Response |
|---|---|
| `GET /api/bootstrap?caseId=` | `{ user, cases, selectedCaseId, navigation: NavigationSection[] }` |
| `GET /api/cases/:caseId/sources` | Sources of the case (`CaseSource[]`: `id`, `sourceName`, `sourceType`, `sourceTypeLabel`, `importStatus`, `capabilities`, status fields from 3.0) |
| `GET /api/cases/:caseId/navigation?sourceIds=` | `NavigationSection[]` |
| `GET /api/cases/:caseId/artifacts/navigation-counts` | `{ byCategory, byKind, deletedByCategory, deletedByKind }`, each `Record<string, number>`. Same filters as the list (`q`, `timeFrom`, `timeBefore`, `recordKeys` …). Hidden collections do not count towards the category. |
| `GET /api/cases/:caseId/artifacts/collections?sourceIds=` | Collections (columns of the view `artifact_collections`) |

```ts
type NavigationSection = {
  id: string;            // category_key
  label: string;         // category_label
  items: Array<{
    kind: string;        // collection_key (merged across sources)
    label: string;
    count: number;
    deletedCount?: number;
    viewerKind: string;
    layout: "standard" | "messages";
    subcategoryKey: string | null;
    subcategoryLabel: string | null;
    subcategoryOrder: number;
    itemOrder?: number;
    columnPreset?: string | null;
    collectionKeys?: string[];   // all merged keys
    appFamily?: string | null;
    virtual?: "credential-findings";  // optional, enriched
  }>;
};
```

`capabilities` per source. For a rebuild this is fixed:

```json
{ "storage": "canonical-only", "hasFileSystem": false, "hasThreads": true,
  "previewStrategy": "canonical-path", "recordKeyPrefix": null,
  "canReclassify": false, "fileNodeTable": null, "hitTable": null,
  "messageTables": [] }
```

### 6.2 Record list: the core

`GET /api/cases/:caseId/artifacts/records` (and `POST …/records/query`).

**Parameters** (all optional):

| Group | Parameters |
|---|---|
| Scope | `sourceId` / `sourceIds` (comma-separated), `collectionKey` / `collectionKeys`, `orCollectionKeys` (OR with categories), `semanticCategory` / `semanticCategories`, `subcategoryKey`, `artifactType`, `threadKey`, `recordKeys` (pairs), `sourceRecordId` (exact), `hiddenCollections=exclude\|include` |
| Search | `q` (metadata and content texts from 3 characters; hits via content carry `contentMatch: true`), `qMode=advanced` (operator syntax, only with a search index, otherwise `409`) |
| Time | `timeFrom`, `timeBefore` or `timeTo`, `undated`, `hoursOfDay`, `weekdays`, `tz` |
| Place | `geoRegion` = JSON `{type:"rect",minLon,minLat,maxLon,maxLat}` \| `{type:"circle",lon,lat,radiusM}` \| `{type:"polygon",points:[[lon,lat],…]}` |
| Status | `includeDeleted`, `onlyDeleted`, `annotationFilter` (tags/comments), `partner` (exact counterparty) |
| Column filters | `filters` = JSON `{column: value}`. "Contains", case-insensitive; `*` = has a value, `!*` = empty. Time columns understand `20.11.2024`, `11.2024`, `2024`, ISO, comparisons (`>=`, `<` …) and ranges `from–to`. For filtering only, there are additionally `description` (text ‖ summary ‖ title), `parties`, `collectionLabel` and `typeLabel`. |
| Bundling | `dedupe` = `1` (duplicate groups: files with the same content hash within a collection, any path; all other records with identical content – a chat message thus only with the same conversation, sender, recipient, time and text; per group the best-ranked record that satisfies the other filters remains: not deleted before deleted, regular before shadow copy/earlier state before cache/temp before deleted before carved, then the earliest time; in a case per exhibit; the timeline keeps file copies with their own times) \| `within-source` (`event_group_key`) \| `similar-strict\|normal\|loose`, plus `copyCounts=1`, `similarLevel`, `hideLowDetail`, `hideIconLike`. `fileOnce=1`: each file once. If several collections represent the same file as a whole (same source file and same provenance; only collections whose record is the file itself, e.g. media, recycle bin, timestamps), the record of the preferred collection that also satisfies all other filters remains: app-specific before media/documents before hints before timestamps. Only takes effect without a scope (category, collection); the counters per category stay. Rows of a database are never merged. |
| Pages | `limit` (default 100), `offset`, `sortColumn` (default `eventAt`), `sortDirection`, `includeTotal`, `compact=1` (long `semanticFields` are truncated to 2,000 characters and listed in `semanticFieldsTruncated`) |

**Response row** (`columns` = the list below):

```
sourceId, sourceName, recordKey, collectionKey, collectionLabel?, artifactType,
semanticCategory, previewKind, previewStrategy, previewStatus, containerFormat,
payloadCodec, sourceTable, sourceRecordId, title, titlePlaceholder, summary,
bodyPreview, eventAt, timeStart, timeEnd, timeLabel, direction, threadKey,
senderName, senderId, recipientName, recipientId, accountId, locationLabel,
latitude, longitude, path, url, hash, hashAlgo, hashOrigin, sourceHash,
sourceHashAlgo, eventGroupKey, attachmentCount, participantCount, isDeleted,
semanticFields, rawFieldNames, rawRef, thumbnailPlaceholder, imageWidth,
imageHeight, sourceLocation, coordinateCheck, recognizedText, credentialFinding,
similarKeyStrict, similarKeyNormal, similarKeyLoose
```

Depending on the parameters, these are added: `duplicateCount` (further records of the duplicate group; `GET …/artifacts/:id/duplicates` returns the group, representative first), `copyCount`,
`similarCount`, `contentMatch`, `semanticFieldsTruncated`. At the response level
there are additionally `duplicatesHidden`, `lowDetailHidden`, `iconLikeHidden`,
`contentSearch: { matches, truncated }` and `highlightTerms: [{ text, match:
"word"|"phrase"|"prefix" }]` with `qMode=advanced`.

`sourceLocation` and `coordinateCheck` come from `semantic_fields`.
`recognizedText` is the first 500 characters of the OCR (enriched).

Besides the row fields, `pixelCount` and `relevance` can also be
sorted.

**`total`:** Without a row-reducing filter it is exact from
`artifact_collection_stats`, otherwise counted live up to 100,000.

### 6.3 Single record, content, texts

| Route | Response |
|---|---|
| `GET …/artifacts/records/:recordKey?sourceId=` | Row as above, complete, plus `provenance` (classification of the collection), `relatedContacts` (contacts of the same app for the partner identifier, enriched), `parentMessage` (4.5), `translations`, `raw_values` and `origin` (3.2), and `extraction`: how the source file was read – `variant`, `uncovered`, `error` if reading ended early (the file is incomplete, records after that point may be missing; Q5) and `notes` on limits of the reading; null if nothing is recorded |
| `GET …/artifacts/records/:recordKey/content?sourceId=&preview=1&download=1` | File from `path` (4.6) as a stream, with range requests, strong `ETag` and `Last-Modified`. `download=1` delivers the original as an attachment and is logged. |
| `GET …/artifacts/records/:recordKey/thumbnail?sourceId=&size=120..1280&frameIndex=` | WebP thumbnail (for videos: a single frame) |
| `POST /api/cases/:caseId/bulk-thumbnails` | Several thumbnails in one call (gallery, filmstrip) |
| `GET …/artifacts/records/:recordKey/text` | Text excerpt of the file (plain text, Office text) |
| `GET …/artifacts/records/:recordKey/extracted-text?sourceId=&kinds=document,ocr&q=` | `{ enriched: true, texts: [{ kind, label, text, method, language, truncated, createdAt, excerpts? }] }` |
| `GET …/artifacts/records/:recordKey/translations`, `POST …/records/translations/bulk` | Translations (enriched) |
| `GET …/artifacts/copies?hash=&hashAlgo=` or `?recordSourceId=&recordKey=` | Locations of the same file in the case |
| `GET …/artifacts/event-group?sourceId=&recordKey=` | `{ groupKey, total, members[] }` |
| `GET …/artifacts/message-attachments?messageIds=&sourceId=` | `{ attachments: Record<messageId, MessageAttachmentInfo[]> }`, grouped by the `record_key` of the message. This means the records with `semantic_fields.ParentRecordKey` ∈ `messageIds` (1–200 entries), sorted by `record_key`. |

```ts
interface MessageAttachmentInfo {
  id: string;                     // recordKey of the attachment
  filename: string | null;        // file name from path, otherwise title
  contentType: string | null;     // semantic_fields.MimeType
  nodeId: null;                   // only set for sources with a file tree
  previewKind: string | null;     // image|video|audio|text|pdf|binary, from path + MIME
  hasContent: boolean;            // path is absolute
  contentUrl: string | null;      // …/artifacts/records/:recordKey/content, if hasContent
}
```

### 6.4 Conversations

| Route | Response |
|---|---|
| `GET …/artifacts/threads` | List of threads, columns `sourceName, timeEnd, timeStart, title, participantsSummary, messageCount, attachmentCount, participantCount, artifactType, semanticCategory, timeStartLabel, timeEndLabel, collectionKey, threadKey, topics`. Filters as for the list (without `dedupe`/`includeDeleted`). A thread matches if one of its messages matches. |
| `GET …/artifacts/thread?collectionKey=&threadKey=&sourceId=` | `{ thread, records: PagedRowsResponse }`: header and messages page by page |
| `GET …/artifacts/chat-entities?view=conversations\|messages` | Chats of all apps, merged across sources and `appFamily` |
| `GET …/artifacts/chat-thread?conversationKey=` | Merged thread (`MessageThreadResponse`, see below) |
| `GET …/entities/:kind/:rowId/thread` | Thread for a message: `recordKey` → `threadKey` |

```ts
type MessageThreadResponse = {
  selectedConversationRowId: string; selectedConversationId: string;
  conversationKey: string; conversationTitle: string;
  source: string | null; account: string | null;
  startTime: string | null; lastActivity: string | null;
  messageCount: number | null; participantsCount: number | null;
  attachmentsCount: number | null; participantsSummary: string | null;
  collectionKey?: string | null; chatType?: string | null;
  total?: number | null; hasMore?: boolean | null;
  messages: Array<{
    id: string; conversationid: string; body: string | null;
    timestamp: string | null;
    direction: number | null;        // 1 = outgoing, 0 = incoming OR unknown
    source: string | null; account: string | null; identifier: string | null;
    sender?: string | null; subject: string | null;
    attachmentscount: number | null; serviceidentifier: string | null;
    deleted: number | null;          // 0/1
    recordKey?: string | null; recordSourceId?: string | null;
    semanticFields?: Record<string, unknown> | null;
  }>;
};
```

`direction` is a number here because the chat reader only needs the side of the
bubble. Only `outgoing` yields `1` (right). `incoming` and `unknown`
yield `0` (left). In lists and in the single record the direction remains
the text `incoming`/`outgoing`/`unknown`.

### 6.5 Timeline, dashboard, map, search

| Route | Core |
|---|---|
| `GET …/timeline?sourceIds=` | Rows `{ id, timestamp, direction, tabletype, entitytype, description, source, partystring[], attachmentscount, sourceId, sourceName, recordKey, collectionKey }`. The source is `event_at`. Columns are mapped onto the canonical ones (`tabletype` → category, `entitytype` → type, `source` → collection, `description` → text ‖ summary ‖ title). Hidden collections are included. |
| `GET …/timeline/lanes` | Counters per source, lane and time slice. Lanes: `nutzung`, `aktivitaet`, `nachricht`, `anruf`, `email`, `ort`, `web`, `medien`. The assignment follows from category and collection. `pattern=1` delivers 7 × 24 cells. |
| `GET …/dashboard?sourceId=` | `{ deviceInfo, topMessagingApps, topMessagingParties, lastCalls, lastSearches, topLocations, artifactGroups, recentArtifacts }`. Every tile row carries `target: { sourceId, categoryId, collectionKeys[], partner?, geoRegion?, count }`; the list with these parameters shows exactly `count` rows. |
| `GET …/summary?sourceId=` | `{ deviceInfo, counts, manifest }` |
| `GET …/evidence-highlights` | `{ deletedByCategory[], recentTags[] }` |
| `GET …/geo/points`, `…/geo/points/all`, `…/geo/points/grid` | Points from `latitude`/`longitude` with the same record filters as the list. `all` delivers a columnar format for many points, `grid` raster cells. Above the map's cap the answer names the real total (`total`) and the truncation, delivers a time-stratified sample (every n-th point in time order) and raster cells over **all** points (count, centre, time span, extent); a map area (`bbox`) limits the answer. Exports and analysis name the truncation. |
| `GET /api/cases/:caseId/search?q=` | Case-wide full-text search. Hit ID: `artifact_records:<sourceId>:<recordKey>` |
| `POST …/artifacts/search-semantic` | Semantic search (`SemanticHit[]`). Optional, only with embeddings. |

### 6.6 Annotations (writing)

| Route | Purpose |
|---|---|
| `GET/POST/PATCH/DELETE …/annotations/tags[/:id]` | Tags of the case |
| `POST/DELETE …/annotations/assignments` | Set or remove a tag on a target (3.5); removing one with comments only with `deleteComments: true`, otherwise `409` |
| `GET/POST/PATCH/DELETE …/annotations/comments[/:id]` | Comments; `POST` with optional `tagId` (default: tag "Kommentar"), responses with `tagId`, `tagLabel`, `tagColor` |
| `POST …/annotations/lookup` | Annotations for a list of targets in one call |
| `POST …/annotations/query`, `GET …/annotations/query/:jobId`, `POST …/annotations/query/:jobId/start`, `…/cancel` | Set or remove a tag (optionally with a comment on the assignment) on **all hits** of a list filter, also millions: the same filter parameters as the record list (6.2). Two steps: the server counts the hits (a snapshot of the record IDs; with merged duplicates the duplicates behind the rows count too, as with a tag on a merged row) and reports `total`/`hits`/`duplicates` and, when removing, the comments that would go along; only after confirmation does it write in chunks, with progress (`done` of `total`) and cancel. A write: `403 read_only` for view-only access. One job per person and case. Log: start and end with filter and numbers, per record only real changes. |
| `GET …/annotations/runs`, `GET …/annotations/runs/:runId`, `POST …/annotations/runs/:runId/undo` | Runs of tagging all hits, newest first, each with what it did (`total`, `done`, `changed`, `comments`, filter, author, time), its state and its undo state (`undo: { state: running \| partial \| undone, by, done, skipped }`, `undoable`, otherwise `blocked`). Undo reverts exactly the changes of the run (kept per changed record by record key): tags it set are removed, tags it removed come back with their former author, time and deleted comments (text, author, time), comments it added are deleted; records that had the tag before stay untouched, records changed after the run are skipped and counted. Runs as a job like the bulk tagging (chunks, progress, cancel, continues after a cancel). Anyone with write access to the case; `403 read_only` for view-only access; `409` while the run writes or is being undone, after a complete undo, or if its tag is gone. |
| `GET …/activity/grouped`, `GET …/activity/runs/:runId?after=`, `GET …/activity/export.csv` | Activity log as read by a person: the entries of a bulk run (and of its undo) folded into one headline entry with the run's summary; the run's own entries paged by entry ID. The CSV export streams every line, including those of bulk runs. |

The list filters `annotationFilter` and `recentTags` refer to these
tables.

---

## 7. Write side: how data gets in

For a rebuild **one** path is enough: the adapter writes canonically itself
(`source_engine` arbitrary, `storage = canonical-only`). Procedure and contract:

1. **Register the source:** a `cases` row with `import_status = 'running'`.
2. **Write:** `source_collections`, `artifact_threads` and
   `artifact_records`.
   - At most 5,000 rows per batch, one batch in one transaction.
   - Batches are idempotent via `(kind)`, `(collection_key, thread_key)` and
     `(record_key)` (`INSERT … ON CONFLICT DO UPDATE`).
   - A re-import completely replaces the source's data set. The keys
     stay the same (Q1).
   - Deletion order: records → threads → collections.
3. **Sign of life:** set `import_heartbeat_at` at least every 20 s,
   plus progress and warnings.
4. **Complete:** check according to section 8. Hard findings lead to
   `failed` with a reason; otherwise the derivations are computed (counters,
   search index) and `import_status = 'completed'` is set. Previews, texts
   and embeddings then run in the background.

The reference implementation offers an HTTP interface for this. A rebuild can
adopt it, but does not have to:

```
POST   /api/ingest/sources                   register source
PATCH  /api/ingest/sources/:id/progress      progress and sign of life
PUT    /api/ingest/sources/:id/collections   { collections: [...] }
POST   /api/ingest/sources/:id/threads       NDJSON or { threads: [...] }
POST   /api/ingest/sources/:id/records       NDJSON or { records: [...] }
DELETE /api/ingest/sources/:id/records       clear data set
POST   /api/ingest/sources/:id/lint          check without completing
PUT    /api/ingest/sources/:id/manifest      add balance and details afterwards
POST   /api/ingest/sources/:id/complete      complete (202)
POST   /api/ingest/sources/:id/fail          { error }
```

The fields there are named like the columns, in camelCase. Access goes through
the header `x-ingest-token`, not through user permissions. This interface
must therefore never be exposed externally.

Input shape per record (camelCase):

```ts
interface CanonicalRecordInput {
  recordKey: string; collectionKey: string; artifactType: string;
  semanticCategory: string; title: string;
  summary?: string | null; bodyPreview?: string | null;
  eventAt?: string | null; timeEnd?: string | null; timeLabel?: string | null;
  direction?: "incoming" | "outgoing" | "unknown";
  senderName?: string | null; senderId?: string | null;
  recipientName?: string | null; recipientId?: string | null;
  threadKey?: string | null; isDeleted?: boolean; attachmentCount?: number;
  sourceRecordId?: string | null; path?: string | null; url?: string | null;
  hash?: string | null; hashAlgo?: "md5" | "sha1" | "sha256" | null;
  latitude?: number | null; longitude?: number | null; locationLabel?: string | null;
  semanticFields?: Record<string, unknown> | null;
  rawRef?: Record<string, unknown> | null;
}
```

---

## 8. Conformance check (acceptance)

Before `completed`, the server checks the following.

**Hard findings that set the source to `failed`:**

- Nothing was written. An empty source is never `completed`.
- A collection has no records.
- A category is unknown.
- A `messages` collection has no threads.
- A `thread_key` has no thread row.

**Warnings in the import findings:**

- records without a time;
- coordinates that were discarded;
- paths outside the roots;
- placeholder titles.

**Acceptance tests for the rebuild.** Best as an integration test: a
minimal source with two notes, a chat with a thread and an attachment, an image with
a path, a location.

1. The source appears in `…/sources`. The navigation shows category,
   collection and counter; `deletedCount` is correct.
2. The list delivers all rows. `total` without a filter equals
   `record_count`. Sorting by `eventAt` in both directions keeps empty
   values last.
3. `q` finds via `title` and `body_preview`. The full-text search delivers
   `artifact_records:<sourceId>:<recordKey>`.
4. The chat opens in the chat view with the bubbles on the correct sides. The
   attachment appears via `message-attachments` with `contentUrl`.
5. `content` delivers the bytes, also for range requests. `thumbnail` delivers
   WebP. A path outside the roots yields `404`.
6. The location appears on the map. A half coordinate pair was
   discarded.
7. A tag on the record survives a re-import of the same source (Q1).
8. A deleted record appears with "Deleted only" and is missing with
   `includeDeleted=false`.
9. The timeline orders by `event_at`. `timeFrom` and `timeBefore` are
   half-open.

---

## 9. Minimum scope and order

| Stage | Content | Works afterwards |
|---|---|---|
| 1 | `cases` (part 3.0), `source_collections`, `artifact_records`, `artifact_collection_stats`, write path from section 7 | – |
| 2 | 6.1 navigation, 6.2 list (without `dedupe`, without `qMode=advanced`), 6.3 single record | Sidebar, tables, detail view |
| 3 | `content` and `thumbnail` with path check (4.6) | Gallery, media viewer |
| 4 | `artifact_threads`, 6.4 conversations, `message-attachments` | Chats and attachments |
| 5 | Annotations (3.5, 6.6) | Tagging, comments, reports |
| 6 | Timeline, dashboard, map, case-wide search (6.5) | Overviews |
| 7 | Optional: search index, `record_texts`, `event_group_key`, similarity index, embeddings, `qMode=advanced` | Content search, bundling, semantic search |

What a stage cannot do, the API reports via error codes and not via
empty responses. Examples: `qMode=advanced` without an index yields `409`, a
missing function `501 not_supported`. The user interface displays this.

---

## 10. Deliberately not part of the layer

- **Source-near stores.** The reference implementation additionally has two storage forms for
  bundled formats: a separate database per source (`own-database`) and
  a hit store (`source_hits`, `hit-store`). They project into
  the same three tables and are not needed for a rebuild. The
  user interface distinguishes them only via `capabilities`. With `canonical-only`
  the file tree (`hasFileSystem: false`) and lazy loading of raw rows are dropped.
- **Classification rules.** How raw tables are mapped onto collections and categories
  (`classification_rules`) is decided by the adapter. For
  the layer only the result in `source_collections` counts.
- **AI pipeline, geo work objects, relationship graph, reports and exports.**
  They build on the layer but are not part of it.
