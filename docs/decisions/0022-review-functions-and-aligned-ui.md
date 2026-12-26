# ADR 0022 – Review functions and aligned UI

- Status: accepted
- Date: 2026-11-08

## Context

FLOW Explore shows what the catalog reads from an image. Review tools were missing: finding search hits
in the text, analysing locations, seeing communication relationships, collapsing duplicates,
viewing files outside the descriptions, meaningful reports, fast tagging and a log of the
work done. Several devices of one case could only be opened individually.

The FLOW Explore UI shares its structure and styling with a second review application of the
project. Terms, designs and operation are meant to be the same in both. The common basis for the data
is `canonical-data-layer.md`.

Everything stays offline and local only (127.0.0.1). Nothing needs a model, a network or a
multi-user server. Derived information is marked as derived; the case file is not changed after
`flowN6 run`.

## Decision

### Review

- **Highlight search hits:** the words of the full-text search are highlighted in table cells, detail
  fields, raw data, chat bubbles, text and DOCX preview, with a navigator "Hit x/y". Only text nodes are
  changed, never via `innerHTML`.
- **Map:**
  - **Analyses**, computed in the browser from the points of the selection and marked as
    derived:
    - Stops: dwelling within a radius below a speed, for at least a duration; optionally
      gaps.
    - Stays near a place: enter coordinates or pick on the map.
    - Daily distances per source: straight-line distance, day according to the configured time zone.
    - Meetings of two devices: only in merged cases, radius and time window.
  - **Export** as KML/KMZ (folders locations, tracks, stops, gaps, place), GPX and GeoJSON
    (RFC 7946). A format of a specific analysis program is deliberately not offered.
- **Relations:** who communicates with whom, from the messages of the chat descriptions (`views.chat`).
  - **Identifiers normalised:**
    - Phone number with `+`/`00` international, otherwise as in the source; no country code is
      assumed.
    - E-mail in lower case; WhatsApp JID as a phone number.
    - Device user for outgoing messages and for "Me/Ich".
    - Otherwise a name that is valid only within its app.
  - **Edges:** sender → recipient, otherwise sender ↔ other participants of the conversation. The weight
    is the number of messages.
  - **View:** graph (force layout without a third-party library, at most 150 identifiers), connections
    with time range, CSV of the connections.
  - All filters apply to the graph.
- **Collapse duplicates** (`dedupe=1`): only one record per description and identical content. A
  non-deleted one takes precedence over a recovered one.
- **File system:**
  - With `--image` live from the image's file list; for each file, whether and how often it occurs in
    the case.
  - Without an image, from the paths in the case file (`source_files`), with an unobtrusive notice that
    files without a description file are missing.
  - Content via HTTP range (`/api/files/content`) with text, hex and SQLite viewer; the SQLite viewer
    reads page by page and read-only.
  - "Show records from this file" and "Show in file system" connect file system and data.
- **iWork:** Pages, Numbers and Keynote are detected; their embedded preview becomes the thumbnail.
  The iWork viewer reads the ZIP package in the browser: package content (name, size, CRC-32), embedded
  images and a text extract from the object archives (IWA: Snappy blocks with protobuf objects;
  paragraphs from the text storage, cell values from the tables' data lists). The extract is marked as
  "best effort, not a faithful rendering"; the older XML format is read as plain text.
  Package folders (instead of ZIP) are shown by the file system view as folders.
- **Reports:**
  - Presentation per category: list, chat history (tagged conversations with their messages) or
    thumbnails (JPEG embedded in PDF and DOCX).
  - Upper limit per section; the report states how much lies beyond it.
- **Tagging:**
  - Context menu (right click) in table and gallery: tags 1–9, tag, comment, copy path, SHA-256 and
    record key, show in file system.
  - Keyboard shortcuts 1–9, T, C and `?` (overview); command palette with Ctrl+K.
  - Every tag change can be undone: toast "Undo" (8 s) and Ctrl+Z.
- **Activity log** in the sidecar (`activity`, append-only via trigger):
  - Tags, comments, bookmarks, reports and lists, each with action and time.
  - Reports and CSV exports with SHA-256 of the generated files.
  - View in "Reports", export as CSV.

### Several images in one case

`flowN6 merge --out fall/case.db A=a/case.db B=b/case.db` merges case files into a new one; the
sources remain unchanged.

Extended by [ADR 0033](0033-case-with-several-exhibits.md): case folder with exhibits, exhibits
acquired one after another, case index without recomputation, operation in FLOW. `merge` remains for a
single merged case file.

- **Paths:** each source is under `<name>/…` (path prefix). `meta.sources` lists name, SHA-256 of the
  source case file, image type, engine and catalog.
- **Record keys** are computed from the new path. Tags, comments and bookmarks of the
  source sidecars are carried over; tags are merged by name.
- **Description files:** once per ID; for differing versions the higher version applies (notice).
  Media once per SHA-256, with thumbnail and perceptual hash.
- **Viewer:**
  - Filter "Sources" (`sources=`).
  - File system with one root per source.
  - Map with tracks per source and the "Meetings" analysis.
  - Identical identifiers of different devices form one node in the relations graph.

### Aligned UI

- **Terms:**
  - In the UI an entry is called a **record** (not "artifact"; the agent's artifact search
    keeps that name).
  - The browser category is called **Web history**; "History" is reserved for the chat tab.
  - Light/dark is called **colour mode**; **design** is the palette.
- **Designs:** Workbench (formerly "A1"), Graphite, Precision, Standard, Standard contrast, Forensic,
  Slate, Carbon and Obsidian, each in light and dark (`data-design`).
  - Density Comfortable, Compact or Dense (`data-density`), independent of design and colour mode.
  - Stored jointly for all programs (`settings.json`).
- **Bookmarks are a tag:**
  - Older sidecars are migrated once on opening: tag "Lesezeichen", entry in the
    activity log.
  - Bookmarks can therefore be filtered and reported like any tag.
  - The API `/api/bookmarks` and `bookmarked` remain for compatibility and read or set the tag.
- **Deleted records:** are never highlighted by colour (ADR 0018).

### Addenda (2026-11-09)

- **Uniform provenance:** every record viewer (Data, Timeline, Map) has a collapsible block
  **"Provenance"** at the end of the "Details" tab: source (for merged cases), collection,
  origin (source reference), record, record key, deleted yes/no, path, SHA-256 and MD5 of the
  source file, description file and status; below that raw time values, media assignment and
  timestamps of the source file. The separate "Provenance" tab and the strip above the tabs are
  dropped; conversations show the same block below the header.
- **Navigation terms:** in the UI the levels are called **Category › Subgroup ›
  Collection** (data model, API and catalog keep `group`, `category`, `description`). A subgroup
  with exactly one collection of the same name appears only once. The command palette also finds
  collections.
- **HTML export:**
  - List matching with the lists and their hits (filter, column, badges, hits per value), but
    **without the entries** of the lists and without the path of their source file. Files hit by a
    list with effect "Block" are not copied.
  - Relations with the same filters as in the viewer (same normalisation, `web/src/relations.ts`).
  - File system from the case file's paths; content only for exported media.
  - `scripts/compare.mjs` checks all three against the server (demo with `--lists`).
- **Gallery stacks across the whole selection:** `GET /api/stacks?…&mode=&keys=` counts the
  records per stack under the current filters (not only the loaded rows); the gallery shows this number.
- **Deleted records not shown separately:** the category tree no longer shows a number of deleted
  records (not in the tooltip either). Deleted records remain identifiable as text on the record
  (details, provenance, row tooltip, badge on chat bubbles) and reachable via the "Deleted" filter. The
  API still returns `deleted` in the tree, so that the data remain compatible with the canonical data
  layer (§4.3).
- **Merged cases:** conversations of the same name from different devices stay separate
  (key `<source> · <thread>`, also in the relations graph); the "Sources" filter also applies to the
  conversation list.

## Consequences

- **Views:** the left sidebar has Data, Timeline, File system, Relations, List matching and
  Reports. In the HTML export, File system (from the paths), Relations and List matching (hits only)
  are available read-only; Reports are not.
- **Analyses are review aids:** stops, meetings, relations and "near-identical" are not
  evidence and are marked as derived everywhere.
- **Merged cases:**
  - Annotations created in the source sidecars after merging are not carried over.
- **Shared styling:** designs, classes and viewer components (image canvas, DOCX sanitising,
  ZIP limits, SQLite reader) match the second application. Changes there must be mirrored here
  and vice versa.

## Addendum 2026-11-27: filter panel on narrow windows

At 1280 × 720 with the filter panel and the record viewer open, the column "Content" was no
longer visible. Below a window width of 1400 CSS pixels, opening a record (data table, gallery,
timeline, conversations, message list) now closes the filter panel; the column order and the
layout stay as they are. "Filters" in the top bar reopens it with one click, and after that it
stays open for the rest of the browser session (sessionStorage). A pinned panel never closes by
itself, and switching views opens or closes it as before.

## Addendum 2026-12-26: stays near a place

"Stays near a place" counts stays, not location points:

- Only positions of the device (`views.map.subject: device`) form a stay, as for stops, daily routes
  and meetings. Other locations within the radius (searches, saved places, other people) and device
  positions without a time are listed separately and labelled.
- A period without recording longer than a limit ends a stay ("Longest gap", default 60 minutes),
  because presence is not proven during the gap. Before, recordings months apart became one stay if
  no point outside lay in between. With sparse recording a long or overnight stay is therefore split;
  the hint says so, and a larger limit joins the parts.
- A result without duration (one point, or several with the same time) is a "single position". It is
  not a stay and is not in the number of stays.

The exports (KML/KMZ, GPX, GeoJSON) contain the place, not the stays; they do not change.
