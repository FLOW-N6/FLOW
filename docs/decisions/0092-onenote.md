# ADR 0092: OneNote sections and notebooks

Status: accepted, implemented (2026-12-07) · relates to: 0004 (additional crates), 0065
(hardening against broken data), 0078 (catalog level), 0085 (PST/OST, nested containers)

## Context

OneNote notebooks are common evidence on Windows computers (`Documents\OneNote Notebooks`,
OneDrive/SharePoint caches, exports, mail attachments). Until now FLOW did not know the format:
`.one` and `.onetoc2` files were neither identified, nor carved, nor read; the Explorer showed
them as hex only. Text, page times, authors and embedded files (attachments, pictures) of a
notebook were invisible in a case.

Both files are revision stores after the open specifications **MS-ONESTORE** (file structure:
header, file node lists, transaction log, object spaces, revisions, object groups, property sets,
file data store) and **MS-ONE** (the meaning: sections, pages, outlines, rich text, pictures,
embedded files; property and JCID values). A section (`.one`) holds one object space per page plus
one for the section; the table of contents (`.onetoc2`) lists the section files of a notebook and
their order. Every write appends revisions; older revisions, other contexts (page version history)
and unreferenced objects stay in the file until OneNote compacts it.

## Decision

1. **Own crate `flown6-onenote`** (no third-party parser). Read-only, no `unsafe`, no panics on
   malformed input: every offset is checked, list loops have a guard and a count limit, nesting
   of property sets is limited to 16. Dependencies: `flown6-log`, `thiserror`, `serde` and
   `encoding_rs` (Windows-1252 for `TextExtendedAscii`; already in the tree via `flown6-mail`,
   ADR 0004). No crates.io crate reads MS-ONESTORE completely and stays maintained; the format is
   small enough (≈ 2600 lines including the synthetic writer) to own and test against the specification.
2. **Model** (`flown6_onenote::parse` → `Document`): pages in section order (`ChildGraphSpaceElementNodes`
   of the section space) with title, level, creation and modification time, authors, paragraphs
   (text, last change, author), links, embedded files and **text only earlier revisions or
   versions hold** (`history`); page spaces the section no longer links stay as `linked: false`.
   The table of contents yields its section entries (name, file GUID, order, still current).
   Encrypted sections and the packaging variant (`.onepkg`-style store) are recognized and
   reported, not read.
3. **Identification and carving.** `flown6-case::magic` knows both file types by their
   `guidFileType` at offset 0. The carver (`Kind::OneNote`) checks the header (format GUID, file
   format versions, length), the root file node list fragment and every reference in it; a valid
   file is carved at `cbExpectedFileLength`, a damaged one is kept as a hard 1 KiB hit.
4. **Nested container `[onenote]`** like `[mail]` (ADR 0085): embedded files of a section in the
   image appear under `[onenote]/<path of the section>/<NNN page title>/<file name>` (or
   `unreferenced/…`), with the page's modification time; they are hashed, typed and processed like
   any other file. A lone `.one`/`.onetoc2` given as image is a single-file source.
5. **Extractor `kind: onenote`** (catalog level 6): one record per page (`item_kind: page`,
   `source_ref page:N`) and per table of contents entry (`item_kind: section`). Descriptions in
   `catalog/descriptions/windows/com.microsoft.OneNote/` (`pages`, `paragraphs`, `sections`),
   platform-neutral package. Fixtures are synthetic (`flown6_onenote::build`, author
   "Quorvin Testperson"); the example `make_fixtures` writes them again.
6. **Explorer:** tab "OneNote" for `.one`/`.onetoc2` in the file view; the server reads the file
   through the same path as the download (`/api/files/onenote`, hash set blocking and media store
   apply) and returns the model. Server only: the HTML export has no such tab; unreadable files
   fall back to hex with the reason.

## Checked against

Synthetic sections and tables of contents (unit and integration tests in `flown6-onenote`,
`flown6-image`, `flown6-view`) and real files written by OneNote for Microsoft 365 (December 2026;
two sections, one table of contents, kept out of the repository because they contain personal
data): page titles, body text, page order, times, authors, version-history context, table of
contents names and GUIDs, and exact carving lengths matched.

## Open

- **Embedded files and pictures** are only checked against synthetic files; real attachments
  (`<ifndf>` and `<file>` references in the store) should be checked against a real notebook.
- **Encrypted sections** (password-protected): recognized, content not read (needs the password
  and MS-ONESTORE 2.3.4 decryption).
- **Packaging variant** and `.onepkg` (CAB) archives: not read.
- **External files** (`onefiles` folder next to the section, `.onebin`): listed as `external`,
  not joined with the file next to the section.
- **Free space**: objects of dropped revisions that no file node list references any more are not
  searched (only what revisions still reference, including older ones).
- Ink, tables as structure, tags and OneNote 2007 sections (`.one` with the older file format) are
  not modelled; their text appears where it is stored as rich text.

## Addendum 2026-12-26: page times taken from paragraphs are marked

A page without a stored creation time got the earliest change of its paragraphs as `created`, one
without a stored change time (or with a paragraph changed later) the latest as `modified`, both
without a mark. The values stay, their origin is now in the data: `created_source` = `earliest
paragraph change`, `modified_source` = `latest paragraph change`; both are empty for the time stored
for the page. If a later paragraph change replaces a stored time, that one is kept in
`modified_stored`. `windows/com.microsoft.OneNote/pages` (version 2) has the three fields; the OneNote
tab of the file view adds "from paragraph changes". An earliest paragraph change is only an upper
bound for the creation of the page.
