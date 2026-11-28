# ADR 0087: Evidence media are not kept in the browser's cache

Status: accepted (2026-11-26) · relates to: 0013 (viewer performance), 0079 (server mode)

## Context

Measurements showed that media, thumbnails and video stills
(`/media/{sha256}`, `/media/{sha256}/thumb`, `/media/{sha256}/frame/{i}`) are sent with
`Cache-Control: no-store`. Every time a gallery, chat or detail shows an image again, the browser
asks the server for it again. Addresses with the SHA-256 never change their content, so
`immutable` caching, or at least `ETag` with `private, no-cache` (a cheap 304), would make
scrolling back through a gallery and reopening records faster.

Two things speak against it:

1. **Blocking must apply at once.** A hash set loaded later (known illegal material, ADR 0019 lists
   with the policy "block") or a blur setting must hide a medium immediately. A copy in the
   browser's cache would still be shown from there, without the server being asked.
2. **Evidence on the examiner's disk.** The browser's disk cache is outside the case folder, not
   covered by the case's access rules, not deleted with the case, readable by other programs of
   the user, and in server mode (ADR 0079) it lands on every client machine that looked at the
   case. For images of victims or illegal content this is not acceptable, and it cannot be
   cleaned up reliably afterwards.

## Decision

- Media, thumbnails and video stills stay `Cache-Control: no-store`; no `ETag`/`304` either
  (a revalidation would need the copy in the cache).
- What may be cached: the UI's own files (`/assets/*`, `immutable`), and JSON answers without media
  bytes with `ETag` + `private, no-cache` as before.
- Speed for media comes from the server side instead: thumbnails and stills are precomputed at
  processing time and served from the case's media store with a short lookup; the browser keeps
  decoded images only in memory for the life of the page (normal `<img>` behaviour, gone when the
  tab closes).

## Consequences

- Scrolling back through a large gallery requests the thumbnails again (a few ms each on a local
  case; more over the network in server mode).
- Anyone who wants to change this later must solve both points above first (e.g. a cache only in
  memory via a service worker with explicit purge on block, never on disk).

## Addendum 2026-11-27: names of downloaded originals (decision D7b)

`/media/<sha256>?download=1&name=<original name>` delivers the original as a download
(`Content-Disposition: attachment`) named `<first 8 hex digits of the SHA-256>_<original name>`,
e.g. `086e8c2d_tides.pdf`: unique and traceable to its hash in an export folder, and it opens
with the right program. The name is cleaned for every file system (no path, no separators,
control or reserved characters, no leading/trailing dots or spaces, at most 120 characters);
the exact UTF-8 name goes percent-encoded into `filename*` (RFC 6266/8187), the quoted ASCII
fallback cannot add parameters. Without a usable name the full hash is the name. Only a
delivered original becomes a download; error answers stay as they are. Without `download=1`
the answer is unchanged (`inline`). The download buttons of the record viewer, of every medium
and of the file viewer use this; the file viewer names originals read from the image the same
way when their hash is known.
