//! Microsoft compression formats, decompression only, following the open specifications:
//!
//! * **XPRESS Huffman** ("LZ77+Huffman", [MS-XCA] 2.1/2.2): 256 bytes of code lengths (512 symbols
//!   of 4 bits each), then a bit stream of 16-bit words (little endian, most significant bit
//!   first) with the bytes of long match lengths interleaved. One table covers 64 KiB of output.
//! * **Plain LZ77** ("LZXPRESS", [MS-XCA] 2.3/2.4): 32-bit flag words, matches as a 16-bit word
//!   (13 bits offset, 3 bits length) with shared nibbles for longer matches.
//! * **LZX** in the WIM/WOF variant (window 32 KiB, blocks verbatim/aligned/uncompressed,
//!   E8 translation with file size 12 000 000, each chunk on its own).
//!
//! All decoders check lengths and offsets against input and output and return an error on
//! broken input instead of panicking.

use std::io;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Bits for the direct lookup table; longer codes go through the canonical path.
const FAST_BITS: u32 = 10;

/// Canonical Huffman decoder for codes up to 16 bits (MSB first).
struct Huffman {
    /// Index = the next [`FAST_BITS`] bits; value = (symbol, length), length 0 = long code.
    fast: Vec<(u16, u8)>,
    /// Per length: first code, number of codes, index into `sorted`.
    first: [u32; 17],
    count: [u32; 17],
    offset: [u32; 17],
    sorted: Vec<u16>,
    max: u32,
}

impl Huffman {
    fn new(lens: &[u8]) -> io::Result<Huffman> {
        let mut count = [0u32; 17];
        for &l in lens {
            if l > 16 {
                return Err(bad("Huffman code length > 16"));
            }
            count[l as usize] += 1;
        }
        count[0] = 0;
        // Kraft inequality: over-subscribed codes are invalid, incomplete ones are allowed.
        let mut left: i64 = 1;
        for c in &count[1..] {
            left = left * 2 - i64::from(*c);
            if left < 0 {
                return Err(bad("Huffman code over-subscribed"));
            }
        }
        let mut first = [0u32; 17];
        let mut offset = [0u32; 17];
        let mut code = 0u32;
        let mut idx = 0u32;
        for l in 1..=16 {
            code = (code + count[l - 1]) << 1;
            first[l] = code;
            offset[l] = idx;
            idx += count[l];
        }
        let mut sorted = vec![0u16; idx as usize];
        let mut next = offset;
        for (sym, &l) in lens.iter().enumerate() {
            if l > 0 {
                sorted[next[l as usize] as usize] = sym as u16;
                next[l as usize] += 1;
            }
        }
        let mut fast = vec![(0u16, 0u8); 1 << FAST_BITS];
        for l in 1..=FAST_BITS as usize {
            for i in 0..count[l] {
                let c = first[l] + i;
                let sym = sorted[(offset[l] + i) as usize];
                let shift = FAST_BITS as usize - l;
                let start = (c as usize) << shift;
                for e in &mut fast[start..start + (1 << shift)] {
                    *e = (sym, l as u8);
                }
            }
        }
        let max = (1..=16).rev().find(|&l| count[l] > 0).unwrap_or(0) as u32;
        Ok(Huffman {
            fast,
            first,
            count,
            offset,
            sorted,
            max,
        })
    }

    /// Decodes from the next 16 bits (MSB first); returns symbol and code length.
    fn decode(&self, peek16: u32) -> io::Result<(u16, u32)> {
        let (sym, len) = self.fast[(peek16 >> (16 - FAST_BITS)) as usize];
        if len > 0 {
            return Ok((sym, u32::from(len)));
        }
        for l in FAST_BITS + 1..=self.max {
            let code = peek16 >> (16 - l);
            let f = self.first[l as usize];
            if code >= f && code - f < self.count[l as usize] {
                let i = self.offset[l as usize] + code - f;
                return Ok((self.sorted[i as usize], l));
            }
        }
        Err(bad("invalid Huffman code"))
    }
}

/// 32-bit little-endian length at `p` (as `usize`), `None` past the end.
fn read32(input: &[u8], p: usize) -> Option<usize> {
    let b = input.get(p..p.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])).ok()
}

fn copy_match(out: &mut Vec<u8>, offset: usize, len: usize) -> io::Result<()> {
    if offset == 0 || offset > out.len() {
        return Err(bad("match offset outside the output"));
    }
    let start = out.len() - offset;
    if offset >= len {
        out.extend_from_within(start..start + len);
    } else {
        for i in 0..len {
            let b = out[start + i];
            out.push(b);
        }
    }
    Ok(())
}

/// XPRESS Huffman: decompresses exactly `out_len` bytes (WOF chunks: one block; prefetch "MAM":
/// several blocks of 64 KiB).
pub fn xpress_huffman(input: &[u8], out_len: usize) -> io::Result<Vec<u8>> {
    if out_len > 256 << 20 {
        return Err(bad("XPRESS: output too large"));
    }
    let rd16 = |p: usize| -> u32 {
        u32::from(input.get(p).copied().unwrap_or(0))
            | u32::from(input.get(p + 1).copied().unwrap_or(0)) << 8
    };
    let mut out = Vec::with_capacity(out_len.min(1 << 20));
    let mut pos = 0usize;
    // One block with its own table per 64 KiB of output; the next table starts at the
    // read position after the block ([MS-XCA] 2.2.4).
    while out.len() < out_len {
        let table = input
            .get(pos..pos + 256)
            .ok_or_else(|| bad("XPRESS: Huffman table missing"))?;
        let mut lens = [0u8; 512];
        for (i, b) in table.iter().enumerate() {
            lens[2 * i] = b & 0x0F;
            lens[2 * i + 1] = b >> 4;
        }
        let tree = Huffman::new(&lens)?;
        pos += 256;
        let block_end = (out.len() + (1 << 16)).min(out_len);
        let mut next: u32 = (rd16(pos) << 16) | rd16(pos + 2);
        pos += 4;
        let mut extra: i32 = 16;
        while out.len() < block_end {
            if pos > input.len() + 4 {
                return Err(bad("XPRESS: input too short"));
            }
            let (sym, len) = tree.decode(next >> 16)?;
            next <<= len;
            extra -= len as i32;
            if extra < 0 {
                next |= rd16(pos) << (-extra) as u32;
                extra += 16;
                pos += 2;
            }
            if sym < 256 {
                out.push(sym as u8);
                continue;
            }
            let sym = u32::from(sym) - 256;
            let bits = sym >> 4;
            let mut mlen = (sym & 15) as usize;
            if mlen == 15 {
                mlen = usize::from(
                    *input
                        .get(pos)
                        .ok_or_else(|| bad("XPRESS: length missing"))?,
                );
                pos += 1;
                if mlen == 255 {
                    if pos + 2 > input.len() {
                        return Err(bad("XPRESS: length missing"));
                    }
                    mlen = rd16(pos) as usize;
                    pos += 2;
                    // 0 announces a 32-bit length ([MS-XCA] 2.2.4).
                    if mlen == 0 {
                        mlen = read32(input, pos).ok_or_else(|| bad("XPRESS: length missing"))?;
                        pos += 4;
                    }
                    if mlen < 15 {
                        return Err(bad("XPRESS: invalid length"));
                    }
                    mlen -= 15;
                }
                mlen += 15;
            }
            mlen += 3;
            let off = if bits == 0 { 0 } else { next >> (32 - bits) } as usize + (1usize << bits);
            if bits > 0 {
                next <<= bits;
            }
            extra -= bits as i32;
            if extra < 0 {
                next |= rd16(pos) << (-extra) as u32;
                extra += 16;
                pos += 2;
            }
            // A match may extend past the end of the block; the next block starts after it.
            let mlen = mlen.min(out_len - out.len());
            copy_match(&mut out, off, mlen)?;
        }
    }
    Ok(out)
}

/// Plain LZ77 (LZXPRESS): decompresses at most `out_len` bytes.
pub fn xpress_plain(input: &[u8], out_len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(out_len.min(1 << 20));
    let mut pos = 0usize;
    let mut flags: u32 = 0;
    let mut flag_count = 0u32;
    let mut half: Option<usize> = None;
    let get = |p: usize| {
        input
            .get(p)
            .copied()
            .ok_or_else(|| bad("LZXPRESS: input too short"))
    };
    while out.len() < out_len && pos < input.len() {
        if flag_count == 0 {
            let b = input
                .get(pos..pos + 4)
                .ok_or_else(|| bad("LZXPRESS: flags missing"))?;
            flags = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            pos += 4;
            flag_count = 32;
        }
        flag_count -= 1;
        if flags & (1 << flag_count) == 0 {
            if pos >= input.len() {
                break;
            }
            out.push(get(pos)?);
            pos += 1;
            continue;
        }
        if pos + 2 > input.len() {
            break;
        }
        let m = usize::from(u16::from_le_bytes([get(pos)?, get(pos + 1)?]));
        pos += 2;
        let off = (m >> 3) + 1;
        let mut len = m & 7;
        if len == 7 {
            len = match half.take() {
                Some(p) => usize::from(get(p)? >> 4),
                None => {
                    half = Some(pos);
                    let v = usize::from(get(pos)? & 0x0F);
                    pos += 1;
                    v
                }
            };
            if len == 15 {
                len = usize::from(get(pos)?);
                pos += 1;
                if len == 255 {
                    len = usize::from(u16::from_le_bytes([get(pos)?, get(pos + 1)?]));
                    pos += 2;
                    // 0 announces a 32-bit length ([MS-XCA] 2.4.4).
                    if len == 0 {
                        len = read32(input, pos).ok_or_else(|| bad("LZXPRESS: input too short"))?;
                        pos += 4;
                    }
                    if len < 22 {
                        return Err(bad("LZXPRESS: invalid length"));
                    }
                    len -= 22;
                }
                len += 15;
            }
            len += 7;
        }
        len += 3;
        let len = len.min(out_len - out.len());
        copy_match(&mut out, off, len)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// LZX (WIM/WOF)

const LZX_NUM_CHARS: usize = 256;
const LZX_OFFSET_SLOTS: usize = 30; // window 32 KiB
const LZX_MAIN_SYMS: usize = LZX_NUM_CHARS + LZX_OFFSET_SLOTS * 8;
const LZX_LEN_SYMS: usize = 249;
const LZX_PRE_SYMS: usize = 20;
const LZX_ALIGNED_SYMS: usize = 8;
const LZX_E8_FILESIZE: i64 = 12_000_000;

const fn lzx_extra_bits() -> [u32; LZX_OFFSET_SLOTS] {
    let mut e = [0u32; LZX_OFFSET_SLOTS];
    let mut i = 4;
    while i < LZX_OFFSET_SLOTS {
        e[i] = (i as u32 - 2) / 2;
        i += 1;
    }
    e
}
const LZX_EXTRA: [u32; LZX_OFFSET_SLOTS] = lzx_extra_bits();
const fn lzx_bases() -> [u32; LZX_OFFSET_SLOTS] {
    let mut b = [0u32; LZX_OFFSET_SLOTS];
    let mut i = 1;
    while i < LZX_OFFSET_SLOTS {
        b[i] = b[i - 1] + (1 << LZX_EXTRA[i - 1]);
        i += 1;
    }
    b
}
const LZX_BASE: [u32; LZX_OFFSET_SLOTS] = lzx_bases();

/// Bit reader for LZX: 16-bit words little endian, MSB first; past the end it reads zeros.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits {
            data,
            pos: 0,
            buf: 0,
            n: 0,
        }
    }

    fn fill(&mut self) {
        while self.n <= 48 {
            let lo = u64::from(self.data.get(self.pos).copied().unwrap_or(0));
            let hi = u64::from(self.data.get(self.pos + 1).copied().unwrap_or(0));
            self.buf |= (lo | hi << 8) << (48 - self.n);
            self.n += 16;
            self.pos += 2;
        }
    }

    fn peek16(&mut self) -> u32 {
        self.fill();
        (self.buf >> 48) as u32
    }

    fn skip(&mut self, k: u32) {
        self.buf <<= k;
        self.n -= k;
    }

    fn read(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        self.fill();
        let v = (self.buf >> (64 - k)) as u32;
        self.skip(k);
        v
    }

    fn sym(&mut self, h: &Huffman) -> io::Result<u16> {
        let p = self.peek16();
        let (s, l) = h.decode(p)?;
        self.skip(l);
        Ok(s)
    }

    fn overrun(&self) -> bool {
        // Consumed more than the padding words pre-read past the end.
        self.pos.saturating_sub(self.n as usize / 16 * 2) > self.data.len() + 4
    }

    /// Alignment before an uncompressed block: byte position after the partially consumed word,
    /// or, if none was partially consumed, after the next one (as usual in WIM/WOF).
    fn align(&mut self) -> usize {
        let p = self.pos - 2 * (self.n as usize).div_ceil(16) + 2;
        self.buf = 0;
        self.n = 0;
        p
    }

    fn reset(&mut self, pos: usize) {
        self.pos = pos;
        self.buf = 0;
        self.n = 0;
    }
}

/// Reads code lengths via the pre-tree (delta coding against the lengths of the previous block).
fn lzx_lens(b: &mut Bits, lens: &mut [u8]) -> io::Result<()> {
    let mut pre = [0u8; LZX_PRE_SYMS];
    for p in &mut pre {
        *p = b.read(4) as u8;
    }
    let tree = Huffman::new(&pre)?;
    let mut i = 0;
    while i < lens.len() {
        let s = b.sym(&tree)?;
        match s {
            0..=16 => {
                lens[i] = ((i32::from(lens[i]) - i32::from(s) + 17) % 17) as u8;
                i += 1;
            }
            17 | 18 => {
                let run = if s == 17 {
                    4 + b.read(4)
                } else {
                    20 + b.read(5)
                } as usize;
                let end = (i + run).min(lens.len());
                lens[i..end].fill(0);
                i = end;
            }
            _ => {
                let run = 4 + b.read(1) as usize;
                let s2 = b.sym(&tree)?;
                if s2 > 16 {
                    return Err(bad("LZX: invalid pre-tree symbol"));
                }
                let v = ((i32::from(lens[i]) - i32::from(s2) + 17) % 17) as u8;
                let end = (i + run).min(lens.len());
                lens[i..end].fill(v);
                i = end;
            }
        }
    }
    Ok(())
}

/// LZX (WIM/WOF, window 32 KiB): decompresses exactly `out_len` bytes (at most 32 KiB).
pub fn lzx(input: &[u8], out_len: usize) -> io::Result<Vec<u8>> {
    if out_len > 1 << 15 {
        return Err(bad("LZX: chunk larger than the window"));
    }
    let mut out = Vec::with_capacity(out_len.min(1 << 20));
    let mut b = Bits::new(input);
    let mut main_lens = [0u8; LZX_MAIN_SYMS];
    let mut len_lens = [0u8; LZX_LEN_SYMS];
    let mut r = [1u32; 3];
    while out.len() < out_len {
        let ty = b.read(3);
        let size = if b.read(1) == 1 {
            32768
        } else {
            b.read(16) as usize
        };
        if size == 0 {
            return Err(bad("LZX: empty block"));
        }
        let end = (out.len() + size).min(out_len);
        match ty {
            1 | 2 => {
                let mut aligned = None;
                if ty == 2 {
                    let mut al = [0u8; LZX_ALIGNED_SYMS];
                    for a in &mut al {
                        *a = b.read(3) as u8;
                    }
                    aligned = Some(Huffman::new(&al)?);
                }
                lzx_lens(&mut b, &mut main_lens[..LZX_NUM_CHARS])?;
                lzx_lens(&mut b, &mut main_lens[LZX_NUM_CHARS..])?;
                lzx_lens(&mut b, &mut len_lens)?;
                let main = Huffman::new(&main_lens)?;
                let lent = Huffman::new(&len_lens)?;
                while out.len() < end {
                    if b.overrun() {
                        return Err(bad("LZX: input too short"));
                    }
                    let s = usize::from(b.sym(&main)?);
                    if s < LZX_NUM_CHARS {
                        out.push(s as u8);
                        continue;
                    }
                    let s = s - LZX_NUM_CHARS;
                    let slot = s >> 3;
                    let mut len = (s & 7) + 2;
                    if s & 7 == 7 {
                        len += usize::from(b.sym(&lent)?);
                    }
                    let off = match slot {
                        0 => r[0],
                        1 => {
                            r.swap(0, 1);
                            r[0]
                        }
                        2 => {
                            r.swap(0, 2);
                            r[0]
                        }
                        _ => {
                            let extra = LZX_EXTRA[slot];
                            let mut o = LZX_BASE[slot];
                            match &aligned {
                                Some(al) if extra >= 3 => {
                                    o += b.read(extra - 3) << 3;
                                    o += u32::from(b.sym(al)?);
                                }
                                _ => o += b.read(extra),
                            }
                            let o = o - 2;
                            r[2] = r[1];
                            r[1] = r[0];
                            r[0] = o;
                            o
                        }
                    };
                    if len > end - out.len() {
                        return Err(bad("LZX: match past the end of the block"));
                    }
                    copy_match(&mut out, off as usize, len)?;
                }
            }
            3 => {
                let mut p = b.align();
                let rr = input
                    .get(p..p + 12)
                    .ok_or_else(|| bad("LZX: uncompressed block without header"))?;
                for (i, v) in r.iter_mut().enumerate() {
                    *v = u32::from_le_bytes([
                        rr[4 * i],
                        rr[4 * i + 1],
                        rr[4 * i + 2],
                        rr[4 * i + 3],
                    ]);
                }
                p += 12;
                let n = end - out.len();
                let raw = input
                    .get(p..p + n)
                    .ok_or_else(|| bad("LZX: uncompressed block truncated"))?;
                out.extend_from_slice(raw);
                p += n;
                if size % 2 == 1 {
                    p += 1;
                }
                b.reset(p);
            }
            _ => return Err(bad("LZX: invalid block type")),
        }
    }
    lzx_e8(&mut out);
    Ok(out)
}

/// Reverts the E8 preprocessing (relative → absolute CALL targets).
fn lzx_e8(data: &mut [u8]) {
    if data.len() <= 10 {
        return;
    }
    let tail = data.len() - 10;
    let mut i = 0;
    while i < tail {
        if data[i] != 0xE8 {
            i += 1;
            continue;
        }
        let abs = i64::from(i32::from_le_bytes([
            data[i + 1],
            data[i + 2],
            data[i + 3],
            data[i + 4],
        ]));
        let pos = i as i64;
        let rel = if abs >= 0 {
            (abs < LZX_E8_FILESIZE).then_some(abs - pos)
        } else {
            (abs >= -pos).then_some(abs + LZX_E8_FILESIZE)
        };
        if let Some(rel) = rel {
            data[i + 1..i + 5].copy_from_slice(&(rel as i32).to_le_bytes());
        }
        i += 5;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Example from [MS-XCA] 3.2: "abcdefghijklmnopqrstuvwxyz" plain-compressed.
    #[test]
    fn plain_lz77_spec_example() {
        let mut c = vec![0x3f, 0x00, 0x00, 0x00];
        c.extend_from_slice(b"abcdefghijklmnopqrstuvwxyz");
        assert_eq!(xpress_plain(&c, 26).unwrap(), b"abcdefghijklmnopqrstuvwxyz");
        // "abc" × 100 ([MS-XCA] 3.2)
        let c = [
            0xff, 0xff, 0xff, 0x1f, 0x61, 0x62, 0x63, 0x17, 0x00, 0x0f, 0xff, 0x26, 0x01,
        ];
        let want: Vec<u8> = b"abc".repeat(100);
        assert_eq!(xpress_plain(&c, 300).unwrap(), want);
    }

    /// A 16-bit length of 0 announces a 32-bit length ([MS-XCA] 2.4.4).
    #[test]
    fn plain_lz77_32bit_length() {
        // Flags: literal 'a', then one match (bit 30 set, MSB first), rest literals.
        let mut c = 0x4000_0000u32.to_le_bytes().to_vec();
        c.push(b'a');
        // Match: offset 1 (0 << 3), length field 7 → nibble 15 → byte 255 → u16 0 → u32.
        c.extend_from_slice(&7u16.to_le_bytes());
        c.push(0x0F);
        c.push(255);
        c.extend_from_slice(&0u16.to_le_bytes());
        let total = 70_000u32;
        // len = v - 22 + 15 + 7 + 3 = v + 3
        c.extend_from_slice(&(total - 1 - 3).to_le_bytes());
        let out = xpress_plain(&c, total as usize).unwrap();
        assert_eq!(out, vec![b'a'; total as usize]);
    }

    #[test]
    fn huffman_roundtrip_literals() {
        // Two symbols of length 1: 'A' = 0, 'B' = 1; bits 0101… → ABAB…
        let mut t = vec![0u8; 256];
        t[usize::from(b'A') / 2] |= 1 << (4 * (usize::from(b'A') % 2));
        t[usize::from(b'B') / 2] |= 1 << (4 * (usize::from(b'B') % 2));
        // Bit stream: 16-bit words LE, MSB first: 0b0101_0101_0101_0101 = 0x5555
        t.extend_from_slice(&[0x55, 0x55, 0x55, 0x55, 0, 0, 0, 0]);
        let out = xpress_huffman(&t, 32).unwrap();
        assert_eq!(out, b"AB".repeat(16));
    }

    #[test]
    fn lzx_uncompressed_block() {
        // Block header: type 3 (011), default-size bit 0, size 5 (16 bits) = 20 bits, then
        // alignment; R0..R2, 5 bytes of data, 1 padding byte.
        // Bits: 011 0 0000000000000101 → first word 0110_0000_0000_0000, second 0101_…
        let w1: u16 = 0b0110_0000_0000_0000;
        let w2: u16 = 0b0101_0000_0000_0000;
        let mut c = Vec::new();
        c.extend_from_slice(&w1.to_le_bytes());
        c.extend_from_slice(&w2.to_le_bytes());
        for _ in 0..3 {
            c.extend_from_slice(&1u32.to_le_bytes());
        }
        c.extend_from_slice(b"hallo\0");
        assert_eq!(lzx(&c, 5).unwrap(), b"hallo");
    }

    #[test]
    fn e8_translation_undone() {
        let mut d = vec![0u8; 32];
        d[4] = 0xE8;
        d[5..9].copy_from_slice(&104i32.to_le_bytes()); // absolute 104 → relative 100
        lzx_e8(&mut d);
        assert_eq!(i32::from_le_bytes([d[5], d[6], d[7], d[8]]), 100);
    }

    #[test]
    fn garbage_does_not_panic() {
        let junk: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let _ = xpress_huffman(&junk, 4096);
        let _ = lzx(&junk, 32768);
        let _ = xpress_plain(&junk, 4096);
    }
}
