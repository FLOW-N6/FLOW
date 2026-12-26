# 0015 – Media visible by default

Date: 2026-11-07 · Status: accepted · changes: 0000 (rule 8, rules in the viewer)

## Context

FLOW Explore showed images, video and document thumbnails blurred until released, with an
eye button on every tile and a session switch in the settings. In practice, media almost always
need to be recognisable while reviewing; the blur cost clicks in every session, and the button
covered part of small tiles.

## Decision

- Media are visible by default (`/api/settings/unblur` returns `all: true` when the current
  session has no setting; the HTML export likewise).
- Showing blurred is an option in the three-dot menu of the artifact and chat views
  ("Blur media"). As before, it applies only until restart and is stored in the sidecar.
- Tiles no longer have a button. In blur mode a single medium can be revealed in the large view
  (eye button there as before).
- Hash set hits stay blocked as before: no content, only hash and path.

## Consequences

- Anyone working with incriminating material must turn on the blur themselves at the start of each
  session.
- Storage format in the sidecar unchanged (`{"session", "all", "images"}`); only the default value is new.

## Addendum 2026-12-26: documents

"Blur media" also covers the previews of documents:

- PDF: the pages are pictures, the whole preview is blurred.
- DOCX: the embedded images are blurred, the text stays readable. The preview runs without scripts,
  so switching the blur reloads it and it starts at the top again.
- iWork: the embedded images are blurred, as before; the preview can now be revealed even if the
  document has no thumbnail.
- Thumbnails of documents were blurred before and stay so.

A single document is revealed in the large view with the same button as an image, by its hash; its
thumbnail is then revealed as well. The previews of text, mail, OneNote, property lists and SQLite
show no images. The blur is a display aid: downloading or opening the original is not affected.
