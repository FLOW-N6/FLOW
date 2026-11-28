# 0016 – Extractions, encrypted sources and deleted records

- **Date:** 2026-11-07
- **Status:** accepted
- **Changes:** ADR 0002 (zip container), ADR 0010 (decoding), description format v1 (backwards compatible)

## Context

Full iOS extractions often come as a zip in which the file system itself is stored as a (compressed)
zip, next to a decrypted keychain as a plist. Messengers such as Signal and Session store their
databases encrypted with SQLCipher; the key is in the keychain. Many system databases continuously
delete rows (location caches, cell towers) that are still present in earlier states of the SQLite WAL.
And values are wrapped several times in columns: protobuf with NSKeyedArchiver inside, zlib with
protobuf inside, JSON in plist data. The data layer requires deleted data to be taken over and marked (Q3).

## Decision

1. **Inner zip.** A zip in which one zip entry makes up at least 90 % of the data and starts with `PK`
   is opened by `open_zip` as `zip+zip`: the image provides the files of the inner archive and
   alongside them the remaining outer entries (keychain, hash list); for the same path the inner one wins.
   If stored uncompressed, the inner archive is read directly in the original; otherwise it is unpacked
   once into an anonymous temp file (8 MiB blocks, length and CRC-32 checked). `image_hash` remains the
   hash of the given file.
2. **Decoding (`source.decode`).** Besides `protobuf` there are `plist` (NSKeyedArchiver resolved; a
   plist stored as data is resolved further), `json`, `zlib` (an identifier byte before the zlib header
   is skipped) and `gzip` (≤ 256 MiB). Keys may be paths into values that are already decoded
   (`payload.8: plist`); steps on the same value are written as a list (`[zlib, protobuf]`). The order
   in the YAML is the order of application.
3. **Encrypted SQLite (`source.cipher`).** SQLCipher 4 (AES-256-CBC, HMAC-SHA512, PBKDF2), also with a
   plaintext header. The key comes from the keychain: `--keychain` or `*keychain.plist` in the root
   of the image; a `genp` entry is searched by account, service and access group (`*` as wildcard),
   verified against the HMAC of the first page. Only the temp copy is decrypted, the WAL with
   recomputed checksums. Without a matching key the file is a file error with a clear message.
4. **Neighbouring files (`source.attach`).** Files in the same folder are attached read-only
   (`ATTACH … AS <alias>`), only by file name; the query remains a single SELECT (R4).
5. **Deleted rows from the WAL.** For every SQLite source with a WAL, the engine reads the earlier states
   (main file without WAL, state after each commit except the last) in memory with the same query.
   Rows whose rowid is missing in the current state and whose content no longer occurs there are
   taken over – the most recent earlier version, once per content – with `source_ref`
   `recovered:<state>:rowid:<n>`, `deleted: true` and `recovered_from`. Limits: at most 2000 states and
   4 GiB (states × size) per file, files up to 512 MiB; without a rowid (aggregates and the like) no history.
6. **Smaller additions.** gzip-compressed databases are unpacked in the copy; `path_glob` understands
   `{a,b}`; `string` fields with `binary_as_hex: true` return binary values as `0x…`; numbers, booleans
   and timestamps stored as text in bytes (plist `data`) are read like text; ISO 8601 basic format and
   ASN.1 GeneralizedTime (`20251104123456.123456Z`); file type detection for CAF, AIFF/AIFC, KTX/KTX2 and
   Apple textures (`AAPL`).

## Trade-offs

- **Freelist and older WAL generations** are deliberately not read: pages without a reliable
  assignment to a state would yield rows with the wrong provenance. The WAL states, by contrast, are
  complete databases written by SQLite itself.
- **The same content under a new rowid** (deleted and re-inserted) does not count as deleted –
  otherwise tables that regularly rewrite their rows (labels, counters) would double their content.
- **Key search only in `genp`**: all known database keys live there; `inet`/`keys` would be of no use
  and would enlarge the search.
- **No text or regex source**: events from plaintext logs remain open; description files still
  contain no regex.

## Consequences

- More artifacts for databases with a WAL (on real iOS 18 images mostly location caches); they are recognisable in the viewer via `deleted`.
- Run time: a full iOS run with all descriptions takes about 30 % longer because of the WAL history
  (53 s → 70 s on a real iOS 18 image).
- Fixtures for encrypted sources are stored encrypted in the catalog, with a synthetic
  `keychain.plist` in the root of the fixture folder; `examples/sqlcipher.rs` generates them.
