# 0017 – Text logs, e-mails, Spotlight, encrypted records and attachments

- **Date:** 2026-11-08
- **Status:** accepted
- **Extends:** ADR 0016; description format v1 (backwards compatible)

## Context

After ADR 0016, artifact types remained open on an iOS 18 test device that could not be reached with
the existing source types: events in text logs (power off, restart), the content of `.emlx` files,
CBOR values (X/Twitter), AES-GCM-encrypted records of "Find My", encrypted Signal attachments,
Spotlight attributes in MDPlist format (also embedded in journals), links and search terms in text
(URLs in mails, search parameters in visited pages) and several records in one decoded value (threads).
In addition, `flowN6 synthesize` carried parts of real digit sequences into fixtures.

## Decision

1. **New source types.** `text`: one row per match of `source.pattern` (regular expression; named
   groups become columns, plus `line` and `text`). `email`: one RFC 5322 message per file, `.emlx`
   with length line and plist trailer (`mail-parser` decodes transfer encodings, character sets and
   MIME words). `mdplist`: every MDPlist (`DE BA 00 01`) in a file, also embedded; matches that cannot
   be decoded are counted and reported as a file error.
2. **New decoding steps.** `cbor` (RFC 8949), `mdplist`, `url` (percent encoding, `+` = space),
   `html` (entities). Pure text steps do not produce a `<column>_raw`.
3. **`records` for all source types** except `file`, after decoding: one row per match of the path;
   the match is under `item`, the row remains reachable. With `source.pattern`, one row per match
   of the expression in the text at that path (`item`, `item_<group>`). `decode` keys on `item…` take
   effect after splitting. `source_ref`: `<row>/<path>` or `…@<byte-offset>`.
4. **`cipher.kind: aes_gcm_record`** (`plist` only): file = plist list `[nonce, tag, ciphertext]`,
   AES-256-GCM with a 16-byte nonce, raw key from the keychain, plaintext again a plist. The tag is
   verified; without a matching key the file is a file error.
5. **`source.files`**: a column names a file in the image (relative to the source file, searched
   outwards, or absolute); its content becomes a bytes column, optionally decrypted
   (`decrypt: signal_attachment`: IV ‖ AES-256-CBC ‖ HMAC-SHA256, HMAC verified, truncated to `size`),
   plus `<name>_status`. Everything in memory, at most 256 MiB per file. Because the step sits in the
   extractor, `flowN6 extract` and the source panel return the same plaintext as the run.
6. **`media_ref` with content** always becomes a medium (also text or PDF); a `blob` field only for
   image, audio or video as before.
7. **Value tables on the field** (`values`, `string` only): codes become text (`{1: outgoing, 2: incoming}`),
   unknown values are kept as text.
8. **`sample --redact` for text**: words that occur in many lines stay, rare ones become `x…`,
   every digit `0`; plus the most frequent line shapes. This makes it possible to describe logs
   without seeing their content.
9. **`synthesize`**: digit sequences of 5 or more digits (text and numbers, except primary keys) are
   replaced; keys with 5 or more consecutive digits count as data, not as structure.

## Consequences

- New dependencies: `regex`, `mail-parser`, `aes-gcm` (ADR 0004). MDPlist and CBOR are written in-house
  (format knowledge for MDPlist: mdplistlib, MIT, in `THIRD_PARTY_LICENSES`).
- Spotlight journals are delivered as decoded trees; the meaning of the list positions is not
  documented and is not guessed.
- Decrypted attachments exist only in the case file (hash, thumbnail) and in the media store after
  `flowN6 extract`; the image remains unchanged.
