//! LZO1X decompression (btrfs, SquashFS, JFFS2-like formats), decoder only, without `unsafe`.
//!
//! Format knowledge from the public description of the LZO1X bit stream (Linux
//! `Documentation/staging/lzo.rst`); no code copied. Verified byte-exact against output of liblzo2
//! (`lzo1x_1`, `lzo1x_999` via python3-lzo) (2026-11-10). Every index is checked: broken
//! input yields `None`, never a panic, and the output never grows beyond `max_out`.

/// Decompresses an LZO1X block. `max_out` limits the output (e.g. block size).
/// `None` on a broken stream or if the output would exceed `max_out`.
pub(crate) fn decompress(input: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let mut d = Dec {
        inp: input,
        ip: 0,
        out: Vec::with_capacity(max_out.min(1 << 20)),
        max_out,
    };
    d.run()?;
    Some(d.out)
}

struct Dec<'a> {
    inp: &'a [u8],
    ip: usize,
    out: Vec<u8>,
    max_out: usize,
}

impl Dec<'_> {
    fn byte(&mut self) -> Option<usize> {
        let b = *self.inp.get(self.ip)?;
        self.ip += 1;
        Some(usize::from(b))
    }

    fn le16(&mut self) -> Option<usize> {
        let lo = self.byte()?;
        let hi = self.byte()?;
        Some(lo | (hi << 8))
    }

    /// Length extension: zero bytes count 255 each, then `base` + next byte.
    fn ext_len(&mut self, base: usize) -> Option<usize> {
        let mut zeros = 0usize;
        while *self.inp.get(self.ip)? == 0 {
            self.ip += 1;
            zeros = zeros.checked_add(1)?;
            // More than the maximum output cannot be a valid length.
            if zeros.checked_mul(255)? > self.max_out {
                return None;
            }
        }
        let b = self.byte()?;
        zeros.checked_mul(255)?.checked_add(base)?.checked_add(b)
    }

    fn literals(&mut self, n: usize) -> Option<()> {
        let end = self.ip.checked_add(n)?;
        let src = self.inp.get(self.ip..end)?;
        if self.out.len().checked_add(n)? > self.max_out {
            return None;
        }
        self.out.extend_from_slice(src);
        self.ip = end;
        Some(())
    }

    /// Copies `len` bytes from `dist` bytes before the end of the output (overlap allowed).
    fn copy_match(&mut self, dist: usize, len: usize) -> Option<()> {
        if dist == 0 || dist > self.out.len() || self.out.len().checked_add(len)? > self.max_out {
            return None;
        }
        let start = self.out.len() - dist;
        for i in 0..len {
            let b = self.out[start + i];
            self.out.push(b);
        }
        Some(())
    }

    fn run(&mut self) -> Option<()> {
        // State: 0 = after a match without literals, 1–3 = that many literals followed,
        // 4 = after a long literal run.
        let mut state: usize;
        let first = *self.inp.first()?;
        if first > 17 {
            self.ip = 1;
            let t = usize::from(first) - 17;
            if t < 4 {
                self.literals(t)?;
                state = t;
            } else {
                self.literals(t)?;
                state = 4;
            }
        } else {
            state = 0;
        }
        loop {
            let t = self.byte()?;
            let next;
            if t < 16 {
                if state == 0 {
                    // Literal run.
                    let n = if t == 0 { self.ext_len(15)? } else { t };
                    self.literals(n.checked_add(3)?)?;
                    state = 4;
                    continue;
                }
                next = t & 3;
                let h = self.byte()?;
                if state == 4 {
                    // 3-byte match with distance 2049..3072.
                    let dist = 1 + 0x800 + (t >> 2) + (h << 2);
                    self.copy_match(dist, 3)?;
                } else {
                    // 2-byte match with distance 1..1024.
                    let dist = 1 + (t >> 2) + (h << 2);
                    self.copy_match(dist, 2)?;
                }
            } else if t >= 64 {
                // M2: length 3..8, distance 1..2048.
                next = t & 3;
                let h = self.byte()?;
                let dist = 1 + ((t >> 2) & 7) + (h << 3);
                let len = (t >> 5) + 1;
                self.copy_match(dist, len)?;
            } else if t >= 32 {
                // M3: distance 1..16384.
                let mut len = (t & 31) + 2;
                if len == 2 {
                    len = self.ext_len(31)?.checked_add(2)?;
                }
                let v = self.le16()?;
                next = v & 3;
                let dist = 1 + (v >> 2);
                self.copy_match(dist, len)?;
            } else {
                // M4: distance 16385..49151, or end of stream.
                let mut len = (t & 7) + 2;
                if len == 2 {
                    len = self.ext_len(7)?.checked_add(2)?;
                }
                let v = self.le16()?;
                next = v & 3;
                let dist = ((t & 8) << 11) + (v >> 2);
                if dist == 0 {
                    // End marker (0x11 0x00 0x00).
                    return Some(());
                }
                self.copy_match(dist + 0x4000, len)?;
            }
            if next > 0 {
                self.literals(next)?;
            }
            state = next;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn literal_only_stream() {
        // First byte 17+5 → 5 literals, then end marker.
        let s = [22, b'h', b'e', b'l', b'l', b'o', 0x11, 0, 0];
        assert_eq!(decompress(&s, 100).unwrap(), b"hello");
    }

    #[test]
    fn m2_match_repeats() {
        // "abcd" literal, then M2 match length 3, distance 4 → "abc", end.
        // M2: t = ((len-1)<<5) | ((dist-1)&7)<<2 | next ; h = (dist-1)>>3
        let t = (2 << 5) | (3 << 2);
        let s = [21, b'a', b'b', b'c', b'd', t, 0, 0x11, 0, 0];
        assert_eq!(decompress(&s, 100).unwrap(), b"abcdabc");
    }

    #[test]
    fn hostile_input_is_none() {
        assert!(decompress(&[], 10).is_none());
        assert!(decompress(&[0xff; 64], 10).is_none());
        // Match before the start of the output.
        assert!(decompress(&[18, b'a', 0x7c, 0xff, 0x11, 0, 0], 100).is_none());
        // Output larger than allowed.
        assert!(decompress(&[22, b'h', b'e', b'l', b'l', b'o', 0x11, 0, 0], 3).is_none());
        let mut x: u64 = 1;
        for _ in 0..2000 {
            let v: Vec<u8> = (0..64)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            let _ = decompress(&v, 4096);
        }
    }
}
