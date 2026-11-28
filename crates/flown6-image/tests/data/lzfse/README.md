# LZFSE reference streams

Encoded with Apple's reference implementation (`lzfse -encode`, https://github.com/lzfse/lzfse,
BSD licence) from synthetic inputs; the generator is `sample()` in
`crates/flown6-image/src/fs/lzfse.rs` (tests). No real data.

| File | Input | Blocks |
|---|---|---|
| `tiny.lzfse` | 40 bytes, seed 9 | `bvx-` (stored) |
| `small.lzfse` | 3,000 bytes, seed 1 | `bvxn` (LZVN) |
| `block.lzfse` | 65,536 bytes, seed 2 | `bvx2` |
| `multi.lzfse` | 400,000 bytes, seed 3 | several `bvx2` |
