//! Documents and databases: PDF, RTF, SQLite, OneNote.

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

/// OneNote section or table of contents (MS-ONESTORE 2.3.1): 1024-byte header with
/// `guidFileType` and `guidFileFormat`; the length is `cbExpectedFileLength`. Complete if the
/// root file node list lies inside that length with intact header and footer, and every list it
/// references directly does too (object spaces, embedded file store).
pub(super) fn onenote(s: &mut Src<'_>) -> (Outcome, &'static str) {
    use flown6_onenote::store::{GUID_FORMAT, GUID_ONETOC2, GUID_PACKAGING};
    const HEADER: u64 = 1024;
    const MAX: u64 = 1 << 40;
    const MAGIC: u64 = 0xA456_7AB1_F5F7_F4C4;
    const FOOTER: u64 = 0x8BC2_15C3_8233_BA4B;
    let ext = match s.get(0, 16) {
        Some(g) if g == GUID_ONETOC2.0 => "onetoc2",
        _ => "one",
    };
    let Some(format) = s.get(48, 16).map(<[u8]>::to_vec) else {
        return (Outcome::No, ext);
    };
    if format == GUID_PACKAGING.0 {
        // Alternative packaging: no length in the header.
        return (Outcome::Open, ext);
    }
    if format != GUID_FORMAT.0 {
        return (Outcome::No, ext);
    }
    let (Some(ffv), Some(len), Some(root), Some(root_cb)) =
        (s.le32(64), s.le64(196), s.le64(172), s.le32(180))
    else {
        return (Outcome::No, ext);
    };
    if ffv == 0
        || ffv > 0x100
        || !(HEADER + 36..=MAX).contains(&len)
        || root < HEADER
        || root_cb < 36
        || root.saturating_add(root_cb) > len
    {
        return (Outcome::No, ext);
    }
    let fragment_ok = |s: &mut Src<'_>, stp: u64, cb: u64| -> Option<bool> {
        let magic = s.le64(stp)?;
        let footer = s.le64(stp + cb - 8)?;
        Some(magic == MAGIC && footer == FOOTER)
    };
    match fragment_ok(s, root, root_cb) {
        Some(true) => {}
        Some(false) => return (Outcome::Hard(HEADER), ext),
        None => return (Outcome::Hard(len), ext),
    }
    // Lists the root list references (file node header: id, size, formats, base type 2).
    let Some(nodes) = s
        .get(root + 16, (root_cb - 36).min(64 << 10) as usize)
        .map(<[u8]>::to_vec)
    else {
        return (Outcome::Hard(len), ext);
    };
    let mut pos = 0usize;
    while pos + 4 <= nodes.len() {
        let h = u32::from_le_bytes([nodes[pos], nodes[pos + 1], nodes[pos + 2], nodes[pos + 3]]);
        let size = ((h >> 10) & 0x1FFF) as usize;
        if h == 0 || h & 0x3FF == 0xFF || size < 4 || pos + size > nodes.len() {
            break;
        }
        // Only the uncompressed 8/4-byte reference form is checked; others are skipped.
        if (h >> 27) & 0xF == 2 && (h >> 23) & 3 == 0 && (h >> 25) & 3 == 0 && size >= 16 {
            let b = &nodes[pos + 4..pos + 16];
            let stp = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            let cb = u64::from(u32::from_le_bytes([b[8], b[9], b[10], b[11]]));
            if cb < 36 || stp < HEADER || stp.saturating_add(cb) > len {
                return (Outcome::Hard(HEADER), ext);
            }
            match fragment_ok(s, stp, cb) {
                Some(true) => {}
                Some(false) => return (Outcome::Hard(HEADER), ext),
                None => return (Outcome::Hard(len), ext),
            }
        }
        pos += size;
    }
    if len > s.limit {
        return (Outcome::Hard(len), ext);
    }
    (Outcome::Complete(len), ext)
}
