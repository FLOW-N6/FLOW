//! Documents and databases: PDF, RTF, SQLite.

use super::marks::{Mark, MarkView};
use super::{Outcome, Src};

/// PDF: last `%%EOF` whose `startxref` points to a cross-reference table or a
/// cross-reference stream inside the file (also after incremental updates).
pub(super) fn pdf(s: &mut Src<'_>, block: u64, marks: &mut MarkView<'_>) -> Outcome {
    const MAX: u64 = 1 << 30;
    /// This far behind a valid end an incremental continuation is searched for.
    const AHEAD: u64 = 16 << 20;
    fn eof_ok(s: &mut Src<'_>, p: u64) -> bool {
        let from = p.saturating_sub(48);
        let Some(tail) = s.peek(from, (p - from) as usize) else {
            return false;
        };
        let Some(i) = tail.windows(9).rposition(|w| w == b"startxref") else {
            return false;
        };
        let digits: Vec<u8> = tail[i + 9..]
            .iter()
            .copied()
            .skip_while(u8::is_ascii_whitespace)
            .take_while(u8::is_ascii_digit)
            .collect();
        let Some(n) = std::str::from_utf8(&digits)
            .ok()
            .and_then(|d| d.parse::<u64>().ok())
        else {
            return false;
        };
        if n == 0 || n >= p {
            return false;
        }
        // Sample without moving the search window (otherwise every foreign `%%EOF` would
        // reload a large window twice).
        let Some(at) = s.peek(n, 24.min((p - n) as usize)) else {
            return false;
        };
        let t: Vec<u8> = at
            .iter()
            .copied()
            .skip_while(u8::is_ascii_whitespace)
            .collect();
        if t.starts_with(b"xref") {
            return true;
        }
        // Cross-reference stream: `<nr> <gen> obj`.
        let mut parts = t
            .split(|b| b.is_ascii_whitespace())
            .filter(|p| !p.is_empty());
        let num = |p: Option<&[u8]>| p.is_some_and(|p| p.iter().all(u8::is_ascii_digit));
        num(parts.next())
            && num(parts.next())
            && parts.next().is_some_and(|p| p.starts_with(b"obj"))
    }
    // Version 1.0–1.7 or 2.0.
    match s.get(5, 3) {
        Some([b'1', b'.', b'0'..=b'7'] | b"2.0") => {}
        _ => return Outcome::No,
    }
    // Checked `%%EOF`s per header: limits foreign ends (other documents, garbage).
    const MAX_TRIES: usize = 4096;
    let mut tries = 0usize;
    let mut best: Option<u64> = None;
    let mut until = s.limit.min(MAX);
    let (base, dev) = (s.base, s.dev);
    // The `%%EOF` and `%PDF-` marks come from the shared index (instead of reading up to 1 GiB
    // again for every header); `until` only shrinks, so the window is fixed up front.
    marks.each(dev, base + 5, base + until, |at, mark| {
        let p = at - base;
        if p >= until || p + 5 > s.limit {
            return false;
        }
        match mark {
            // Next file starts.
            Mark::PdfStart if p.is_multiple_of(block) => return false,
            Mark::PdfEof => {}
            _ => return true,
        }
        tries += 1;
        if tries > MAX_TRIES {
            return false;
        }
        if eof_ok(s, p) {
            let mut end = p + 5;
            if s.u8(end) == Some(b'\r') {
                end += 1;
            }
            if s.u8(end) == Some(b'\n') {
                end += 1;
            }
            best = Some(end.min(s.limit));
            until = until.min(end + AHEAD);
        }
        true
    });
    match best {
        // Without a single object (`<nr> <gen> obj`) at the start it is not a document.
        Some(end) if has_obj(s, end) => Outcome::Complete(end),
        Some(_) => Outcome::No,
        None => Outcome::Open,
    }
}

/// Is there an object start `<digit> obj` in the first 64 KiB (or up to `end`)?
fn has_obj(s: &mut Src<'_>, end: u64) -> bool {
    let n = end.min(64 << 10) as usize;
    s.get(0, n).is_some_and(|b| {
        b.windows(5)
            .any(|w| w[0].is_ascii_digit() && &w[1..] == b" obj")
    })
}

/// RTF: curly braces up to the closing one of the root group.
pub(super) fn rtf(s: &mut Src<'_>) -> Outcome {
    const MAX: u64 = 256 << 20;
    let (mut off, mut depth, mut escaped) = (0u64, 0u32, false);
    while off < MAX {
        let Some(c) = s.chunk(off) else { break };
        for (i, &b) in c.iter().enumerate() {
            if escaped {
                escaped = false;
                continue;
            }
            match b {
                b'\\' => escaped = true,
                b'{' => depth += 1,
                b'}' if depth <= 1 => return Outcome::Complete(off + i as u64 + 1),
                b'}' => depth -= 1,
                0..=8 | 14..=31 => return Outcome::Hard(off + i as u64),
                _ => {}
            }
        }
        off += c.len() as u64;
    }
    Outcome::Hard(off)
}

/// SQLite: page size × page count from the header.
pub(super) fn sqlite(s: &mut Src<'_>) -> Outcome {
    let (Some(ps), Some(pages), Some(change), Some(valid_for)) =
        (s.be16(16), s.be32(28), s.be32(24), s.be32(92))
    else {
        return Outcome::No;
    };
    let ps = if ps == 1 { 65_536 } else { ps };
    if ps < 512 || !ps.is_power_of_two() || s.get(21, 3) != Some(&[64, 32, 32]) {
        return Outcome::No;
    }
    // The page count in the header only applies if it matches the change counter.
    if pages == 0 || change != valid_for {
        return Outcome::Open;
    }
    let len = ps * pages;
    if len > s.limit {
        return Outcome::Open;
    }
    // The first page is a B-tree leaf or interior node of the schema table.
    match s.u8(100) {
        Some(2 | 5 | 10 | 13) => Outcome::Complete(len),
        _ => Outcome::No,
    }
}
