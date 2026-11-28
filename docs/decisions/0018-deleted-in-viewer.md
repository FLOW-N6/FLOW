# ADR 0018 – Deleted records in the viewer, media and documents in their groups

- Status: accepted
- Date: 2026-11-08

## Context

Since ADR 0016 the engine takes over rows from earlier WAL states (`source_ref` `recovered:<state>:…`).
A click audit of the viewer on a real iOS 18 case with recovered rows showed three gaps:

1. Deleted records were not recognisable as such in the viewer, not filterable and not counted. The
   canonical data layer requires this (Q3, §4.3: `is_deleted` visible and filterable, included by
   default, counters in the navigation).
2. A group or category with mixed descriptions (e.g. "Messages" with chats and Signal attachments)
   opened in the gallery. The gallery shows only records with a medium: 142 messages became 9 tiles,
   "Technical" (323,000) became 24,800.
3. The media files and documents of the file system were listed under "Technical › File system"; the
   groups "Media" and "Documents" showed 3 and 0 respectively.

## Decision

- **Deleted** means: recovered from an earlier state of the source (`source_ref` starts with
  `recovered:`). A field `deleted` in the data does not count. Its meaning differs from app to app
  (flag, deletion time, counter).
- Case schema 6: `description_stats.deleted` counts the deleted records per description at write time.
  For older case files the viewer counts live.
- Viewer API: `deleted` on every artifact; filter `deleted=only|exclude` (if not given: included); `tree`
  returns `deleted` per description. Same computation in the sql.js adapter (HTML export).
- UI:
  - **Marking without colour:** deleted records are nowhere highlighted by colour (no tinted
    or italic row, no edge stripe, no red badge). The information is given as text: row tooltip
    with the state, detail view and source panel, badge "Deleted" on chat bubbles in a neutral font;
    plus the attribute `data-deleted="true"` on the table row and bubble.
  - **Counters:** ~~The tree shows the number of deleted records next to each counter.~~ Since 2026-11-09
    (ADR 0022) the UI no longer shows deleted records separately; the tree counts all records. The API
    still returns `deleted` per description (canonical data layer §4.3, `deletedCount`); the filter
    "Deleted" and the information on the record lead to the deleted records.
  - **Filter:** the filter panel has a section "Deleted" (Include, Deleted only, Hide),
    the "More" menu has the entries "Deleted only" and "Hide deleted".
- The gallery is the start view only if all descriptions in the selection that have data have a
  gallery (or are in "Media"). Otherwise the table comes first and the gallery remains switchable. In
  the gallery the line reads "… objects with media".
- `<platform>/filesystem/media` has the category `media`, `<platform>/filesystem/documents` the
  category `documents`. The platform filter for the descriptions over all files (ADR 0008) recognises
  them by `app.package: filesystem` instead of by category.

## Consequences

- Case files of schema 6 are not opened by older viewers (as with every schema version). The new
  viewer still displays schema 5; it then computes the deleted counters once live.
- The viewer also classifies older case files this way: if they still have `category: filesystem` for
  `<platform>/filesystem/media` or `…/documents`, it shows them under "Media" or "Documents".
- Anyone who clicks "Media" sees all images, videos and audio files of the image. The timestamps
  remain under "Technical › File system".
