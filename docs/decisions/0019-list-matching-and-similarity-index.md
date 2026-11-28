# ADR 0019 – List matching and similarity index

- Status: accepted
- Date: 2026-11-08

## Context

Up to this point FLOW knew hash lists only as a block: `flowN6 view --hashset` and `<case>.hashset.txt`
(one SHA-256/MD5 per line) prevent hits from being revealed. Review needs more:

- **Highlight** hits of known suspicious files and show them specifically.
- Hide **known harmless** files (operating system, apps).
- Read the usual exchange formats: NSRL (RDS) and VICS JSON with categories.
- Search terms and regular expressions as a list across the whole case.
- Find **near-identical images** (downscaled, re-encoded, rotated, mirrored), stack them in the gallery
  and match them against lists of known images.

## Decision

### Lists in the sidecar

Lists belong to the review, not to the run: they live in the sidecar `case.notes.db`; the case file
remains unchanged.

- **Kinds** (`kind`):
  - `hash`: MD5, SHA-1 or SHA-256;
  - `keyword`: terms as in full-text search, regular expressions as `/…/` or `re:…`;
  - `pdq`: PDQ hashes of known images.
- **Effect** (`policy`):
  - `alert` highlights;
  - `known` (known, harmless) can be hidden;
  - `block` blocks revealing the media, like the hash set.
  - Keyword lists always highlight.
- **Formats**:
  - one line per value (`lines`), optionally with a label;
  - CSV with header row (columns MD5/SHA-1/SHA-256/PDQ, Name/Label, Category);
  - VICS JSON (`value[].Media[]`, category and name per medium);
  - NSRL RDS: SQLite from version 3 (table `FILE`) or `NSRLFile.txt` of older versions.
  - The format is detected from the content.
- **Entries**:
  - NSRL is not copied; matching reads the file every time.
  - All other lists are stored in the sidecar, with provenance (path, size, SHA-256 up to 2 GiB).
    Pasted text has no path; its size and the SHA-256 of the text (UTF-8) are the provenance and go
    into the activity log.
  - Rejected lines are counted and reported with examples.
- **Tables**: `lists`, `list_entries`, `list_file_hits` (per SHA-256 of a file) and `list_hits` (per
  `record_key`).
- **IDs**: a list ID is never handed out twice, also after deleting (highest ID in sidecar `meta`
  `lists_last_id`; older sidecars take it from the `list.create` entries of the activity log). A
  deleted list's ID leaves the viewer's data filter, with a notice.

### Matching precomputed

Matching runs in the background when a list is created or replaced, on a separate, read-only
connection to the case file. The hits are stored so that they take effect everywhere: in filters,
counters and badges.

- **Files**: hashes from `media` and `source_files`.
- **Records**:
  - A record is a hit if one of its media is a hit or if it itself describes a file of the file system
    (`<platform>/filesystem/…`).
  - A database from which a thousand messages originate does not make every message a hit.
- **Terms**: via `artifacts_fts`. Regular expressions only over the values of the records, not over
  the field names. The hit value of a regular expression keeps its marker (`/…/`), so a term and a
  regular expression with the same text stay two hit values.

### Similarity index (PDQ)

- **Method**:
  - Port of the PDQ reference implementation, bit-identical to its values (test).
  - Plus the eight rotations/mirrorings and a colour signature (4×4 grid of mean colours).
  - Transparency is composited onto white.
- **Thresholds**:
  - strict: PDQ ≤ 10 and colour ≤ 8;
  - normal: PDQ ≤ 20 and colour ≤ 16;
  - similar: PDQ ≤ 31, only as a suggestion, never stacked;
  - quality ≥ 50, otherwise an image stays on its own: no stack, no similar images (in either
    direction), no PDQ list hit. Such images are too uniform (e.g. a single colour) for their hash to
    say anything; `/api/similarity` counts them (`tooUniform`), the list view says that they were not
    compared, and `/api/media/<sha>/copies` marks the image (`tooUniform`).
- **Stacks**: using the representative method, without chaining.
- **Search**: complete up to distance 31 via a multi-index (16 words of 16 bits).
- **Case schema 7**:
  - Table `perceptual` with `sha256`, `pdq`, `dihedral`, `quality`, `color`.
  - Computed during the run from the original, in the same decoding pass as the thumbnail.
  - HEIC via the image decoded by ffmpeg; videos remain without a hash.
  - Version of the computation in `meta.perceptual_version`.
- **Older case files**: at the push of a button, the viewer computes the hashes from the media store
  or the image into the sidecar after the fact (table `perceptual`, failures in `perceptual_failed`).
- **PDQ lists**: hit images up to distance 31 across all variants.

### Viewer

- **API**:
  - `/api/lists` (create, change, delete, `entries`, `match`, `matches` with examples);
  - `/api/similarity` and `/api/similarity/compute`;
  - `/api/media/<sha>/copies`.
- **Filters**: `lists`+`listMode=with|without`, `alerts=only`, `known=exclude|only`. If not given,
  everything is included.
- **Output**:
  - `lists` on every record, `lists` and `stack` on every medium.
  - `alerts` per description in the tree.
  - `listHits` in the detail view.
- **UI**:
  - View "List matching" in the left sidebar.
  - Filter section "List matching".
  - Column "Lists" and badges in table, gallery and detail view.
  - Gallery: "Stack identical files" (identical, near-identical strict/normal) and thumbnail size.
  - Tab "Copies": locations of the same file, near-identical and similar images with distance.
  - Notice everywhere: a review aid, not proof of identity.
- **CLI**: `flowN6 lists add|match|show|remove` for automation without the viewer.

## Consequences

- **Schema 7**: case files from schema 7 on are not opened by older viewers. Older case files get the
  similarity index via the sidecar; without an image or media store it stays empty, and PDQ lists
  report "Similarity index missing".
- **Hash set**: the hash set next to the case file (`--hashset`) remains. It acts like a list with
  effect "Block" that is not stored in the sidecar.
- **HTML export**: contains no list matching and no similarity index. The copies list there shows
  only locations of the same file.
- **Gallery stacks**: are formed over the loaded rows. A stack can therefore have further members
  further down in the gallery that are only added when scrolling.
- **Licence**: the PDQ licence text (BSD) is in `licenses/third-party/PDQ.txt` and
  `THIRD_PARTY_LICENSES`.

## Addendum 2026-11-27: fast list filter, values-only term hits (geo-rel G10, G4)

- **List filter with many hits:** a filter on lists (`lists` with `listMode`, `alerts=only`,
  `known`) with at least 100,000 record hits is resolved once to the set of record IDs and kept
  in memory per selection (`crates/flown6-query/src/list_sets.rs`). Its revision is read on every
  query from `notes.lists` (status, match time, hits, policy, creation time of the lists
  concerned): a new match, a deleted list – also one whose ID is taken again – or a changed
  policy builds the set anew. The set reaches SQLite as a JSON ID list when it is a small share
  of the case, otherwise through the folder filter's function `flown6_folder` over ID ranges
  (`NOT …` for "without"). Smaller lists keep the semi-join over `notes.list_hits`, which is fast
  for them; the HTML export (sql.js) keeps it too.
- **Term hits on values only:** the full-text index covers the raw JSON of the records, keys
  included, so a term like `media_size` or `null` hit every record of a kind. Keyword lists and
  the search now check the hits of such terms against the **values** of the record (the same
  values-only text as the regular expressions, tokenised like the index: phrases, prefix of the
  last token, case and Latin diacritics folded). The check runs only when a term is the start of
  a field name of the case's descriptions or of `null`/`true`/`false`; it never drops a hit it
  cannot judge (unreadable JSON). The search does it with the SQL function
  `flown6_values_match(a.data, ?)` after the full-text clause. A values-only full-text index is
  planned for the next case-format change; the HTML export keeps the raw-JSON search.
