# 0010 – SEGB and Protobuf without `.ksy`

Date: 2026-10-30 · Status: accepted, not yet checked against real files

## Context

Biome streams (iOS, macOS) live in SEGB containers with Protobuf payloads. The Kaitai subset cannot
express this: no alignment by modulo, no `pos`/`instances` for the table at the end of the file in v2,
no `if`/`switch-on` for the version, no varints. Moreover, Protobuf is not a layout: fields appear in
any order, are missing or repeat, and a `.ksy` would only describe the wire format, never the
meaning. The existing type `blob` stores only length and hash; the content would be lost.

## Decision

- **`source.kind: segb`:** a built-in reader for v1 and v2 instead of a larger Kaitai interpreter.
- **`source.decode: { <column>: protobuf }`:** a decoder in the engine, for every source kind except `file`. The
  meaning of the fields is in the description file (`from: payload.4.1`); new artifacts need no release.
- **Ambiguity:** the decoder keeps all readings, the field chooses. Path and `type` decide between text
  and message, `type` between `double` and integer, `zigzag: true` selects `sint`. Repeated fields can always
  be read as a list. Rules in `docs/description-format.md`.
- **Nothing is lost silently:** each decoded column automatically becomes the field `<column>_raw` (`json`). This
  fits into the case file (`artifacts.data`) without a schema change and matches `raw_ref` and Q4 in
  `canonical-data-layer.md`. Deleted entries are kept and carry `deleted` (K3, Q3). A length-delimited field
  that is neither text nor message appears there as `{"len","sha256","hex"}`; `hex` goes up to 64 KiB, beyond that
  it is truncated and marked with `"hex_truncated": true` (addendum 2026-11-04: previously only length and hash).
- **Partial results:** if a file fails mid-read, the rows up to that point are kept and the error is attached to
  the file (Q5). This applies to all source kinds.
- **Redaction:** field numbers are structure and are kept. Because they have no names, the coordinate rule
  does not apply via the name: floating-point numbers with a fractional part and magnitude up to 180 are shifted in samples, their
  integer reading is never shown, and in fixtures floating-point numbers without a time reference are replaced.
  (Addendum 2026-12-26: no longer shifted, but replaced by a random point of the test rectangle that depends on
  a secret of the run, see the addendum to rules 3 and 4 in ADR 0000.)

## Sources

Layout (v1 and v2) taken from two open-source readers, not from our own analysis; only format knowledge, no
code copied:

- [ccl-segb](https://github.com/cclgroupltd/ccl-segb), commit `23c3f7d3d969a79627b738ba0a2486c31d675753`,
  MIT (`ccl_segb1.py`, `ccl_segb2.py`: header, entries, trailer v2),
- [segb-core](https://crates.io/crates/segb-core/0.2.0) 0.2.0
  ([repository](https://github.com/SecurityRonin/segb-forensic)), Apache-2.0 (offsets).

Both are listed with license text in `licenses/third-party/` and `THIRD_PARTY_LICENSES` as well as in
`docs/decisions/0003-catalog-sources.md`.

## Open

- **No real file read.** Tests run against self-written files based on the same sources and cannot
  uncover a shared mistake. Particularly to be checked: the CRC in v2 (`crc_ok`), placeholders (state 4),
  end of data and unused area in v1.
- **No Biome descriptions in the catalog.** Field numbers must be evidenced per iOS version.
- Protobuf inside gzip (Notes) and Android Protobuf files without a container are not covered.
