# 0041 – Each file once, duplicates precomputed, filmstrips for videos

Date: 2026-11-12 · Status: accepted · extends: 0013 (derived structures), 0019 (copies, stacks)

## Context

While reviewing real Windows cases, the following stood out in the viewer:

1. A search for a file name showed the same picture several times: as a medium, in the recycle bin
   and as a timestamp row. It is one finding (one file), seen by several descriptions.
2. "Merge duplicates" and "Near-identical – normal" should be the default and not count as filters.
   Computed live, merging costs over 5 s per query at 2 million records.
3. Thousands of tiles without a thumbnail: UTF-16 text files (BOM `FF FE`) were detected as MP3.
4. Videos should be as visible as pictures: filmstrips in the gallery and the viewer.

## Decision

**Each file once (`fileOnce=1`).** Only records that represent the file itself
(`source.kind: file`), with the same source file and the same origin (`source_ref`), count as one
file. The record kept is the one with the lowest rank that also satisfies all other filters
(app-specific < media/documents < hints < timestamps), so that no hit is lost. Only without a scope
(search across all categories); the counts per category remain. The viewer sends the parameter only
with a search text. Rows of a database are never merged.

**Duplicates precomputed (schema 8).** `duplicates` and `description_stats.duplicates(_deleted)` at
the end of the run (same rule as previously live: same description and same content; not deleted
before deleted, otherwise smallest ID). The case index takes them over per exhibit (the same row on
two devices is two findings). Navigation, total count and histogram subtract the duplicates from the
counts; older case files compute live. "Merge duplicates" and "Near-identical – normal" are the
default in the viewer and do not appear among the active filters.

**Filmstrips (schema 9).** The run stores ten JPEG stills per video (edge ≤ 320 px) together with
their time position (`video_frames`), using ffmpeg: duration from `ffmpeg -i`, then an exact seek per
time position; 8 % margin (at most 3 s), evenly spaced. Because the pictures and time positions are
in the case file, the filmstrip also works without the original, without ffmpeg on the workstation,
in the portable case and in the HTML export, and the seek in the player lands exactly (no computed
time position). Viewer: player plus filmstrip (slider 1–10, click seeks). Gallery: if it contains
only videos, the tiles show five stills spread across the video (tile 3.2 times as wide; can be
turned off). Older case files: stills as before in the browser from the original. Hash set blocking
applies to the stills just as to the thumbnail.

**MPEG audio detection.** An MP3 without ID3 needs a valid frame header (layer II/III, valid bit rate
and sample rate) and, as far as the beginning reaches, the next frame exactly behind it. Audio MP4 via
the brands in `ftyp` (also compatible ones), for a generic brand via the extension `.m4a`/`.m4b`.

## Consequences

- Schema 8 and 9; existing cases stay readable (live computation, filmstrip in the browser).
- The wrong audio detection is baked into existing case files; it only disappears with a new run.
- The run needs eleven more short ffmpeg calls per video.
