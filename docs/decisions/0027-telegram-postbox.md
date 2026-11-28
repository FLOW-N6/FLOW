# ADR 0027 – Telegram Postbox: key from a file, SQL helper functions for binary values

- Status: accepted
- Date: 2026-11-10

## Context

Telegram (iOS) stores messages, chats and contacts in a key-value database ("Postbox",
`telegram-data/account-<id>/postbox/db/db_sqlite`). The engine lacked two things:

1. **The key is not in the keychain.** The database is SQLCipher 4 with a 32-byte plaintext header;
   key and salt (32 + 16 bytes) are in `telegram-data/.tempkey` next to the accounts (protected by
   the file system's data protection class). With an app passcode the file is additionally encrypted
   (different format, not covered).
2. **The values are binary.** Tables are named `t<n>` with `key`/`value`. The message key is composed
   of peer, namespace, time and ID (big endian); the values are a custom binary format
   (message entry with optional fields, containing encoded objects for attributes and media). Chat titles
   and sender names are in a different table; the join needs values from inside the
   message. A decoding step after the query (`source.decode`) is not enough for this: joins
   and file names of the media are produced in the query itself.

## Decision

- **`cipher.key.file`**: instead of a keychain entry, the key can be the content of a file in the image
  (file name only, at most 4 KiB, searched in the database's directory and above). Exactly one of
  `keychain` and `file`; `file` only with `sqlcipher4`. The check via the HMAC of the first page remains.
- **SQL functions in every extraction connection** (`crate::postbox::register`, deterministic,
  without side effects): `be_int(blob, start, length)` (general, for composite keys) and
  `postbox_json(value, 'message' | 'object')` (Postbox value as JSON). The query joins and computes with
  the SQLite JSON functions; `decode: { message: json }` makes the whole decoded value visible as
  `<column>_raw`, including attributes and media that no field names.
- The decoder is strict: a value that does not parse exactly (unknown type, length past the end,
  nesting too deep) yields NULL instead of guessed fields. Bytes of a message remaining after the
  known parts are kept as `tail` (hex) in the JSON.

## Consequences

- New: `ios/ph.telegra.Telegraph/messages` and `ios/ph.telegra.Telegraph/peers`; media are resolved to
  the locally downloaded files in `postbox/media`.
- The table numbers (`t2`, `t7`) are part of the Postbox format; if they change, the variant does not
  match and the run reports "Uncovered structure".
- Not covered: `.tempkey` with app passcode, secret chats (own namespaces, not documented) and
  deleted messages: for encrypted databases the search for deleted rows (ADR 0016,
  ADR 0025) does not run so far; this also applies to Signal and Session.
