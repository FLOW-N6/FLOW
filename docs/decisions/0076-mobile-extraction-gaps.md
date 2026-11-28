# ADR 0076: Mobile extraction gaps – keychain dumps, git messengers, TL text, encrypted caches

Status: accepted, implemented (2026-11-19) · extends: 0025 (key files), 0027 (Telegram), 0028
(carving), 0059 (optional columns, alias paths), 0071 (AI enrichment)

## Context

Current full file system extractions (Android 16, iOS 26, each as a zip archive of the file
system), compared database by database with what the catalog produced, show catalog gaps (new
descriptions and variants, recorded in the descriptions themselves) and engine gaps that no
description can close:

1. **The iOS keychain was not used.** Extractions can put a keychain dump next to the file system
   (`extra/KeychainDump/backup_keychain_v2.plist`). FLOW looked only for `*keychain.plist` in the
   root, and the dump has a different form: every row of the keychain database (version 8 and
   later) with encrypted `data` and `metadata`, plus the unwrapped metadata class keys. Without it,
   no keychain entries were reported and no encrypted app database could be opened.
2. **A messenger keeps its conversations as git repositories.** Jami writes each message as a
   commit (JSON in the commit message) below `files/<account>/conversations/<id>/.git`. No source
   kind could read git objects.
3. **Telegram on Android: message text missing.** `cache4.db` stores each message as a serialized
   TL record; the description reported only the table columns. Message ids also repeat across
   groups and channels, so the key (`mid`) was not unique.
4. **"Find My" caches are encrypted since iOS 17.** `Devices.data`, `Owner.data`, … are no longer
   JSON but a plist `{signature, encryptedData}`.
5. **Plists with out-of-range dates failed completely.** Apps write `DBL_MAX` or similar as
   "never"; the plist reader rejects such a date and with it the whole file (several preference files
   per phone).
6. **Media references with runtime paths** (`/data/user/0/<pkg>/…`, `/storage/emulated/0/…`,
   `/sdcard/…`, iOS `/var/…`) did not resolve to the extraction's `data/data/…`,
   `data/media/0/…`, `private/var/…`.
7. **Transcription after installing ffmpeg.** Recordings marked "not decodable" only because
   ffmpeg was missing were kept as they were, even with `--redo-failed`.
8. **Carving offered for logical extractions.** The option is pointless for file system archives,
   folders and backups (no unallocated space), but the form offered it.

## Decision

1. `keychain_backup.rs` decodes the dump: per entry the metadata key is unwrapped with the class
   key of `classKeyIdx`, the attributes are opened with it, the secret with the entry's own
   unwrapped key (each AES-256-GCM, 32-byte nonce, `_SFAuthenticatedCiphertext` archive, tag
   verified), the DER attribute sets become the flat form of a decrypted keychain list (`genp`,
   `inet`, `cert`, `keys`; values as text in `data`, `rowid`, `clas`). The plist extractor and
   `Keychain::parse` apply it transparently, so the existing keychain descriptions and every
   `cipher` read both forms. `Keychain::from_image` also takes keychain files one or two folders
   below `extra/` or `_key_files/` (not app files deep in the file system); the keychain
   descriptions match `*keychain{,_v2}.plist`.
2. New source kind `git`: the matched file is the repository's `HEAD`; loose objects (zlib) and pack
   files (offset and reference deltas resolved, bounded memory) are read beside it. One row per
   commit with author, committer, times, message, parents and `reachable` (false: no reference
   leads to it any more – rewritten history). New description `android/cx.ring/messages`.
   With `layout: jami` the reader adds what a commit does not carry: the sender's account (issuer
   of the device certificate) and name (display name, registered user name from the name cache),
   the direction (author account = account in `config.yml`), a conversation title from the other
   members, a display text for commits that are not plain text, and the transferred file where it
   is in the image (`extract/jami.rs`). Without it the chat view showed 64-digit device ids as
   senders, the repository id as title, no direction and empty bubbles.
3. SQL functions `tl_text(data, date)` and `tl_from_id(data)` (postbox.rs): the text is the TL
   string right after the `date` field, found by the known date value instead of walking the
   optional fields whose layout changes between layers; a hit counts only if length, padding and
   UTF-8 are valid. The sender is the `Peer` after constructor, flags and id. The description keys
   on `dialog:mid` and names group/channel dialogs from `chats`.
   Names: `users.name`/`chats.name` are lower-case search forms (`display name;;;username`), which
   showed as `…;;;` in the viewer. `tl_user(data, uid, field)` and `tl_chat_title(data, uid, name)`
   read the names as written from the records – the id is found by the row's known uid, a chat
   title must match the search form – and the description shows `First Last (@username)`, falling
   back to the cleaned search form, then to the id.
4. Cipher kind `chachapoly_record` (for `json` and `plist`) with key format `cryptokit_plist`:
   ChaCha20-Poly1305 (12-byte nonce ‖ ciphertext ‖ tag), key = `symmetricKey.key.data` of the
   keychain value (keychain entry `FMIPDataManager`). A file that is not such a container is read
   as before, so one description covers old and new versions. New dependency `chacha20poly1305`
   (MIT/Apache-2.0).
5. On `OverflowOrNanDate` in a binary plist the offending object (`0x33`) is rewritten to a real
   (`0x23`, same 8 bytes) and the file is read again: the value stays visible as a number instead
   of the file being lost.
6. The media index tries the storage aliases above when a reference does not resolve as written.
7. A stored transcript with status `unsupported` and error "ffmpeg not found" is tried again
   when ffmpeg is available now.
8. The image detection returns `carvable` (the image has volumes of its own; disk images inside an
   archive do not count). The carving options are disabled with a hint when no chosen exhibit is
   carvable, and the request carries `carve: false`.

## Consequences

- Keychain-dependent artifacts (passwords, encrypted app databases, "Find My") now work for this
  extraction form; entries whose tag does not verify are skipped, never guessed.
- `git` is generic: any app or user repository in an image can be described with it.
- The Telegram text is a heuristic with a validity check; service messages and media without
  caption have no text (NULL), which is correct.
- Not solved: the TikTok IM database on Android is page-encrypted (no key source known); an iOS
  Telegram account without synced messages has no message table and is reported as "uncovered"
  (false alarm).
