# 0031 – Viewer: subcategories by file type, arrangement of table and viewer, directory tree

Date: 2026-11-11 · Status: accepted · extends: 0015 (media visible by default),
0017 (attachments), 0022 (harmonised user interface), 0029 (thumbnails for documents)

## Context

- Attachments of chat apps were only listed with their app under "Communication". Anyone wanting to
  review all images or all PDFs of a case had to open each app separately.
- "Media" and "Documents" were structured by collection (description file), not by what the user is
  looking for: images, videos, audio or Word, Excel, PDF.
- When a row was selected, a separate source panel appeared below the table. It took height away
  from the table and showed information that belongs to the record in the viewer.
- Table and viewer were always side by side. On a notebook this leaves too little width for both.
- The file system was a flat list per folder; navigating deep trees took many clicks.
- The viewer's content area cut off whatever was taller than itself: the hex view, but also long
  details with the "Origin" block and the preview with metadata.
- The "Case" section in the filter bar is not a filter.

Decisions (2026-11-11): subcategories as below; documents start in the table; the source panel
becomes a tab of the viewer; a button stacks table and viewer vertically, default side by side,
stacked in the timeline; file system with an expandable tree on the left; remove "Case" from the
filters; extend the canonical data layer minimally.

## Decision

### Subcategories by file type

"Media" is divided into **Images, Video, Audio, Other**, "Documents" into **Word, Excel, PowerPoint,
OpenDocument Text/Spreadsheet/Presentation, PDF, Text, Other** and, as before, **Notes**. What counts
is the MIME type of the linked medium (`media.mime`, detected from the content), not the collection:
a message with an image is listed under "Media › Images" and still with its app.

- New request parameter `kind=<list>` (`query::kind_clause`, mirrored as `kindClause` in the sql.js
  adapter). It is a **filter**, not a scope: the fast paths via the counters per description
  (ADR 0013) therefore do not apply and cannot return wrong numbers.
- The keys are the `subcategoryKey` of the canonical data layer (section 3.1 there): `images`,
  `video`, `audio`, `media-other`, `word`, `excel`, `powerpoint`, `writer`, `calc`, `impress`, `pdf`,
  `text`, `documents-other`. The mapping exists once as an SQL expression (`KIND_EXPR`) and once for
  the gallery in the frontend (`mediaKind`).
- "Other" includes the category's records without a linked medium (the file is missing in the
  image), so that nothing drops out of the group. With `notes` the category "Notes" is added; this
  way "Documents" as a whole is one query.
- `/api/tree` additionally returns `kinds` (records per file type, only those with hits) and `groups`
  (records of "Media" and "Documents" in total). A record with an image and a video counts in both
  subcategories but once in the group; that is why the group count is delivered separately.
- In the frontend `nav.category` carries `kind:<key>` for a file type. Breadcrumb, search and
  command palette need no special handling for it.
- Default view: media as a gallery, documents as a table. The documents gallery shows the
  thumbnails of the first page (ADR 0029); without a thumbnail, the tile with type and name.

### Viewer and arrangement

- **"Source" tab** in the viewer replaces the panel below the table: record, source file, excerpt of
  the description file, raw data of the source row.
- **Stacked instead of side by side:** button in the header of each viewer (`LayoutSwitch`). The
  choice is remembered per area (`flown6-viewer-stacked:<area>`): one shared area for data, chats,
  file system and lists, a separate one for the timeline with default "stacked". The viewer's height
  can be dragged. When collapsed, a narrow bar remains for showing it again.
- **Scrolling:** the viewer's content area scrolls itself (`.viewer-frame__body`). In the hex view
  the page navigation stays fixed and the excerpt scrolls.
- **File system:** directory tree in the left bar (where the filters otherwise are), folders are
  loaded when expanded; the table shows the files of the selected folder. A search lists hits
  including the folders below as before. Tree and table share the queries.
- **"Case"** is no longer in the filter bar; its information opens from the case name in the header.

## Consequences

- Case files stay unchanged; everything new is a read view. Older case files also show the
  subcategories.
- The HTML export behaves the same (`web/scripts/compare.mjs` compares `kind` and the counters).
- Cost: the counters per file type are a group query over `artifact_media ⋈ media`, without filters
  without `artifacts`. Like the other counters it is cached.

## Open

- The counters per file type are not precomputed (no entry in the derived structures). The runtime
  on a case with millions of media has not been measured.
- Hits of "Highlight" lists appear on the group, not on the individual file type.
- The table of a file type shows the general columns (time, type, content, path); dedicated columns
  for file type and size are missing because the server cannot sort by them.
- When the arrangement changes, the viewer is rebuilt: the selected tab falls back to the default.
