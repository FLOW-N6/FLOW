# ADR 0004 – Additional crates beyond the fixed list

- **Date:** 2026-10-28
- **Status:** accepted

## Context

Section 2 of the implementation guide fixes the dependencies and requires a justification for
each additional one. This ADR collects the justifications for the engine and case crates; image
libraries are in ADR 0002, the CASE export dependencies in ADR 0005, the agent base in ADR 0001.

## Decision

| Crate | Version | License | Where | Justification |
| --- | --- | --- | --- | --- |
| `indexmap` | 2.x | MIT OR Apache-2.0 | catalog, engine | The field order of description files must be preserved (column order, determinism of the `data` JSON). `serde_json` with `preserve_order` uses it anyway. |
| `thiserror` / `anyhow` | 2.x / 1.x | MIT OR Apache-2.0 | all / CLI | prescribed in section 13. |
| `tempfile` | 3.x | MIT OR Apache-2.0 | engine, image | SQLite copies and LevelDB copies live only in temp directories that are reliably cleaned up. |
| `quick-xml` | 0.42 | MIT | engine | XML extractor (Android `shared_prefs`, configurations). std has no XML parser; quick-xml is pure Rust, has no dependencies and no DTD/entity expansion (no XXE). |
| `image` | 0.25 (only jpeg, png, gif, webp, bmp, tiff) | MIT OR Apache-2.0 | case | Thumbnails (section 5): decode and deterministically encode as JPEG ≤ 32 KB. This is impossible without a decoder; default features off, no threads, no formats with native dependencies. Inputs > 64 MB or > 80 Mpx are not decoded. |
| `ureq` | 3.5 (only `rustls`, `json`) | MIT OR Apache-2.0 | contrib | The only HTTP client, used only for `flowN6 truth extract` (the user's multimodal model: Anthropic, OpenAI or a local OpenAI-compatible endpoint). Blocking, no async runtime, rustls instead of OpenSSL, small dependency tree. Lives exclusively in `flown6-contrib/src/model.rs`; engine, case, export and view do not depend on `flown6-contrib`, so network code is unreachable from `run`/`view`/`export` (rule 2, test `rule2_no_network_code_reachable_from_case_commands`). Base64 for image content is hand-written (no further crate). |
| `futures-core` | 0.3 | MIT OR Apache-2.0 | view | Only the `Stream` trait, to stream media files with range requests instead of loading them fully into memory. No code, just a trait; already present transitively via axum. |
| `aes` / `hmac` / `pbkdf2` | 0.9 / 0.13 / 0.13 | MIT OR Apache-2.0 | engine | Decrypt SQLCipher 4 databases (Signal, Session and others) – only in the temp copy, key from the keychain (ADR 0016). RustCrypto, pure Rust, matching `sha2` 0.11; CBC and the WAL checksums are hand-written (no `cbc` crate). |
| `crc32fast` | 1.x | MIT OR Apache-2.0 | engine, image | SEGB checksums and the CRC-32 of unpacked zip entries (inner zip of an extraction, ADR 0016). Already in the tree transitively via `flate2`. |
| `regex` | 1.x | MIT OR Apache-2.0 | catalog, engine | `kind: text` and `records` + `pattern` (lines and matches in text, ADR 0017); guaranteed linear runtime, no backtracking. |
| `mail-parser` | 0.11 | MIT OR Apache-2.0 | engine | `kind: email` (`.eml`, `.emlx`): MIME, transfer encodings, character sets, date (ADR 0017). Pure Rust, feature `full_encoding` for non-UTF-8 character sets. |
| `aes-gcm` | 0.11 | MIT OR Apache-2.0 | engine | `cipher.kind: aes_gcm_record` ("Find My" records, ADR 0017). RustCrypto, matching `aes` 0.9; without default features (no `getrandom`). |
| `tower` | 0.5 (`util`) | MIT | view | `ServiceExt::oneshot`: the start page forwards requests to the router of the currently open case; the tests call the router this way without a socket. Already in the tree transitively via axum, no additional code. |
| `outlook-pst` (copy in `third_party/outlook-pst`) | 1.3.0+flown6.1 | MIT | mail | PST/OST (ADR 0085). Microsoft's reader after the open MS-PST specification, plus the fixes of `outlook-pst-ost` (real PSTs, Outlook 2013+ OST) and four reader fixes after `pstsmith` (embedded messages, `PtypObject`); reasons and list in `third_party/outlook-pst/FLOW.md`. Only reads: opened from a reader without a write handle. Dependencies `byteorder`, `tracing`, `flate2`, `thiserror`, all already in the tree. |
| `cfb` | 0.16 | MIT | mail | `.msg` files are Compound Files (MS-CFB); small, pure Rust, dependencies `fnv`, `uuid`, `web-time` (MIT/Apache-2.0). |
| `encoding_rs` | 0.8 | (Apache-2.0 OR MIT) AND BSD-3-Clause | mail | Text in legacy code pages (`PtypString8`, HTML and RTF bodies). Already in the tree via `mail-parser`. |
| `csv` | 1.4 | Unlicense OR MIT | engine | `kind: table` (ADR 0089): CSV/TSV with quotes, line breaks in fields and ragged rows. Small, by the author of `regex`; dependencies `csv-core`, `itoa`, `ryu`, `serde_core`. Workbooks (`.xlsx`) are read with `zip` and `quick-xml`, already in the tree (`calamine` would add a second `zip` version). |

Not adopted: a regex crate (description files contain no regex; glob and PII heuristic
are hand-written), a time crate (all formats are epoch arithmetic; ISO 8601 and calendar
after Howard Hinnant in `flown6-engine/src/time.rs`, with round-trip tests).

## Consequences

`tools/third_party_licenses.py` lists all crates with their license in `THIRD_PARTY_LICENSES`; CI
fails if a license is not on the allow list.
