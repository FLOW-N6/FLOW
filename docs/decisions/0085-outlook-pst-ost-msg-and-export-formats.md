# ADR 0085: Outlook PST, OST and MSG – and which other export formats

Status: accepted, implemented (PST/OST/MSG 2026-11-25; contacts/calendar, attachment links and
provider exports 2026-11-26) · extends: 0017 (e-mail), 0038 (images
within images), 0050 (mbox), 0058 (platform filter) · touches: 0000 (non-goals), 0002/0004 (crates)

## Context

Besides images, investigators receive data as exports: mail archives (PST from a company or
from Microsoft 365 eDiscovery), the offline copy of a mailbox (OST) on every Windows image,
single saved messages (`.msg`), data requests from providers (Google Takeout, Apple, Meta),
chat exports (WhatsApp, Telegram Desktop), review platform load files (EDRM XML, Concordance
DAT/OPT) and reports exported by other forensic tools. Until now FLOW only detected PST/OST by
their signature; their content stayed unread although Outlook is the mail program on most
Windows systems in companies. The question was which of these formats FLOW should read, and
whether that is unproblematic for a public AGPL repository.

## Decision

### 1. Which formats, in which order

| Format | Decision | Why |
|---|---|---|
| PST, OST, MSG | **now** (this ADR) | most frequent export and evidence format for e-mail; in nearly every Windows image; open specification |
| Provider data requests and chat exports (Google Takeout, Meta, WhatsApp, Telegram) | **now** (section 6) | zip/JSON already readable; marker files plus content check |
| Apple data request, Takeout parts beyond location/Chrome/activity/mail, Telegram HTML | later | CSV/HTML without a stable structure; JSON exports cover the same data |
| CASE/UCO | as an **export**, not an import | open exchange format of forensics (Apache-2.0); exists as `maps_to` |
| EDRM XML, Concordance DAT/OPT | only on concrete demand, export first | litigation world: Bates numbers and custodians instead of file systems and deleted data; would dilute the provenance model. EDRM XML mostly comes as a Purview manifest next to PSTs, which point 1 covers |
| Report formats of commercial forensic tools | **no** (as in ADR 0000) | no open specification, terms of use, trademarks, no shareable test data |

### 2. Detection: by content and structure, never by asking

PST/OST (`!BDN`) and MSG (Compound File with `__properties_version1.0`) are recognised by their
content, like every image format; the extension only selects candidates. For the next step
(JSON/HTML/CSV exports) the rule is the same: an export is identified by its **structure**
(marker files and keys: `Takeout/archive_browser.html`, `result.json` with `chats.list`,
`_chat.txt` with the WhatsApp line format), not by the user. A manual choice ("treat this
folder as …") is only a fallback for formats FLOW does not know – and there it does not help,
because FLOW would not know how to read them either. Arbitrary CSV/JSON of unknown structure
stays out: mapping it would need a field-mapping dialog per file, which is a different feature
(possibly later, as "import table" with an explicit mapping saved next to the case).

### 3. PST/OST/MSG: one model, two consumers

New crate `flown6-mail`: reads PST/OST (MS-PST) and MSG (MS-OXMSG) into one plain model – item
(properties, recipients, attachments, folder, identifier), attachment (properties, size,
locator), recipient. Derived values shared by both formats: code pages of `PtypString8`, HTML
body (also the HTML Outlook encapsulates in RTF, MS-OXRTFEX), compressed RTF (MS-OXRTFCP),
plain text from RTF or HTML, FILETIME.

- **Engine** (`extract/outlook.rs`, source kind `email`): one row per item of every folder from
  the *root* folder down (the IPM subtree misses "Recoverable Items" of an OST, which holds
  deleted items), contacts, appointments and tasks included (`message_class`). A message
  forwarded as attachment is a row of its own (`embedded_in`). Columns as for RFC 5322 mail
  plus folder, item id, read/draft, importance, times, sent-on-behalf, `body_rtf`; reply-to and
  the header lines come from the stored internet headers.
- **Image layer** (`mailbox.rs`): a PST/OST/MSG in an image is a file container like an image
  within an image (ADR 0038). Its attachments are files under
  `[mail]/<path of the store>/<folder>/<subject> [<node id>]/<name>`; an embedded message is a
  directory below its parent. So hashes, thumbnails, document text, wrong extensions, encrypted
  files, images within images and an MSG attached to a message work without special cases.
  All attachments are linked from the row (`attachment`, a `media_ref` list; section 5a).
- **On its own:** a `.pst`, `.ost` or `.msg` chosen as the source is a single-file source; the
  same container layer opens it.
- **Catalog:** `windows/com.microsoft.Outlook/{messages,contacts,calendar,tasks,notes}`, glob
  `**/*.{pst,ost,msg}`, platform neutral (stores are copied between systems; also runs on a Mac
  image or a lone file). The item kind comes from the message class (`item_kind`); each
  description selects its kind with `where`, and the reader skips other kinds by the class in the
  folder's contents table before opening them – a store is read in full once, the other
  descriptions only scan the tables.
- **Named properties** (contact e-mail addresses, appointment start/end/location, task due date)
  have per-file tags (0x8000+); the name-to-id map (PST node 0x61, MSG `__nameid_version1.0`, the
  same streams) resolves them to property set and id.

### 4. Reader and licences

All formats are documented by Microsoft as Open Specifications (with the Open Specifications
Promise). The PST reader is Microsoft's `outlook-pst` (MIT), as a **copy** in
`third_party/outlook-pst`: no published crate reads all real files. `outlook-pst` 1.2.0 fails on
stale heap counters and messages without sub-nodes; the fork `outlook-pst-ost` 1.3.0 (MIT) fixes
those and adds the Outlook 2013+ OST layout, but cannot read a single embedded message (three
bugs: `PtypObject` unknown, property tree reading stops silently at it, sub-node looked up in the
wrong node and a non-reentrant lock taken twice). `pstsmith` 0.1.0 (MIT) has those fixes but
no OST layout. The copy is `outlook-pst-ost` plus the four reader fixes ported from pstsmith,
listed in `third_party/outlook-pst/FLOW.md`; copyright notices in `LICENSE` and
`licenses/third-party/outlook-pst.txt`. MSG through `cfb` (MIT), code pages through
`encoding_rs` (already in the tree). Everything in the dependency tree is MIT, Apache-2.0,
Unlicense or Unicode-3.0 – unproblematic for an AGPL repository.

Read-only: the PST reader is opened from a reader without a write handle (its crash recovery
and allocation map rebuild need one and cannot run); the MSG container is opened read-only.

### 5. Robustness

Every message and every attachment is read under `catch_unwind`; a broken node costs that item,
the rest is delivered and the reasons go into the run report (file error "n item(s) not
readable"). Folder recursion is limited (64), embedded messages (8). The lifetime of a reader
borrowed from an image is erased inside `flown6-mail` only, behind two safe functions that keep
every object holding it inside the call.

### 5a. Attachments linked to their message (canonical layer 4.4)

The canonical layer requires that a message knows its attachments (section 4.4; in FLOW the
`media` of a record). A `media_ref` field now also takes a **list** of paths; every path becomes a
medium of the record (`artifact_media`, one row per file, same field). Outlook messages and
appointments, Meta messages and every future source with several files per record use it. The
attachment files themselves stay records of the file descriptions (media, documents) as before.

### 6. Provider and chat exports (`kind: export`)

A new source kind with `layout`, because each format needs logic the generic `json`/`text`
kinds do not have; where they suffice, the catalog alone does it:

| Export | How | Detection |
|---|---|---|
| WhatsApp "Export chat" (text) | `layout: whatsapp_txt` | `_chat.txt` or `*WhatsApp*.txt`, header lines in the first lines |
| Telegram Desktop | `layout: telegram_json` | `result.json` with `messages` or `chats.list` |
| Google location history | `layout: takeout_records` (streamed), `takeout_semantic` | `Records.json`, `Semantic Location History/*/*.json` |
| Facebook/Instagram/Messenger messages | `layout: meta_messages` | `messages/*/*/message_N.json` |
| Google Chrome history, My Activity | `kind: json` | `Chrome/History.json`, `My Activity/*/MyActivity.json` |
| Gmail | `kind: email` (mbox) | `Takeout/Mail/*.mbox` |

Decisions inside the formats:

- **WhatsApp dates** are written in the device's locale (`19.10.26`, `10/19/26`, `2026-10-19`,
  12- or 24-hour clock). The order of day and month is decided per file: a value above 12 proves it
  (`date_order_certain: true`), otherwise dots mean day first and a 12-hour clock with slashes month
  first. Times have no zone; they are stored as written (read as UTC, `time_local` keeps the text).
  Media are linked by file name next to the export; "media omitted" is a flag.
- **Meta** writes UTF-8 bytes as Latin-1 escapes; every string whose characters fit in one byte
  and form valid UTF-8 is repaired.
- **Telegram** times come from `date_unixtime` (UTC), not from the local `date` text.
- The packages are named `Export.<provider>` and are platform neutral like Outlook.
- **Catalog level 2** (ADR 0078): `kind: export` and Outlook files in `kind: email` are features of
  level 2; those descriptions carry `requires: 2`, an older FLOW skips them instead of reporting
  every store or export as a file error.

## Consequences

- PST/OST/MSG on every image and as a lone source yield mail, contacts and appointments with their
  attachments as files. Cases with Outlook stores get many more records; processing a large PST
  walks it twice (listing the attachments, then the rows).
- The vendored reader is not updated automatically. When a published crate carries all fixes,
  `flown6-mail` goes back to it (FLOW.md).
- `[mail]/…` paths appear in the tree next to `[image]/…`.
- A lone PST/OST/MSG as the source counts as Windows (its attachment files are listed under the
  Windows file collections). A `.msg` is matched only if its size fits a Compound File (multiple of
  512 bytes, at least 1.5 KiB): text files named `.msg` (Tcl/Tk catalogs, installer logs –
  hundreds per Windows image) are no longer matched.
- A `media_ref` value can be a JSON list in `data`; the viewer lists every medium of a record.
- Exports given as a folder (or zip) are processed like an image; their media are matched by name.

## Checked

- Unit tests (`flown6-mail`): code pages, FILETIME, HTML to text, LZFu with the example of
  MS-OXRTFCP 3.1.1, RTF to text, HTML encapsulated in RTF, MSG with recipient, attachment and
  embedded message (built with `msg::build`), an old Office document is not taken for a message.
- Fixtures: a PST written by an independent writer (pstsmith, generator outside the repo) with
  two folders, attachments (text, PNG with content id), an embedded message and a draft; the MSG
  from `msg::build`. Ground truth in `catalog/truth/com.microsoft.Outlook/seed/`.
- **Real data (2026-11-26):**
  - Five PSTs of a public research data set (11 MB – 1.4 GB; converted from Lotus Notes by a
    third-party tool, not written by Outlook): all read; 32,771 items and 12,997 attachments in
    the largest, every attachment linked to its message and processed as a file. About 1 % of
    the items are unreadable (blocks of length 0, references past the end of the file); pstsmith
    fails on exactly the same items, so the files are damaged there (both readers share
    Microsoft's code, an independent check with libpff was not possible). Calendar entries in
    these files are stored as plain notes without sender (as converted) and appear as messages.
  - An Outlook-written OST (Office 365, 2018) from a Windows 10 test image, header version 36
    (the 4 KiB layout of Outlook 2013+): no errors; messages with attachments, contacts of the
    recipient cache and 151 appointments with start, end and location from named properties.
  - Speed and memory (release build, 32 cores under load from other work):
    reading alone (`flown6-mail` walk) of the 1.4 GB PST 12 s / 40 MB; listing its 12,997
    attachments as files 7 s / 82 MB, reading all of them one after another 18 s / 113 MB; the
    full `flowN6 run` (all descriptions: messages, documents, file checks) 28 s / 1.4 GB, the
    189 MB PST 4.3 s / 680 MB. The memory of the full run comes from the parallel workers, each
    holding the attachment it processes and its own opened store; the debug build needed 325 s.
- **Not checked:** ANSI PSTs (Outlook 97–2002), password-protected PSTs (the password is only a
  flag; the data is not encrypted differently), Outlook-written PSTs (only the OST above and the
  converted research set).

## Open

- WhatsApp: times are local without zone (no "floating time" in the case file); exports of
  languages whose header line differs (Arabic-Indic digits, Thai calendar) are not covered.
- Takeout: Google Chat, YouTube, Maps saved places, Google Photos metadata JSON; the new
  on-device `Timeline.json`.
- Telegram HTML exports, Apple data request (CSV), Meta posts/comments/location history.

- Deleted items inside a PST that are no longer referenced by any folder (orphan nodes, as
  libpff's "recovered" items).
- Attachments of an embedded message inside a PST are listed, their content is not read (the
  reader opens attachments of top-level messages only).
- `afStorage` (OLE) attachments: content read as found in the message's sub-nodes, unverified.


## Addendum 2026-11-26: reading speed and partly damaged messages

- A mail container inside an image is read through a device with 16 KiB chunks and a 64 MiB LRU
  cache while it is listed (4 MiB afterwards). With 1 MiB chunks and a FIFO cache of 32 chunks the
  PST walk (random 512 B – 8 KiB node and block reads) loaded about 18x the file (189 MB PST:
  3.4 GB read; a 1.4 GB PST in an E01: 104 s to open).
- `outlook-pst` (FLOW's copy, `third_party/outlook-pst/FLOW.md` item 5): an unreadable property,
  sub-node tree, recipient table or attachment table no longer fails the whole message. The message
  is delivered with what is readable and a note per damaged part ("message partly readable: ...");
  before, such messages were lost with subject, times and body.

## Addendum 2026-12-26: a substitute for the submit time is marked

`date` is the submit time (`PidTagClientSubmitTime`). For items without one (drafts, some imported
mail) the extractor silently used the delivery or creation time. A substitute is still given, so that
such a message keeps a place on the timeline, but it is marked: `date_source` names where it comes
from, and only then. Order: the `Date` line of the stored internet headers (`mail header (Date)`),
the delivery time (`delivery time`), the creation time (`creation time`). A real submit time has an
empty `date_source`. In `windows/com.microsoft.Outlook/messages` (version 3) the field is
`timestamp_source`, next to `timestamp`; as an ordinary field it is in the record view, reports and
exports.
