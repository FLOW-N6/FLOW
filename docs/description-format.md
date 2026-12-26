# Description files (schema v1)

A description file tells FLOW **where** in the image an app stores its data and **how** that data becomes
artifacts. It is YAML, contains no logic (no expressions, no scripts, no regex
except `path_glob`) and is validated against [`catalog/schema/description.v1.json`](../catalog/schema/description.v1.json).
This document can be read in an hour and is enough to write or review a file.
The workflow without `flowN6 contribute` (your own agent or by hand) is described in
[`catalog-authoring.md`](catalog-authoring.md).

```yaml
schema: 1
# requires: 2                              # catalog level, only when needed – see "Catalog level" below
id: android/com.example.chat/messages      # <platform>/<package>/<artifact>, = file path under descriptions/
version: 1                                 # +1 on every change to the content
title: Chat messages                       # optional, shown in the viewer
status: tested                             # seed | tested | verified | draft (default: tested)
app:
  package: com.example.chat
  name: Example Chat                       # optional
  versions: ["14.3.0", "14.3.2"]           # validated against; documentation only, controls nothing
platform: android                          # android | ios | windows | macos | linux | chromeos
category: messaging                        # fixed catalog, see below
source:
  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msgstore*.db"
  query: |
    SELECT m.id, m.ts, m.sender_jid, m.body, c.subject
    FROM messages m LEFT JOIN chats c ON m.chat_id = c.id
fields:
  id:        { from: id,         type: string, key: true }
  timestamp: { from: ts,         type: datetime, format: unix_ms, tz: utc }
  sender:    { from: sender_jid, type: string }
  body:      { from: body,       type: string }
  chat:      { from: subject,    type: string, nullable: true }
views:
  chat:     { thread: chat, sender: sender, body: body, time: timestamp }
  timeline: [timestamp]
maps_to:
  case: uco-observable:Message
fixtures:
  - fixtures/com.example.chat/14.3.2/msgstore.db
ground_truth:
  - truth/com.example.chat/14.3.2/truth.jsonl
```

## Catalog level (`requires`)

Every FLOW reads description files up to a **catalog level** (`flowN6 version` shows it). Level 1
is everything this document describes as of November 2026. When a later FLOW adds a capability
(a new source kind, decode step or option), it raises the level, and a file that uses the new
capability declares `requires: <level>` directly below `schema:`.

- Without `requires` a file needs level 1 – the normal case.
- The value is computed, never chosen: `flowN6 validate` reports a missing, too low, too high or
  redundant (`requires: 1`) value, and `flowN6 validate --fix-requires` writes the right one.
- An older FLOW **skips** a file that needs a higher level instead of rejecting the whole catalog.
  The run log and the case details in FLOW Explore list what was skipped
  (`meta.skipped_descriptions`). See [ADR 0078](decisions/0078-catalog-level.md).
- Levels so far: 2 = `kind: export`, Outlook PST/OST/MSG in `kind: email` (ADR 0085); 3 = `kind: table`,
  `format: pattern` (ADR 0089); 4 = `unmatched: expected` for `kind: text`.

## `path_glob`

Matched against the **file list of the image**, never against the host file system.
`*` = any number of characters within one segment, `?` = one character, `[abc]`/`[a-z]`/`[!a]` =
character class, a `**` segment = zero or more segments. The glob is anchored at every segment boundary:
`data/data/x/a.db` also matches `userdata/data/data/x/a.db` (partitions, archive prefixes).
No leading `/`, no `..`. Matching is case-sensitive. `{a,b}` stands for alternatives (one level,
not nested), e.g. `BatteryLife/**/*.{PLSQL,PLSQL.gz}`.

## Sources and what `from` means

| `source.kind` | Row = | `from` is | other keys |
| --- | --- | --- | --- |
| `sqlite` | one result row of the `query` | column name in the result (`AS` alias) | `query` (required, a single `SELECT`/`WITH … SELECT`; with `variants` there instead of here) |
| `plist` | a node selected by `path` | path relative to the node | `path` (required) |
| `json` | a node selected by `path` | path relative to the node | `path` (required) |
| `xml` | a node selected by `path` | path relative to the node | `path` (required) |
| `leveldb` | a key/value pair | `key`, `value` or `value.<path>` (with `value: json`) | `value: blob\|json\|string`, `key_prefix` |
| `file` | a matched file | a metadata field, see below | – |
| `binary` | a node in the tree parsed by Kaitai, selected by `records` | path relative to the node | `ksy` (required), `records` |
| `segb` | an entry of a SEGB container (Apple Biome) | path relative to the entry | `records`, `decode` |
| `text` | a line of the file (UTF-8 or UTF-16, with/without BOM detected; gzip is unpacked) that `pattern` matches; with `multiline: true` every match of the pattern across the whole file (`(?ms)`) | named group of the pattern, `line`, `text`; from the groups `syslog_time` (`Mon dd hh:mm:ss`) or `iso` additionally `time_utc` and `time_year_assumed` (year from the file time, later month = previous year) | `pattern` (required), `multiline`, `unmatched` |
| `email` | a message (`.eml`, `.emlx`) | header and content column, see below | – |
| `mdplist` | an MDPlist (Spotlight), also embedded | `value`, `class`, `attributes`, `offset`, `length` | – |
| `evtx` | an event of a Windows event log | `event_id`, `time`, `provider`, `channel`, `computer`, `level`, `user_sid`, `record_id`, `system.<field>`, `data.<name>` | – |
| `registry` | a value (or key) of a registry hive under `key` | `key`, `key_name`, `parent`, `last_written`, `name`, `type`, `data`, `data_u32[i]`, `data_u64[i]`, `pidl_path`, `utf16z`, `pidl_after_text`, `mru_rank` or `values.<name>` (for SAM accounts additionally `sam.*`) | `key` (required), `rows: values\|keys` |
| `prefetch` | a prefetch file | `executable`, `path`, `run_count`, `last_run`, `run_times`, `files`, `hash`, `volume_serial` | – |
| `lnk` | a shortcut or an entry of a jump list | `target_path`, `arguments`, `working_dir`, target times, `volume_serial`, `machine_id`, for jump lists `last_access`, `access_count`, `dest_path`, `app_id` | – |
| `usnjrnl` | an entry of the NTFS change journal (`$UsnJrnl:$J`) | `usn`, `time` (FILETIME), `name`, `reasons`, `entry`, `sequence`, `parent_entry`, `parent_sequence`, `attributes` | – |
| `fsevents` | an event from `.fseventsd/<hex>` (macOS, gzip, pages `1SLD`–`3SLD`) | `path`, `event_id`, `flags`, `flags_text`, `node_id`, `version`, `file_time` (modification time of the file, Unix seconds) | – |
| `git` | a commit of a git repository; matched file: the repository's `HEAD` (`…/.git/HEAD`), objects read beside it (loose and packed, deltas resolved) | `commit`, `tree`, `parents`, `author_name`, `author_email`, `author_time` (Unix seconds), `author_tz`, `committer_name`, `committer_email`, `committer_time`, `committer_tz`, `message`, `signed`, `reachable` (false: no reference leads to it any more), `repo`, `repo_path`; with `layout: jami` additionally `jami_account_uri`, `jami_author_uri`, `jami_author`, `jami_direction`, `jami_conversation`, `jami_text`, `jami_file` | `layout` |
| `shell_history` | a command from `.bash_history` (with `#<time>`), `.zsh_history` (`: <time>:<duration>;…`, multi-line) or `fish_history` | `command`, `time` (Unix seconds), `duration`, `shell`, `line` | – |
| `crashdump` | a crash dump: kernel dump (`PAGEDU64`/`PAGEDUMP`) or user-mode minidump (`MDMP`) | `dump_type`, `format`, `time_filetime`, `time_unix`, `bugcheck_code`, `bugcheck_name`, `bugcheck_parameters`, `os_build`, `processors`, `process`, `process_name`, `process_id`, `process_created`, `exception_code`, `exception_name`, `exception_address`, `modules` | – |
| `ese` | a record of an ESE table (`.edb`/`.dat`: WebCache, SRUM, Windows Search) | column name as in the database's catalog, `_table`, `_ref`, `_deleted` | `table` (required), `lookup`, `where` |
| `crypto` | a cryptographic object of a file (AESCrypt, OpenPGP key/message, GnuPG keybox/private key, BitLocker recovery key) | `format`, `tool`, `version`, `key_id`, `fingerprint`, `algorithm`, `user_id`, `email`, `created`, `expires`, `is_secret`, `encryption`, `keygrip`, `protected`, `identifier`, `recovery_key`, `summary`, `item_id` | `where` (usually on `format`) |
| `export` | a record of a data export of an app or provider (ADR 0085); the structure is named by `layout`: `whatsapp_txt` (WhatsApp "Export chat" text, iOS and Android, every language), `telegram_json` (Telegram Desktop `result.json`), `takeout_records` (Google location history `Records.json`, streamed), `takeout_semantic` (Google "Semantic Location History"), `meta_messages` (Facebook/Instagram `message_N.json`, Latin-1 mojibake repaired). A file without the structure yields no rows | see the module documentation in `crates/flown6-engine/src/extract/export.rs` | `layout` (required) |
| `table` | a data row of a table: CSV/TSV text or an Excel workbook (`.xlsx`), ADR 0089. Format detected (ZIP = workbook; text: the delimiter that occurs most often in the first line), encoding by BOM, else UTF-8, else Windows-1252. The first non-empty row names the columns (empty names `col<n>`, repeated ones `_2`) | the column names of the header row; with `rows: no_header` `col1`, `col2` … | `layout` (`csv`, `tsv`, `semicolon`, `pipe`, `xlsx`) forces the format, `table` names the sheet of a workbook (default: the first), `rows: no_header` |
| `onenote` | a page of a OneNote section (`.one`) or a section listed in a notebook table of contents (`.onetoc2`), ADR 0092; `item_kind` is `page` or `section` | pages: `title`, `page_number`, `page_id`, `level`, `created`, `modified` (Unix seconds), `created_source`, `modified_source` (filled only if the time is not stored for the page but taken from its paragraphs), `modified_stored`, `authors`, `author_list`, `text`, `title_area`, `paragraphs` (list of `text`, `modified`, `author`), `links`, `attachment` (embedded files under `[onenote]/…`, a `media_ref` list), `attachment_names`, `earlier_text`, `earlier_versions`, `linked`, `revisions`, `section_guid`, `notebook_guid`; sections: `name`, `section_guid`, `order`, `current`, `notebook_guid` | – (catalog level 6) |

**Lines the pattern does not match** (`kind: text`, per line): non-empty lines that `pattern` does
not match are not dropped silently. The run counts them per file and keeps an extraction note
(`<n> non-empty lines did not match the pattern (first: line 4, 9, …)`) in `run.json` and in
`description_files.detail.notes`, shown under the extraction notes in FLOW Explore. A pattern that
picks lines on purpose (only USB lines from the kernel log, only the header of a crash report,
comments of a config file) declares `unmatched: expected` (catalog level 4); the default is
`unmatched: report`. Not with `multiline`.

`records` (all source kinds except `file`) turns one row into several after decoding: one per match
of the path; the match is under `item`, `from` stays relative to the row. With `pattern` (for source kinds
other than `text`) one row per match of the regular expression in the text at that path: `item` is the
match, named groups come as `item_<name>`. `decode` entries on `item…` take effect after the split:

```yaml
source:
  records: "$.zipped_message_proto.6.2[*].3.2"   # text parts of a message
  pattern: 'google\.[a-z.]+/maps/search/(?P<query>[^?&"\s<>]+)'
  decode: { zipped_message_proto: [zlib, protobuf], item_query: [url, url] }
```

**Paths (`path`, `records`, `from` for tree sources)** are a JSONPath subset without filters:
`$` (root), `.name`, `["name with spaces"]`, `[3]`, `[*]` (all elements of a list),
`.*` (all values of a dictionary). `from` is relative to the row node and without `$`:
`name`, `meta.created`, `items[0].id`; `.` is the node itself. In addition:
`$key` = key of the node in the parent dictionary (with `.*`), `$index` = position in the list.
For all source kinds: `$file.path` = path of the source file in the image, `$file.name` = its file name, `$file.dir` =
name of its folder (e.g. the SID in the recycle bin, `$Recycle.Bin/<SID>/$I…`).

**sqlite – provenance (`source_ref`):** The engine appends the rowid of the grain table as the **last**
result column; `ORDER BY 1` and the like therefore still refer to the columns of the query, and the
column does not appear in the record. Result: `source_ref = rowid:<n>`. The grain table is the table
the column of the `key: true` field comes from (`SELECT data._id AS id, raw_contacts.name … FROM
raw_contacts JOIN data …` → one record per `data` row, rowid of `data`; also via an alias, or a bare
column that only one table of the FROM clause has), otherwise the first table after the outermost
`FROM`. Give 1:N joins a `key: true` field from the table of their rows. No rowid is taken for
`DISTINCT`, `GROUP BY`/`HAVING`, aggregate and window functions **of the outer SELECT**,
`UNION`/`INTERSECT`/`EXCEPT`, `WITH`, a view or subquery as the table and `WITHOUT ROWID` tables,
because a wrong provenance is worse than none. Aggregates inside a scalar subquery
(`(SELECT group_concat(h.id) FROM handle h WHERE h.m = m.ROWID) AS participants`) keep one value per
outer row and do not prevent the rowid; where SQLite's own program aggregates although the outer
SELECT shows none, a row-count check decides. Without a rowid the value of the `key: true` field is
the reference (`source_ref = key:<value>`; WAL history and carving match deleted rows by it), and
only without such a value the position in the result (`row:<n>`, no deleted rows). If the table has
its own column `rowid`, the engine uses `_rowid_` or `oid`; if all three names are taken, the key
value or the position applies as well. Duplicate column names in the result are an error (make them
unique with `AS`). Details: [ADR 0012](decisions/0012-record-key-raw-time-media-match.md), addendum
2026-11-27.

**sqlite – neighbouring files (`source.attach`):** `attach: { <alias>: "<file name>" }` attaches files from the same
folder read-only (own, immutable copy including WAL); the query addresses them as `<alias>.<table>`.
File names only, no paths. If the file is missing, the structure is "uncovered". Example Apple Mail:
`attach: { protected: "Protected Index" }`.

**sqlite – encrypted (`source.cipher`):** SQLCipher 4. The key comes from the keychain (entry of
class `genp`, `*` as wildcard), which lies in the image as `*keychain.plist` in the root or is passed with
`--keychain`. Only the temp copy is decrypted; the HMAC of the first page verifies the
key. Fixtures put a `keychain.plist` into the root of their fixture folder.

```yaml
cipher:
  kind: sqlcipher4
  plaintext_header: 32          # cipher_plaintext_header_size; 0 = salt in the first 16 bytes
  key:
    keychain: { account: GRDBDatabaseCipherKeySpec, access_group: "*.org.example.app" }
    format: raw_with_salt       # raw_with_salt (32 + 16 bytes) | raw (32 bytes) | passphrase
```

Instead of `keychain`, `file` may be given: the key is then the content of a file in the image (only a
file name, at most 4 KiB), searched in the database's directory and above it; the nearest match wins.
Exactly one of the two is allowed, `file` only with `sqlcipher4`. Example Telegram (iOS):
`key: { file: .tempkey, format: raw_with_salt }`.

**sqlite – helper functions for binary values:** Every query additionally has access to:
`be_int(blob, start, length)` reads a big-endian integer from a blob (`start` from 1 as with `substr`,
1–8 bytes; 8 bytes as a signed 64-bit number, otherwise unsigned; outside the blob NULL),
e.g. for parts of a composite key. `postbox_json(value, 'message' | 'object')` decodes
values of the Telegram Postbox (message entry or encoded object, root object `_` directly) to
JSON text that can be processed further with `json_extract`/`json_each` and output with `decode: { column: json }`
as a field and `<column>_raw`; whatever does not decode is NULL. The format is described in
`crates/flown6-engine/src/postbox.rs`.

**sqlite – deleted rows:** If the database has a WAL, the engine additionally reads the earlier states
(main file without WAL, state after each commit in the WAL) with the same query. Rows whose rowid is missing in the current
state and whose content no longer occurs there are included: `source_ref`
`recovered:<state>:rowid:<n>`, in the record `deleted: true` and `recovered_from` (`main` or `wal<n>`) –
unless the description itself has a field of that name: its value from the source is kept (the record is
deleted through its `source_ref`).
If the database fails the integrity check together with its WAL but passes without it, the WAL is not
applied and its history is not read: its rows are then newer than the state read, not deleted. The
file error says so.
Earlier **contents of rows that still exist** (an edited message) are included the same way: every earlier
version whose content no longer occurs in the current state is a record of its own with
`source_ref` `recovered:<state>:rowid:<n>`, `<state>` being the most recent state that held that version;
`rowid:<n>` then also names the current record it was an earlier version of ([ADR 0088](decisions/0088-raw-values-wal-origin-local-times.md)).
Records whose content is only in the WAL, not in the main file (committed but not yet checkpointed),
get `artifacts.origin = 'wal'` in the case file; their `source_ref` is unchanged.
Applies only to queries with rowid (see above). Not read: WAL frames of older generations. What limits the
history (more than 2,000 states or 4 GiB per file, database or WAL larger than 512 MiB, commits that name
impossible pages, frames of an older generation or of a transaction without commit) is reported per file as
`notes` in `run.json` and in `description_files.detail.notes`. Even without
a WAL, the engine searches the unallocated space of the table pages (gap before the cell content, freeblocks, also in
interior pages) for **intact** cells whose rowid no longer exists in their table; they are written back into a
copy of the database and read with the same query (state `carved`,
`recovered_from: carved`). Cells of rows that still exist (left behind e.g. when a page is split) are
not deleted data and are not included. Not read: cells with an overwritten beginning or
overflow pages, freelist pages ([ADR 0025](decisions/0025-deleted-rows-and-key-files.md)).
A gzip-compressed database (`*.PLSQL.gz` and the like) is unpacked in the copy.

**plist:** binary and XML. NSKeyedArchiver archives are resolved before path selection
(`$objects`/`$top` → normal tree; `NS.keys`/`NS.objects` → dictionary, `NS.objects` → list,
`NS.string` → string, `NS.time` → date, `NS.data` → bytes).
Date values come as ISO 8601 strings (`format: iso8601`).

**xml:** is translated into a tree: an element is a dictionary with `@attr` for attributes,
`#text` for the text content and one entry per child element name, whose value is **always a list**.
The root is `{"<root-name>": <element>}`. Example Android `shared_prefs`:
`<map><string name="user">x</string></map>` → `path: "$.map.string[*]"`, fields `from: "@name"` and `from: "#text"`.

**file:** one artifact per matched file. Available `from` values:
`path` (in the image), `name`, `extension`, `size`, `mtime`, `ctime`, `atime`, `btime`
(Unix seconds → `type: datetime, format: unix_s, tz: utc`; where the file system keeps sub-second
precision the value is the exact point in time and keeps its milliseconds), `fn_mtime`, `fn_ctime`,
`fn_atime`, `fn_btime` (NTFS only: the `$FILE_NAME` times next to the `$STANDARD_INFORMATION` times above,
for timestomping checks; `type: datetime, format: unix_ms, tz: utc, nullable: true`), `inode`, `sha256`, `md5`
(empty when the file was not hashed or only partly, see `source_files.hash_note` in the case file),
`mime` (from magic bytes), `preview_kind` (`image`, `video`, `audio`, `pdf`, `office`, `text` or
empty), `content` (the content itself as `media_ref`; the run generates the thumbnail for it).
`source.types` (only with `file`) restricts to files of these types, detected by **content**, not by
extension (the extension only helps with ZIP/OLE Office files and plain text), e.g.
`types: [image, video, audio]`. This is how `<platform>/filesystem/media` (category `media`) and
`<platform>/filesystem/documents` (category `documents`) work. Description files with `app.package: filesystem`
and glob `**/*` run only for the platforms detected in the image; without a detected operating system, by
file system (NTFS/FAT/exFAT → `windows`, HFS/APFS → `macos`, otherwise `linux`).
Two pseudo types (ADR 0037): `extension_mismatch` selects files whose extension does not match the content
(fields `detected_type`, `detected_mime`, `claimed_type`, `expected_extensions`, `extension_mismatch`),
`hidden_data` hidden data (hidden attribute, alternate data streams, MFT slack, names starting with a
dot; fields `hidden_reason`, `stream`, `attributes`, `hidden`, `system`, `strings`). The `file` extractor
always provides these fields; `attributes`/`hidden`/`system` are empty on file systems without
Windows attributes. Third pseudo type (ADR 0054): `renamed_executable` selects Windows programs
(`.exe/.scr/.com`) whose name does not match the original name in the version resource (rule see
ADR); fields `pe_original_filename`, `pe_internal_name`, `pe_description`, `pe_company`, `pe_product`,
`pe_version` – only computed with this pseudo type, otherwise empty.
Fourth pseudo type (ADR 0058): `encrypted` selects password-protected files (ZIP, PDF with `/Encrypt`,
Office with `EncryptedPackage`, 7-Zip AES, RAR5 with encrypted headers); field `encryption`.

**Files generated by FLOW:** In catalog runs, each image has `$FLOW/volumes.json` (ADR 0057,
`{"volumes": [{location, description, filesystem, size, offset, label, serial, uuid, partition_name,
partition_type}]}`); descriptions with `app.package: filesystem` and glob `$FLOW/…` run, like the
catch-alls, only for the detected platform.

With `platform: windows`, `path_glob` matches case-insensitively (NTFS/FAT:
`USERS/…` is `Users/…`); on other platforms exactly.

**Platform filter (ADR 0058):** If FLOW detects an operating system in the image, only descriptions
of the detected platforms run (macOS additionally iOS, except packages that also exist for macOS).
Platform-neutral: `filesystem`, `Crypto`, `WebServer`, `com.topografix.GPX`,
`Microsoft.Windows.CrashDumps`. Without detection, everything runs.

**Empty times:** In nullable numeric time fields, `0` counts as empty; values outside the years
1..9999 are empty there as well (no conversion error), the raw value is in `time_raw`.

**text:** read as UTF-8 (invalid bytes replaced), `\r\n` like `\n`. Every matching line becomes a row
with `line` (1-based), `text` (whole line) and the named groups. Location `line:<n>`.

**email:** `from`, `from_name`, `from_address`, `to`, `cc`, `bcc`, `reply_to` (addresses as `Name <address>`,
several separated by `, `), `subject`, `date` (ISO 8601 with offset → `format: iso8601`), `message_id`,
`in_reply_to`, `references`, `body` (text, derived for pure HTML), `body_html`, `attachments` (list:
`name`, `content_type`, `size`), `attachment_names`, `headers` (name → raw value), `emlx` (plist at the end of an
`.emlx`, e.g. `emlx.flags`, `emlx.date-received`), `size`.
Outlook files are recognised by content (ADR 0085): a PST/OST yields one row per item of every folder, an `.msg`
one row, an embedded message (forwarded as attachment) a row of its own. Same columns, `date` = submit time and
`received` = delivery time (UTC); without a submit time `date` is a substitute and `date_source` names it
(`mail header (Date)`, `delivery time`, `creation time`; empty for a real submit time), plus `folder` (path in the store), `item_id`, `embedded_in`, `message_class`,
`read`, `draft`, `importance`, `sensitivity`, `conversation_topic`, `created`, `modified`, `sent_representing`,
`body_rtf`, `attachment` (list of all attachments as files in the image, `[mail]/<store>/…`; for a `media_ref`
field) and per attachment also `path`, `method`, `embedded`, `content_id`. `item_kind` (`message`, `contact`,
`appointment`, `task`, `note`, `journal`, from the message class) selects with `where: { item_kind: … }`; items of
other kinds are then skipped before they are opened. Contacts add `display_name`, `given_name`, `middle_name`,
`surname`, `nickname`, `company`, `job_title`, `department`, `phone_mobile`, `phone_business`, `phone_home`,
`phone_other`, `fax`, `email`, `emails`, `im_address`, `birthday`, `home_address`, `work_address`; appointments
`start`, `end`, `location`, `organizer`, `all_day`, `recurring`, `busy_status`, `reminder`; tasks `start`, `due`,
`completed`, `completed_at`, `percent_complete`, `task_status`, `reminder` (named properties resolved through the
name-to-id map of the store or message). The attachments themselves are files under
`[mail]/<path of the store>/<folder>/<subject> [<id>]/<name>` and run through all file descriptions.

**mdplist:** Apple's binary Spotlight attributes (`DE BA 00 01`). Every decodable MDPlist of the file becomes a
row (`value` = tree, date values as ISO strings); if the root is `[class, number, attributes]`,
`class` and `attributes` are additionally available directly. Matches that cannot be decoded yield a file error.

**ese:** Extensible Storage Engine (JET Blue), ADR 0038. One row per record of the table `table`;
`*` stands for any characters (`Container_*` matches all container tables of the WebCache). Every row has
the columns of the table (NULL columns are missing) and additionally `_table` (table name), `_ref`
(`<table>:<position>`, unique across several tables, good as `key`) and `_deleted` (`true` for
records whose deletion the database has not yet cleaned up). FILETIME columns are numbers
(`format: filetime`), `DateTime` columns (OLE date) already points in time, GUIDs text, binary columns bytes.
`lookup` fetches values from another table as a new column: `key` is the column of the row, `match`
the key column of the looked-up table (defaults to `key`), `column` the value taken over;
`text: utf16` reads bytes as UTF-16LE, `text: sid` a binary SID as `S-1-5-…`. `where`
(for all source kinds, see below) also sees the columns from `lookup`.

**`source.where`** (all source kinds): keeps only rows whose value at the path (as with `from`) matches the
regular expression; several entries must all match, missing values never match. Numbers and
booleans are compared as text. Example: `where: { event_id: "^(4624|4625)$" }`.

```yaml
source:
  kind: ese
  path_glob: "Users/*/AppData/Local/Microsoft/Windows/WebCache/WebCacheV01.dat"
  table: "Container_*"
  lookup:
    container: { table: Containers, key: ContainerId, column: Name }
  where:
    container: "^(History|MSHist)"
fields:
  id:        { from: _ref, type: string, key: true }
  timestamp: { from: AccessedTime, type: datetime, format: filetime, tz: utc }
  url:       { from: Url, type: string }
```

**git, `layout: jami`:** a Jami conversation is a git repository whose commits only name the sending
device. With `layout: jami` the reader also looks at the account files next to the repository (device
certificates, `config.yml`, `profiles/*.vcf`, `cache/namecache`) and adds: `jami_author_uri` (account id =
issuer of the device certificate), `jami_author` (display name, else registered user name, else account id),
`jami_account_uri` (account of this device), `jami_direction` (`Outgoing`/`Incoming`; NULL if an account is
unknown), `jami_conversation` (the other members and the first 8 digits of the conversation id),
`jami_text` (the body; for commits that are not plain text a bracketed note such as `[file] name`,
`[member join] name`, `[reaction to "…"] …`) and `jami_file` (path of the transferred file in the image,
for a `media_ref` field; NULL if the file is not there).

**evtx:** Windows event logs (ADR 0039). All chunks of the file are read, including those that the
header of a log that was not closed cleanly does not count yet. `time` is `TimeCreated` as ISO 8601
(`format: iso8601, tz: utc`), `data.<name>` the values from `EventData` (`Data@Name`, otherwise `Data1` …)
or from `UserData` (leaf elements), all as text. With `where: { event_id: "^(4624|4625)$" }` a
description selects its events.

**registry:** registry hives (ADR 0039). `key` is a glob over the key path with `/` as separator,
case-insensitive; `{a,b}` may also contain `/` here (`{,Wow6432Node/}Microsoft/…`),
`CurrentControlSet` is resolved via `Select\Current`. `rows: values` (default) yields one row
per value (`name` = `(default)` for the default value, `data` as text, number, list or bytes; for
binary values `data_u32[i]`/`data_u64[i]` = number at byte 4·i), `rows: keys` one per key with
`values.<name>`. `last_written` is a FILETIME. If the hive was not written cleanly,
`<hive>.LOG1`/`.LOG2` next to it are replayed.

**prefetch / lnk:** prefetch files (also MAM-compressed) or shortcuts and jump lists
(`*.automaticDestinations-ms`, one row per `DestList` entry), see ADR 0039. Times are
FILETIMEs (`format: filetime`), for links additionally `lnk_created`/`lnk_modified` (Unix seconds of the
link file). `records: "$.run_times[*]"` turns a prefetch file into one row per execution.

**crypto:** cryptographic artifacts (ADR 0040), one record per object of a file. Detected by
content: AESCrypt (`.aes`), OpenPGP keys and messages (ASCII armor, also several blocks per
file, or binary), GnuPG keyboxes (`pubring.kbx`), GnuPG private keys (`private-keys-v1.d/*.key`)
and BitLocker recovery keys. A keyring yields one row per key and
user ID, a message one row per recipient. `format` names the type; `where: { format: … }`
restricts a description to it. The reader decrypts nothing – it shows what is encrypted
and with which key (OpenPGP fingerprint, key ID, algorithm/curve, expiry; BitLocker identifier
and key; AESCrypt tool). `created`/`expires` are Unix seconds (`format: unix_s`).

**binary:** `ksy` points to a `.ksy` file under `catalog/formats/` (with license header). The engine
interprets a subset of Kaitai Struct (see `docs/kaitai-subset.md`), `records` selects the rows.

**segb:** Apple's container for Biome streams, versions 1 and 2; the version is detected from the content. Per
entry the following are available: `version`, `state` (`written`, `deleted`, `unknown`, otherwise `state_<n>`),
`deleted` (boolean), `created` (Cocoa seconds, `format: apple_cocoa_s`), `timestamp2` (v1 only),
`crc32`, `crc_ok`, `offset`, `payload` (bytes). Deleted entries and those with a wrong checksum
are kept. A damaged file yields the readable entries and a file error.
`records` turns one entry into several rows: `from` stays relative to the entry, the match is
under `item`.

```yaml
source:
  kind: segb
  path_glob: "**/Biome/streams/public/App.InFocus/local/*"
  decode: { payload: protobuf }
fields:
  bundle_id: { from: payload.6, type: string }     # prove field numbers per iOS version
  started:   { from: payload.4.1, type: datetime, format: apple_cocoa_s, tz: utc }
  deleted:   { from: deleted, type: boolean }
```

## Protobuf and plist (`source.decode`)

`decode: { <column>: protobuf }` decodes a column of the row before the fields are read, for every
source kind except `file` (also `sqlite` columns and `leveldb` values). `plist` instead of `protobuf` reads a
binary or XML plist and resolves NSKeyedArchiver archives like `kind: plist`.

A key may also be a **path into an already decoded value**; the entries take effect in the
given order. This allows chaining formats, e.g. a protobuf field that contains an
NSKeyedArchiver archive which in turn contains protobuf:

```yaml
decode:
  payload: protobuf
  payload.8: plist
  payload.8.intent.backingStore: protobuf
```

Further decoders: `json` (JSON text, also in bytes), `zlib` (a single leading marker byte before
the zlib header is skipped) and `gzip`; unpacked values over 256 MiB stay packed. `cbor`
(RFC 8949), `mdplist` (Spotlight attributes), `typedstream` (NSArchiver archive such as `attributedBody` of
messages: yields the text of the NSString, without attributes), for text `url` (percent encoding, `+` as space) and
`html` (entities such as `&amp;`), `rot13` (letters shifted by 13, e.g. UserAssist), `utf16_strings`
(readable UTF-16LE strings of a binary value as `{ all: [...], last: [...] }`, `last[0]` = last one),
`base64` (text → bytes; standard or URL alphabet, whitespace allowed) and `utf16le` (bytes → text), e.g.
`[base64, utf16le]` for PowerShell `-EncodedCommand`;
steps that yield text (`url`, `html`, `typedstream`, `rot13`, `base64`, `utf16le`) do not produce a
`<column>_raw`. Several
steps on the **same** value are written as a list, e.g. `zipped_message_proto: [zlib, protobuf]`.

Whatever cannot be decoded stays bytes and is visible in the field `<column>_raw`. Protobuf needs no `.ksy` file:
the decoder is built into the engine, the meaning of the fields is in the description file. There is no
schema; the field resolves the ambiguity of the wire format:

| In the wire format | Rule |
| --- | --- |
| Length-delimited field (text, bytes or message) | The path and `type` decide: `payload.4.1` reads field 4 as a message, `type: string` as text, `type: blob` as bytes. If the interpretation does not fit, there is an error on the record. |
| 8-byte value | `type: float` reads `double`, `type: integer` an integer. `datetime`: `double` for `unix_s`, `apple_cocoa_s` and `ole_date`, otherwise integer. |
| 4-byte value | `type: float` reads `float`, `type: integer` and `datetime` an integer. |
| Varint | Two's complement; `zigzag: true` on the field reads `sint32`/`sint64`. |
| Repeated field | Always readable as a list: `payload.3[*]` yields all values, even if there is only one. `payload.3` yields the list when there are several values; a path through it needs `[*]` or `[n]`. |

Every decoded column automatically gets the field `<column>_raw` (`type: json`, so `payload_raw` holds the
whole tree), so that fields no description names remain visible as well: field numbers as keys,
length-delimited fields as text, message or `{"len","sha256","hex"}` (in this order; `hex` up to 64 KiB,
above that truncated with `"hex_truncated": true`, `len` and `sha256` always apply to the whole), 8- and 4-byte values in
both interpretations (`{"i64","f64"}`, `{"i32","f32"}`). An own field of the same name takes precedence.

## Files from rows (`source.files`)

If a column names a file in the image (such as an attachment next to the database), `files` reads its content
as a bytes column; additionally `<name>_status` is created (`ok`, `missing`, `too_large`, `no_key`,
`decrypt_failed`). The path is absolute (`/…`) or relative to the source file; the nearest
match from the inside out is found. At most 256 MiB per file; decryption happens only in memory.

```yaml
source:
  files:
    attachment_content: { path: attachment_path, decrypt: signal_attachment, key: attachment_key, size: attachment_size }
fields:
  attachment: { from: attachment_content, type: media_ref, nullable: true }
```

`decrypt: signal_attachment`: IV (16) ‖ AES-256-CBC (PKCS#7) ‖ HMAC-SHA256 (32), key of 64 bytes from the
column `key`; the HMAC is verified, `size` truncates to the plaintext length. A `media_ref` field with content always
becomes a medium (also text or PDF).

## Encrypted plist records (`cipher.kind: aes_gcm_record`)

With `kind: plist`: the file is a plist list `[nonce, tag, ciphertext]`, AES-256-GCM with a 16-byte nonce;
the key (32 bytes, `format: raw`) comes from the keychain as with SQLCipher, the plaintext is a plist
("Find My"/searchpartyd):

```yaml
cipher: { kind: aes_gcm_record, key: { keychain: { service: BeaconStore, account: BeaconStoreKey }, format: raw } }
```

## Missing columns of older versions (`source.optional_columns`)

Only with `sqlite` (ADR 0059). If an older app version does not yet know individual columns, this suffices instead
of a variant:

```yaml
source:
  kind: sqlite
  optional_columns:
    call_log: [group_jid_row_id]
  query: |
    SELECT … FROM call_log LEFT JOIN chat ON chat.jid_row_id = call_log.group_jid_row_id
```

If a declared column is missing, the query sees it as NULL (temporary view of the same name,
`rowid` remains usable). For other tables or other logic, keep using `variants`.

## Several structures (`source.variants`)

There is one file per artifact, even if it has several structures. A new app version with a changed
structure gets a variant, not a second description. The first matching variant applies, so put the
most specific first. `fields`, `views` and `maps_to` apply equally to all variants.

```yaml
source:
  kind: sqlite
  path_glob: "data/data/com.example.chat/databases/msgstore*.db"
  variants:
    - name: attachment_path                 # lower case, unique; stored in the case file
      requires: { messages: [id, ts, attachment_path] }
      versions: ["14.4.0"]                  # optional: proven on real data; controls nothing
      query: SELECT id, ts, attachment_path AS media_path FROM messages
    - name: media_path
      requires: { messages: [id, ts, media_path] }
      query: SELECT id, ts, media_path FROM messages
```

| Source kind | `requires` | What a variant may replace |
| --- | --- | --- |
| `sqlite` | table → columns that must exist (case-insensitive). In addition, the `query` must fit the schema. | `query` (required; then forbidden at source level) |
| `plist`, `json`, `xml` | paths as with `from`; each must occur in at least one row | `path`, `map` |
| `leveldb` | as above | `key_prefix`, `map` |
| `binary` | as above | `ksy`, `records`, `map` |
| `segb` | as above, protobuf paths such as `payload.6` | `records`, `map` |

**Condition on content (`when`, only `sqlite`).** If two structures share the schema and differ only in
content, a variant can add a probe: a single `SELECT` evaluated after `requires`; the variant matches only
if the first column of its first row is a non-zero number. "First matching variant wins" stays unchanged,
`when` only narrows what "matching" means. Example: a half-migrated database whose new table holds only a
placeholder row while the real rows are still in the old table:

```yaml
    - name: half_migrated
      requires: { message: [chat_row_id], messages: [key_remote_jid] }
      when: SELECT NOT EXISTS (SELECT 1 FROM message WHERE chat_row_id > 0)
      query: SELECT … FROM messages AS m
```

`file` has no variants. `map` gives a value the name that `fields` expects, like `AS` in SQL:

```yaml
source:
  kind: segb
  path_glob: "private/var/mobile/Library/Biome/streams/public/App.InFocus/local/*"
  decode: { payload: protobuf }
  variants:
    - { name: field_9, requires: [payload.9], map: { bundle_id: payload.9 } }
    - { name: field_6, requires: [payload.6], map: { bundle_id: payload.6 } }
fields:
  bundle_id: { from: bundle_id, type: string }
```

**What is reported.** For each file, the run (`run.json`, `files[].variant`) and the case file (table
`description_files`) record which variant applied. If none matches, this means "uncovered structure": the file
is readable but yields no artifacts (`totals.uncovered_files`, `files[].uncovered`); for SQLite with
all tables and columns as the basis for the missing variant. `--strict` then fails. This also applies
to a single `query` that does not fit the schema (`no such column`, `no such table`). A
damaged file remains a file error.

**Limit.** If, for tree and binary sources, no variant yields even a single row, the file counts as empty
and not as "uncovered": a `path` that matches nothing after a format change looks like
an empty list. For these source kinds, the rows are buffered until the variant is determined.

**Check.** `flowN6 validate` requires a fixture for each variant that matches it, otherwise it would remain
unchecked, so usually one fixture version per variant (`fixtures/<package>/<version>/…`). For SQLite,
every variant must provide all columns that `fields` read; missing values are written as `NULL AS name`.
Without `AS`, SQLite returns the column name in the spelling of the schema, not of the query.

## Fields

`type`: `string`, `integer`, `float`, `boolean`, `datetime`, `blob`, `media_ref`, `json`.
`key: true` marks the identifying field (ground truth and deduplication), `nullable: true`
allows NULL without an error. A NULL in a non-`nullable` field is a conversion error.
`binary_as_hex: true` (only with `string`) returns bytes that are not UTF-8 or contain control characters
other than tab and line break as `0x…` (hex) instead of an error or control-character text – for values that can be text or binary data (e.g. keychain entries).
`zero_null: true` treats the value 0 as NULL, e.g. an unset FILETIME (otherwise
1601-01-01); together with `nullable: true`. A `datetime` field with a numeric format treats 0 and
exactly Unix 0 (e.g. Cocoa −978307200) this way even without `zero_null`: the value is a placeholder,
never a date (no invented 1970/2001/1601). If the field is not `nullable`, the record stays but is
undated, and `error` says `<field>: 0 placeholder, no point in time`.
`values` (only with `string`) is a value table for codes, e.g. `values: {0: unknown, 1: outgoing, 2: incoming}`;
a value without an entry comes through unchanged as text.

**Raw values** ([ADR 0088](decisions/0088-raw-values-wal-origin-local-times.md)): where the value in `data`
differs from what the source held, the case file keeps the raw value in `artifacts.raw_values`
(`{field: value}`): a code mapped through `values` (`{"dir": 2}` for `incoming`), a 0 made empty by
`zero_null`, and a value whose conversion failed (`data` holds `null`, `error` names the field with
at most 24 characters of the value; the raw value is kept in full, text up to 4,096 characters, bytes up to
1,024 as `0x…`). Datetime fields keep their raw value in `time_raw` instead.

**datetime** requires `format` and `tz`:

| format | Value | Epoch / unit |
| --- | --- | --- |
| `unix_s`, `unix_ms`, `unix_us`, `unix_ns` | number | 1970-01-01, seconds … nanoseconds |
| `apple_cocoa_s` | number (also with decimals) | 2001-01-01, seconds |
| `apple_cocoa_ns` | number | 2001-01-01, nanoseconds |
| `webkit_us` | number | 1601-01-01, microseconds (Chrome) |
| `filetime` | number | 1601-01-01, 100 ns (Windows) |
| `iso8601` | text | `2026-10-20T14:03:12Z`, with offset, with fractions, or without zone |
| `ole_date` | number | 1899-12-30, days with fraction (`kind: table`: 1904-01-01 if the workbook says so) |
| `clf` | text | Common Log Format (Apache, Nginx): `19/Oct/2026:08:04:55 +0200`, brackets allowed, without zone UTC |

`tz: utc` means: the value is UTC. `tz: <field name>` means: the value is local time and the named
field carries the offset (`+02:00`, `-0500`, `Z` or seconds as a number). `tz: local` (catalog level 5,
[ADR 0088](decisions/0088-raw-values-wal-origin-local-times.md) addendum) means: the value is the local
wall-clock time of the writing device and the zone is unknown (syslog without zone, chat exports, trash info
files, connection logs, EXIF without `OffsetTimeOriginal`). It is stored as if it were UTC, the record lists
the field in `artifacts.local_times`, and the viewer shows the wall-clock time marked "local time, zone
unknown", never converted to the display zone. An iso8601 value with its own
zone (also `clf` with offset, a pattern with `%z`) always wins; it is then not marked as local.

The primary point in time (`ts`) is the first `views.timeline` field (else the first datetime field). When
that field is empty in a record, `ts` falls back to the next timeline field with a value, and the case file
names it in `artifacts.ts_field`; the viewer shows the record time "from field …".

**Untouched raw value, unit by magnitude (`raw`, `magnitude`, catalog level 5):** a query that computes a
field (e.g. scales a unit) hides the value the source held; `raw: <column>` names a column of the query that
selects the untouched value, which then becomes the raw value (`time_raw` for datetime fields, `raw_values`
otherwise). Choosing the unit or epoch by the size of the value (`CASE WHEN x > 100000000000 THEN x / 1000 …`)
is a guess the canonical data layer forbids; split such sources into variants by schema. Where no schema
signal exists (the app wrote both units into the same column), the field documents the exception with
`magnitude: <why no schema signal tells the unit>` and passes the untouched column with `raw:`. `flowN6
validate` warns (check `magnitude`, it does not fail) about every such `CASE` feeding a datetime field
without both, e.g.:
`timestamp: { from: msg_date, type: datetime, format: apple_cocoa_ns, tz: utc, raw: msg_date_raw, magnitude: "…" }`
with `… END AS msg_date, message.date AS msg_date_raw` in the query. In the case file, datetime values are stored as UTC text `2026-10-20T14:03:12.123Z`,
and the primary point in time additionally as `ts` in nanoseconds.

**blob** is never written into `data`, only length and SHA-256 (`{"len": 812, "sha256": "…"}`);
image-like blobs end up as a medium in the table `media`.
**Time patterns (`format: pattern`, ADR 0089):** text in any layout, given by `pattern`, e.g.
`{ from: Beginn, type: datetime, format: pattern, pattern: "%d.%m.%Y %H:%M", tz: utc }`. Directives: `%Y`
(4 digits), `%y` (2 digits, 2000–2099), `%m`, `%d`, `%H`, `%I` (12-hour clock, with `%p` AM/PM), `%M`, `%S`, `%f`
(fraction), `%b` (month name, English or German), `%z` (offset `Z`, `+02:00`); a space matches any whitespace,
everything else literally. With `%z` the text carries its zone, otherwise `tz` applies. Excel dates are numbers:
`format: ole_date`.

**media_ref** is a path to a media file; relative to the app directory, absolute on the device or just
a file name – the engine searches for the file in the image (first relative to the source file, then by suffix).
The value may also be a **list** of such paths (all attachments of a message, ADR 0085): every path becomes a
medium of the record, the field keeps the list.

## Views

Optional; with them the viewer renders without app knowledge. Values are field names.

- `chat: { thread, sender, body, time, direction?, recipient?, media? }` – thread view. `sender` is
  who wrote the message: NULL for a message of the device owner (the viewer then shows "Device
  owner"), never the other party; the other party of such a message goes into `recipient`.
  Direction words the viewer reads as outgoing: `outgoing`, `out`, `sent`, `from_me`, `true`/`1`,
  and the Android boxes `draft`, `outbox`, `failed`, `queued`.
- `map: { lat, lon, time?, label?, subject? }` – points on an empty canvas; `time` is the time of the position
  (e.g. when a photo was taken) and becomes the point's time on the map and its time slider; without
  it, or where it is empty, the record's primary time. `subject: device | other` (catalog level 5)
  says whose positions the points are: `device` for where the device (its owner) was – location
  history, fitness and track recordings, visits, cached fixes; leave it out (= `other`) for
  locations shared by other people in chats, searches, saved or labelled places, cell towers and
  access points, Find My items, weather cities. Tracks, daily routes, stops, meetings and the
  device ↔ place links of the relations are built only from `device` points; all points stay on
  the map and in exports as placemarks
- `gallery: { media, time? }` – grid with thumbnails
- `timeline: [field, …]` – datetime fields on the timeline; the first is the primary point in time.

Without `views`, the artifact appears as a table and with all datetime fields on the timeline.

## Categories

`messaging`, `calls`, `contacts`, `calendar`, `email`, `social`, `voicemail`, `media`,
`browser_history`, `browser_bookmarks`, `browser_downloads`, `browser_cookies`, `browser_forms`, `searches`,
`location`, `wifi_location`, `cell`, `activity`, `app_usage`, `notifications`, `power`, `health`,
`documents`, `notes`, `credentials`, `clipboard`, `dictionary`,
`network`, `bluetooth`, `accounts`, `apps`, `device_info`, `sim`, `logs`, `filesystem`, `other`.

## Provenance, status, evidence

- `fixtures` (required): synthetic test files under `catalog/fixtures/<package>/<app-version>/`.
  For glob matches they lie in a directory tree that mirrors the device path. A harmless sample that
  virus scanners delete from disk (e.g. a web shell) is stored as `<device path>.flown6-fixture.json`
  (`tools/encode_fixture.py`: note, key and data in one file); `fixtures` keeps naming the device path,
  `flowN6 validate` and `flowN6 sample` decode it in memory. Not for databases.
- `ground_truth` (required): `catalog/truth/<package>/<app-version>/truth.jsonl`, see below.
- `derived_from`: required for `status: seed`; `project`, `url`, `path`, `commit`, `license`, `what`
  (`query and column mapping` | `paths only` | `format knowledge only`). Every source is listed in `THIRD_PARTY_LICENSES`.
- `seeded_at`: date of the port (for the 90-day reminder "Testgerät gesucht" (test device wanted)).
- `verified_by`: third-party verifications via `flowN6 verify`; sets the status to `verified`.
- `authors` (GitHub names of the contributors), `generated_by` (agent + model).

## Ground truth

`truth.jsonl`, one line per expected artifact:

```json
{"artifact": "android/com.example.chat/messages", "match": {"body": "hallo"}, "expect": {"timestamp": "2026-10-20T14:03:12Z", "sender": "max"}}
```

`match` must find exactly one artifact; `expect` checks exactly (datetime to the second, strings
byte-identical). `tolerance_s` widens the datetime comparison (from `flowN6 truth extract`, default 90).
Seeds check existence and type instead of values: `{"artifact": "…", "match": {}, "expect_types": {"body": "string"}}`
– an empty `match` applies to all artifacts; at least one must exist.

## Synthetic values

Fixtures contain only invented data that passes the PII gate: email only with `example.org`,
`example.com`, `example.net` or `.test`/`.example`/`.invalid`; phone numbers with prefix `+999`;
coordinates in the test rectangle latitude 0..1, longitude 0..1; person names as fantasy names (not in
`catalog/schema/pii-names.txt`).
