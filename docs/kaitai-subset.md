# Kaitai Struct subset for `source.kind: binary`

Stage 2 description files reference a `.ksy` file under `catalog/formats/` via `source.ksy`.
The engine interprets it at runtime (no generated code, no engine release per format).
Anything not in this list is **rejected** at load time, not silently ignored.

| Area | Supported |
| --- | --- |
| Top level | `meta`, `seq`, `types`, `enums`, `doc`, `doc-ref` |
| `meta` | `endian: le\|be`, `encoding` (UTF-8, ASCII, UTF-16LE/BE, ISO-8859-1), `id`, `license`, … (the rest is not evaluated) |
| Attribute keys | `id`, `type`, `size`, `size-eos`, `encoding`, `terminator`, `pad-right`, `contents`, `enum`, `repeat`, `repeat-expr`, `doc`, `doc-ref`, `-orig-id` |
| Types | `u1 u2 u4 u8 s1 s2 s4 s8 f4 f8`, each with `le`/`be` suffix; `str` (with `size` or terminator), `strz`; bytes (no `type`, with `size` or `size-eos`); custom types from `types` (with `size` as a substream) |
| Expressions (`size`, `repeat-expr`) | integer; name of an earlier field of the same structure; `<name> + <number>`, `<name> - <number>`, `<name> * <number>` |
| `repeat` | `eos`, `expr` |
| `enums` | number → name; unknown values stay numbers |

Text in UTF-16LE/BE ends at the first U+0000 (fixed-length fields, lengths include the terminator); `terminator`
and `pad-right` work byte by byte and apply to the other encodings.

Not supported: `instances`, `process`, `if`, `switch-on`, `repeat: until`, `params`, `pos`/`io`,
general expressions, `imports`. Safety limits: nesting ≤ 32, repetitions ≤ 10 million,
`repeat: eos` must consume bytes on each iteration.

Protobuf and the SEGB container need no `.ksy` file, see `decode` and `source.kind: segb` in
`docs/description-format.md`. The interpreter cannot express either of them.

Every `.ksy` carries its own license header (`meta.license`); files from the Kaitai format gallery
keep their header and appear in `THIRD_PARTY_LICENSES`.

Output: a structure becomes a dictionary (field order as in `seq`), repetitions become lists,
`enum` values names, bytes blobs. `source.records` (JSONPath subset) selects the rows, e.g. `$.records[*]`.
