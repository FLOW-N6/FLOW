//! LZFSE decoder (APFS/HFS+ transparent compression, decmpfs types 11 and 12).
//!
//! Own implementation following the public format of Apple's reference implementation
//! (`lzfse`, BSD licence, notice in `THIRD_PARTY_LICENSES`): a stream of blocks, each starting
//! with a magic number:
//!
//! - `bvx$` end of stream;
//! - `bvx-` uncompressed: `n_raw_bytes`, then the bytes;
//! - `bvxn` LZVN: `n_raw_bytes`, `n_payload_bytes`, then an LZVN stream
//!   ([`super::decmpfs::lzvn_decode_into`]);
//! - `bvx1`/`bvx2` LZFSE: a header with the frequency tables (`bvx2`: packed fields and
//!   variable-length coded frequencies), then the literal payload (four interleaved FSE
//!   states, read backwards) and the L/M/D payload (literal length, match length, distance;
//!   FSE-coded base value plus raw extra bits, read backwards).
//!
//! Back-references may reach into earlier blocks of the same stream. Every length, state and
//! distance from the data is checked; damaged input yields an error, never a panic, and the
//! output never grows beyond `max` bytes.

const MAGIC_END: u32 = 0x2478_7662; // bvx$
const MAGIC_RAW: u32 = 0x2d78_7662; // bvx-
const MAGIC_V1: u32 = 0x3178_7662; // bvx1
const MAGIC_V2: u32 = 0x3278_7662; // bvx2
const MAGIC_LZVN: u32 = 0x6e78_7662; // bvxn

const L_SYMBOLS: usize = 20;
const M_SYMBOLS: usize = 20;
const D_SYMBOLS: usize = 64;
const LITERAL_SYMBOLS: usize = 256;
const L_STATES: u32 = 64;
const M_STATES: u32 = 64;
const D_STATES: u32 = 256;
const LITERAL_STATES: u32 = 1024;
const MATCHES_PER_BLOCK: u32 = 10_000;
const LITERALS_PER_BLOCK: u32 = 4 * MATCHES_PER_BLOCK;
/// Size of the `bvx1` header as stored (C struct with padding).
const V1_HEADER: usize = 772;
/// Fixed part of the `bvx2` header before the packed frequency tables.
const V2_FIXED: usize = 32;

const L_EXTRA: [u8; L_SYMBOLS] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 5, 8];
const L_BASE: [i32; L_SYMBOLS] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 20, 28, 60,
];
const M_EXTRA: [u8; M_SYMBOLS] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 5, 8, 11];
const M_BASE: [i32; M_SYMBOLS] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 24, 56, 312,
];
const D_EXTRA: [u8; D_SYMBOLS] = [
    0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7,
    8, 8, 8, 8, 9, 9, 9, 9, 10, 10, 10, 10, 11, 11, 11, 11, 12, 12, 12, 12, 13, 13, 13, 13, 14, 14,
    14, 14, 15, 15, 15, 15,
];
const D_BASE: [i32; D_SYMBOLS] = [
    0, 1, 2, 3, 4, 6, 8, 10, 12, 16, 20, 24, 28, 36, 44, 52, 60, 76, 92, 108, 124, 156, 188, 220,
    252, 316, 380, 444, 508, 636, 764, 892, 1020, 1276, 1532, 1788, 2044, 2556, 3068, 3580, 4092,
    5116, 6140, 7164, 8188, 10236, 12284, 14332, 16380, 20476, 24572, 28668, 32764, 40956, 49148,
    57340, 65532, 81916, 98300, 114684, 131068, 163836, 196604, 229372,
];

type R<T> = std::result::Result<T, String>;

fn bad(m: &str) -> String {
    format!("LZFSE: {m}")
}

fn le32(d: &[u8], at: usize) -> R<u32> {
    d.get(at..at + 4)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| bad("truncated"))
}

fn le16(d: &[u8], at: usize) -> R<u16> {
    d.get(at..at + 2)
        .and_then(|b| b.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| bad("truncated"))
}

fn le64(d: &[u8], at: usize) -> R<u64> {
    d.get(at..at + 8)
        .and_then(|b| b.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| bad("truncated"))
}

fn mask(x: u64, n: u32) -> u64 {
    if n >= 64 { x } else { x & ((1u64 << n) - 1) }
}

/// Decodes an LZFSE stream; at most `max` output bytes (the size the file system states).
pub(crate) fn decode(src: &[u8], max: usize) -> R<Vec<u8>> {
    let mut out = Vec::with_capacity(max.min(1 << 20));
    let mut p = 0usize;
    while out.len() < max {
        let magic = le32(src, p)?;
        match magic {
            MAGIC_END => break,
            MAGIC_RAW => {
                let n = le32(src, p + 4)? as usize;
                p += 8;
                let data = src
                    .get(p..p.checked_add(n).ok_or_else(|| bad("length"))?)
                    .ok_or_else(|| bad("raw block truncated"))?;
                let room = max - out.len();
                out.extend_from_slice(&data[..n.min(room)]);
                p += n;
            }
            MAGIC_LZVN => {
                let raw = le32(src, p + 4)? as usize;
                let payload = le32(src, p + 8)? as usize;
                p += 12;
                let data = src
                    .get(p..p.checked_add(payload).ok_or_else(|| bad("length"))?)
                    .ok_or_else(|| bad("LZVN block truncated"))?;
                let limit = out.len().saturating_add(raw).min(max);
                super::decmpfs::lzvn_decode_into(data, &mut out, limit)?;
                p += payload;
            }
            MAGIC_V1 | MAGIC_V2 => {
                let (h, header_len) = if magic == MAGIC_V2 {
                    header_v2(src.get(p..).unwrap_or(&[]))?
                } else {
                    header_v1(src.get(p..).unwrap_or(&[]))?
                };
                h.check()?;
                let lit_start = p + header_len;
                let lmd_start = lit_start + h.n_literal_payload_bytes as usize;
                let end = lmd_start + h.n_lmd_payload_bytes as usize;
                if end > src.len() {
                    return Err(bad("compressed block truncated"));
                }
                let literals = decode_literals(src, lmd_start, &h)?;
                decode_lmd(&src[lmd_start..end], &h, &literals, &mut out, max)?;
                p = end;
            }
            _ => return Err(bad("unknown block")),
        }
    }
    out.truncate(max);
    Ok(out)
}

/// Header of a compressed block, in the form of `bvx1` (unpacked).
struct Header {
    n_literals: u32,
    n_matches: u32,
    n_literal_payload_bytes: u32,
    n_lmd_payload_bytes: u32,
    literal_bits: i32,
    literal_state: [u32; 4],
    lmd_bits: i32,
    l_state: u32,
    m_state: u32,
    d_state: u32,
    /// l, m, d, literal frequencies in this order.
    freq: Vec<u16>,
}

impl Header {
    fn check(&self) -> R<()> {
        let sum = |a: usize, b: usize| self.freq[a..b].iter().map(|&f| u32::from(f)).sum::<u32>();
        let (l, m, d) = (
            L_SYMBOLS,
            L_SYMBOLS + M_SYMBOLS,
            L_SYMBOLS + M_SYMBOLS + D_SYMBOLS,
        );
        let ok = self.n_literals <= LITERALS_PER_BLOCK
            && self.n_matches <= MATCHES_PER_BLOCK
            && self.literal_state.iter().all(|&s| s < LITERAL_STATES)
            && self.l_state < L_STATES
            && self.m_state < M_STATES
            && self.d_state < D_STATES
            && sum(0, l) <= L_STATES
            && sum(l, m) <= M_STATES
            && sum(m, d) <= D_STATES
            && sum(d, self.freq.len()) <= LITERAL_STATES;
        ok.then_some(()).ok_or_else(|| bad("invalid block header"))
    }
}

fn header_v1(h: &[u8]) -> R<(Header, usize)> {
    if h.len() < V1_HEADER {
        return Err(bad("header truncated"));
    }
    let freq = (0..L_SYMBOLS + M_SYMBOLS + D_SYMBOLS + LITERAL_SYMBOLS)
        .map(|i| le16(h, 50 + 2 * i))
        .collect::<R<Vec<u16>>>()?;
    Ok((
        Header {
            n_literals: le32(h, 12)?,
            n_matches: le32(h, 16)?,
            n_literal_payload_bytes: le32(h, 20)?,
            n_lmd_payload_bytes: le32(h, 24)?,
            literal_bits: le32(h, 28)? as i32,
            literal_state: [
                u32::from(le16(h, 32)?),
                u32::from(le16(h, 34)?),
                u32::from(le16(h, 36)?),
                u32::from(le16(h, 38)?),
            ],
            lmd_bits: le32(h, 40)? as i32,
            l_state: u32::from(le16(h, 44)?),
            m_state: u32::from(le16(h, 46)?),
            d_state: u32::from(le16(h, 48)?),
            freq,
        },
        V1_HEADER,
    ))
}

/// Value and bit count of one variable-length frequency (`bvx2` header).
fn freq_value(bits: u32) -> (u16, u32) {
    const NBITS: [u8; 32] = [
        2, 3, 2, 5, 2, 3, 2, 8, 2, 3, 2, 5, 2, 3, 2, 14, 2, 3, 2, 5, 2, 3, 2, 8, 2, 3, 2, 5, 2, 3,
        2, 14,
    ];
    const VALUE: [u8; 32] = [
        0, 2, 1, 4, 0, 3, 1, 0, 0, 2, 1, 5, 0, 3, 1, 0, 0, 2, 1, 6, 0, 3, 1, 0, 0, 2, 1, 7, 0, 3,
        1, 0,
    ];
    let b = (bits & 31) as usize;
    let n = u32::from(NBITS[b]);
    match n {
        8 => (8 + ((bits >> 4) & 0xf) as u16, n),
        14 => (24 + ((bits >> 4) & 0x3ff) as u16, n),
        _ => (u16::from(VALUE[b]), n),
    }
}

fn header_v2(h: &[u8]) -> R<(Header, usize)> {
    let v0 = le64(h, 8)?;
    let v1 = le64(h, 16)?;
    let v2 = le64(h, 24)?;
    let field = |v: u64, off: u32, n: u32| mask(v >> off, n) as u32;
    let size = field(v2, 0, 32) as usize;
    if size < V2_FIXED || size > h.len() {
        return Err(bad("header truncated"));
    }
    let total = L_SYMBOLS + M_SYMBOLS + D_SYMBOLS + LITERAL_SYMBOLS;
    let mut freq = vec![0u16; total];
    let packed = &h[V2_FIXED..size];
    if !packed.is_empty() {
        let (mut accum, mut nbits, mut at) = (0u32, 0u32, 0usize);
        for f in freq.iter_mut() {
            while at < packed.len() && nbits + 8 <= 32 {
                accum |= u32::from(packed[at]) << nbits;
                nbits += 8;
                at += 1;
            }
            let (v, n) = freq_value(accum);
            if n > nbits {
                return Err(bad("frequency table truncated"));
            }
            *f = v;
            accum >>= n;
            nbits -= n;
        }
        if nbits >= 8 || at != packed.len() {
            return Err(bad("frequency table length"));
        }
    }
    Ok((
        Header {
            n_literals: field(v0, 0, 20),
            n_literal_payload_bytes: field(v0, 20, 20),
            n_matches: field(v0, 40, 20),
            literal_bits: field(v0, 60, 3) as i32 - 7,
            literal_state: [
                field(v1, 0, 10),
                field(v1, 10, 10),
                field(v1, 20, 10),
                field(v1, 30, 10),
            ],
            n_lmd_payload_bytes: field(v1, 40, 20),
            lmd_bits: field(v1, 60, 3) as i32 - 7,
            l_state: field(v2, 32, 10),
            m_state: field(v2, 42, 10),
            d_state: field(v2, 52, 10),
            freq,
        },
        size,
    ))
}

/// Bit stream read backwards from the end of a payload (the FSE input stream of the reference).
struct BitIn<'a> {
    data: &'a [u8],
    /// Lowest position the stream may read.
    start: usize,
    pos: usize,
    accum: u64,
    nbits: u32,
}

impl<'a> BitIn<'a> {
    /// `bits` is the (non-positive) number of padding bits of the last byte, `end` the position
    /// after the payload.
    fn new(data: &'a [u8], start: usize, end: usize, bits: i32) -> R<BitIn<'a>> {
        if !(-7..=0).contains(&bits) {
            return Err(bad("bit count"));
        }
        let (take, nbits) = if bits != 0 {
            (8usize, (64 + bits) as u32)
        } else {
            (7usize, 56u32)
        };
        if end < start + take || end > data.len() {
            return Err(bad("payload too short"));
        }
        let pos = end - take;
        let mut b = [0u8; 8];
        b[..take].copy_from_slice(&data[pos..end]);
        let accum = u64::from_le_bytes(b);
        if nbits < 64 && accum >> nbits != 0 {
            return Err(bad("stream start"));
        }
        Ok(BitIn {
            data,
            start,
            pos,
            accum,
            nbits,
        })
    }

    /// Refills to 56–63 bits.
    fn flush(&mut self) -> R<()> {
        let add = (63 - self.nbits) & !7;
        let bytes = (add / 8) as usize;
        if self.pos < self.start + bytes {
            return Err(bad("payload exhausted"));
        }
        self.pos -= bytes;
        let mut b = [0u8; 8];
        b[..bytes].copy_from_slice(&self.data[self.pos..self.pos + bytes]);
        let incoming = u64::from_le_bytes(b);
        self.accum = if add == 0 {
            self.accum
        } else {
            (self.accum << add) | incoming
        };
        self.nbits += add;
        Ok(())
    }

    fn pull(&mut self, n: u32) -> R<u64> {
        if n > self.nbits {
            return Err(bad("bit stream underflow"));
        }
        self.nbits -= n;
        let r = if self.nbits >= 64 {
            0
        } else {
            self.accum >> self.nbits
        };
        self.accum = mask(self.accum, self.nbits);
        Ok(r)
    }
}

/// Decoder entry of a symbol table (literals).
#[derive(Clone, Copy, Default)]
struct SymEntry {
    k: u32,
    symbol: u8,
    delta: i32,
}

/// Decoder entry of a value table (L, M, D).
#[derive(Clone, Copy, Default)]
struct ValEntry {
    total_bits: u32,
    value_bits: u32,
    delta: i32,
    vbase: i32,
}

/// Distribution of the states over the symbols (the same for both table kinds): per state the
/// symbol, the number of state bits and the delta.
fn spread(nstates: u32, freq: &[u16], mut put: impl FnMut(usize, u32, i32)) {
    let n_clz = nstates.leading_zeros();
    for (sym, &f) in freq.iter().enumerate() {
        let f = u32::from(f);
        if f == 0 {
            continue;
        }
        let k = f.leading_zeros() - n_clz;
        let j0 = ((2 * nstates) >> k) as i64 - i64::from(f);
        for j in 0..i64::from(f) {
            if j < j0 {
                put(
                    sym,
                    k,
                    (((i64::from(f) + j) << k) - i64::from(nstates)) as i32,
                );
            } else {
                put(sym, k - 1, ((j - j0) << (k - 1)) as i32);
            }
        }
    }
}

fn sym_table(nstates: u32, freq: &[u16]) -> Vec<SymEntry> {
    let mut t = Vec::with_capacity(nstates as usize);
    spread(nstates, freq, |sym, k, delta| {
        t.push(SymEntry {
            k,
            symbol: sym as u8,
            delta,
        })
    });
    t
}

fn val_table(nstates: u32, freq: &[u16], extra: &[u8], base: &[i32]) -> Vec<ValEntry> {
    let mut t = Vec::with_capacity(nstates as usize);
    spread(nstates, freq, |sym, k, delta| {
        t.push(ValEntry {
            total_bits: k + u32::from(extra[sym]),
            value_bits: u32::from(extra[sym]),
            delta,
            vbase: base[sym],
        })
    });
    t
}

fn next_state(delta: i32, bits: u64) -> R<u32> {
    u32::try_from(i64::from(delta) + bits as i64).map_err(|_| bad("state"))
}

fn decode_literals(src: &[u8], lit_end: usize, h: &Header) -> R<Vec<u8>> {
    let off = L_SYMBOLS + M_SYMBOLS + D_SYMBOLS;
    let table = sym_table(LITERAL_STATES, &h.freq[off..]);
    // The reference's lower bound for this stream is the start of the whole input.
    let mut bits = BitIn::new(src, 0, lit_end, h.literal_bits)?;
    let mut state = h.literal_state;
    let n = h.n_literals as usize;
    let mut out = vec![0u8; n.div_ceil(4) * 4];
    for group in out.as_chunks_mut::<4>().0 {
        bits.flush()?;
        for (slot, st) in group.iter_mut().zip(state.iter_mut()) {
            let e = *table
                .get(*st as usize)
                .ok_or_else(|| bad("literal state"))?;
            *st = next_state(e.delta, bits.pull(e.k)?)?;
            *slot = e.symbol;
        }
    }
    out.truncate(n);
    Ok(out)
}

fn value(state: &mut u32, table: &[ValEntry], bits: &mut BitIn<'_>) -> R<i32> {
    let e = *table.get(*state as usize).ok_or_else(|| bad("state"))?;
    let v = bits.pull(e.total_bits)?;
    *state = next_state(e.delta, v >> e.value_bits)?;
    Ok(e.vbase + mask(v, e.value_bits) as i32)
}

fn decode_lmd(payload: &[u8], h: &Header, literals: &[u8], out: &mut Vec<u8>, max: usize) -> R<()> {
    let (l, m) = (L_SYMBOLS, L_SYMBOLS + M_SYMBOLS);
    let lt = val_table(L_STATES, &h.freq[..l], &L_EXTRA, &L_BASE);
    let mt = val_table(M_STATES, &h.freq[l..m], &M_EXTRA, &M_BASE);
    let dt = val_table(D_STATES, &h.freq[m..m + D_SYMBOLS], &D_EXTRA, &D_BASE);
    let mut bits = BitIn::new(payload, 0, payload.len(), h.lmd_bits)?;
    let (mut ls, mut ms, mut ds) = (h.l_state, h.m_state, h.d_state);
    let mut lit = 0usize;
    let mut d: i64 = -1;
    for _ in 0..h.n_matches {
        bits.flush()?;
        let lv = value(&mut ls, &lt, &mut bits)? as usize;
        bits.flush()?;
        let mv = value(&mut ms, &mt, &mut bits)? as usize;
        bits.flush()?;
        let nd = value(&mut ds, &dt, &mut bits)?;
        if nd != 0 {
            d = i64::from(nd);
        }
        let lits = literals
            .get(lit..lit + lv)
            .ok_or_else(|| bad("literals exhausted"))?;
        lit += lv;
        if d < 0 || d as usize > out.len() + lv {
            return Err(bad("distance out of range"));
        }
        let room = max - out.len();
        out.extend_from_slice(&lits[..lv.min(room)]);
        if out.len() >= max {
            return Ok(());
        }
        let dist = d as usize;
        if mv > 0 && dist == 0 {
            return Err(bad("distance 0"));
        }
        let mv = mv.min(max - out.len());
        let start = out.len() - dist;
        if dist >= mv {
            out.extend_from_within(start..start + mv);
        } else {
            for i in 0..mv {
                let b = out[start + i];
                out.push(b);
            }
        }
        if out.len() >= max {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Reference streams produced by Apple's `lzfse` tool (BSD licence) from the inputs
    // generated by `sample`; see `tests/data/lzfse/README.md`.
    pub(crate) fn sample(n: usize, seed: u32) -> Vec<u8> {
        // Text-like data with repetitions, so that the encoder produces LZFSE blocks with
        // literals, matches and overlapping matches.
        let words = [
            "message",
            "chat",
            "photo",
            "location",
            "contact",
            "2024-09-05",
            "AAAA",
            "x",
        ];
        let mut out = Vec::with_capacity(n);
        let mut s = seed;
        while out.len() < n {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let w = words[(s >> 16) as usize % words.len()];
            out.extend_from_slice(w.as_bytes());
            out.push(if s & 0x100 != 0 { b' ' } else { (s >> 8) as u8 });
        }
        out.truncate(n);
        out
    }

    pub(crate) fn reference(name: &str) -> Vec<u8> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/lzfse")
            .join(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    #[test]
    fn decodes_reference_streams() {
        for (name, n, seed) in [
            ("small.lzfse", 3_000usize, 1u32),
            ("block.lzfse", 65_536, 2),
            ("multi.lzfse", 400_000, 3),
        ] {
            let want = sample(n, seed);
            let got = decode(&reference(name), n).expect(name);
            assert_eq!(got.len(), want.len(), "{name}");
            assert!(got == want, "{name}: content differs");
        }
    }

    #[test]
    fn tiny_input_is_stored_as_lzvn_or_raw() {
        let want = sample(40, 9);
        assert_eq!(decode(&reference("tiny.lzfse"), 40).expect("tiny"), want);
    }

    #[test]
    fn output_is_capped_at_max() {
        let got = decode(&reference("multi.lzfse"), 1000).expect("capped");
        assert_eq!(got, sample(400_000, 3)[..1000]);
    }

    #[test]
    fn damaged_streams_fail_without_panic() {
        let good = reference("multi.lzfse");
        assert!(decode(b"bvx2", 10).is_err());
        assert!(decode(b"garbage!", 10).is_err());
        for cut in [5, 33, 100, good.len() / 2, good.len() - 5] {
            let _ = decode(&good[..cut], 400_000);
        }
        let mut s = 0x1234_5678u32;
        for _ in 0..300 {
            let mut d = good.clone();
            for _ in 0..4 {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let i = (s as usize >> 4) % d.len();
                d[i] ^= (s >> 24) as u8 | 1;
            }
            let _ = decode(&d, 400_000);
        }
    }
}
