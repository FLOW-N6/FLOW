//! HEIF/HEIC preview without a HEIF-capable decoder (ADR 0059): ffmpeg before 7.x does not decode HEIC
//! stills (iPhone photos are tile grids), but it does decode a raw HEVC stream. From the container a
//! single HEVC image is therefore built as an Annex B stream: preferably the embedded
//! thumbnail (`iref` `thmb`), otherwise the primary image (`pitm`, type `hvc1`), otherwise the first tile
//! of the grid (`dimg`).
//!
//! Format according to ISO/IEC 14496-12 (ISOBMFF: `meta`, `iinf`/`infe`, `iloc`, `iref`, `iprp`/`ipco`/
//! `ipma`) and ISO/IEC 23008-12 (HEIF); `hvcC` according to ISO/IEC 14496-15.

/// Upper limit for `iloc` extents in total.
const MAX_EXTENTS: usize = 1 << 20;

/// A box header: type, payload range (absolute in the buffer).
fn boxes(data: &[u8], start: usize, end: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut p = start;
    let end = end.min(data.len());
    while p + 8 <= end {
        let size32 = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as u64;
        let ty = [data[p + 4], data[p + 5], data[p + 6], data[p + 7]];
        let (hdr, size) = match size32 {
            1 if p + 16 <= end => (
                16usize,
                u64::from_be_bytes(data[p + 8..p + 16].try_into().unwrap_or_default()),
            ),
            1 => break,
            0 => (8, (end - p) as u64),
            s => (8, s),
        };
        let Ok(size) = usize::try_from(size) else {
            break;
        };
        if size < hdr || p.checked_add(size).is_none_or(|x| x > end) {
            break;
        }
        out.push((ty, p + hdr, p + size));
        p += size;
    }
    out
}

struct Rd<'a> {
    d: &'a [u8],
    p: usize,
    end: usize,
}

impl Rd<'_> {
    fn n(&mut self, bytes: usize) -> Option<u64> {
        if bytes == 0 {
            return Some(0);
        }
        if self.p + bytes > self.end || bytes > 8 {
            return None;
        }
        let mut v = 0u64;
        for i in 0..bytes {
            v = (v << 8) | u64::from(self.d[self.p + i]);
        }
        self.p += bytes;
        Some(v)
    }
}

#[derive(Default)]
struct Meta {
    primary: Option<u32>,
    types: Vec<(u32, [u8; 4])>,
    /// (type, from, to)
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
    /// Item → extents (absolute offset, length); idat extents already converted.
    locs: Vec<(u32, Vec<(usize, usize)>)>,
    /// Properties (1-based in ipma): type and range.
    props: Vec<([u8; 4], usize, usize)>,
    /// Item → property indices.
    assoc: Vec<(u32, Vec<usize>)>,
}

fn parse_meta(d: &[u8]) -> Option<Meta> {
    let (_, ms, me) = boxes(d, 0, d.len()).into_iter().find(|b| &b.0 == b"meta")?;
    let inner = boxes(d, ms + 4, me);
    let mut m = Meta::default();
    let idat = inner.iter().find(|b| &b.0 == b"idat").map(|b| b.1);
    for &(ty, s, e) in &inner {
        // The full box header (version, flags) must be present; skip a box that is too short.
        if s + 4 > e {
            continue;
        }
        let ver = *d.get(s)?;
        let mut r = Rd {
            d,
            p: s + 4,
            end: e,
        };
        match &ty {
            b"pitm" => m.primary = r.n(if ver == 0 { 2 } else { 4 }).map(|v| v as u32),
            b"iinf" => {
                r.n(if ver == 0 { 2 } else { 4 })?;
                for (ity, is, ie) in boxes(d, r.p, e) {
                    if &ity != b"infe" || is + 4 > ie {
                        continue;
                    }
                    let iv = d[is];
                    if iv < 2 {
                        continue;
                    }
                    let mut ir = Rd {
                        d,
                        p: is + 4,
                        end: ie,
                    };
                    let id = ir.n(if iv == 2 { 2 } else { 4 })? as u32;
                    ir.n(2)?;
                    if ir.p + 4 <= ie {
                        m.types.push((id, d[ir.p..ir.p + 4].try_into().ok()?));
                    }
                }
            }
            b"iref" => {
                let w = if ver == 0 { 2 } else { 4 };
                for (rty, rs, re) in boxes(d, r.p, e) {
                    let mut rr = Rd { d, p: rs, end: re };
                    let from = rr.n(w)? as u32;
                    let n = rr.n(2)? as usize;
                    let to = (0..n).filter_map(|_| rr.n(w).map(|v| v as u32)).collect();
                    m.refs.push((rty, from, to));
                }
            }
            b"iloc" => {
                let b1 = r.n(1)? as usize;
                let b2 = r.n(1)? as usize;
                let (off_sz, len_sz, base_sz) = (b1 >> 4, b1 & 15, b2 >> 4);
                let idx_sz = if ver >= 1 { b2 & 15 } else { 0 };
                let count = r.n(if ver < 2 { 2 } else { 4 })?;
                // Every item reads at least 4 bytes: more items than bytes is garbage.
                if count > (e - r.p) as u64 {
                    return None;
                }
                let mut extents_total = 0usize;
                for _ in 0..count {
                    let id = r.n(if ver < 2 { 2 } else { 4 })? as u32;
                    let method = if ver >= 1 { r.n(2)? & 15 } else { 0 };
                    r.n(2)?;
                    let base = usize::try_from(r.n(base_sz)?).ok()?;
                    let ext = r.n(2)?;
                    // Extents without bytes (all sizes 0) are possible: limit the total number.
                    extents_total += ext as usize;
                    if extents_total > MAX_EXTENTS {
                        return None;
                    }
                    let mut v = Vec::new();
                    for _ in 0..ext {
                        r.n(idx_sz)?;
                        let o = base.checked_add(usize::try_from(r.n(off_sz)?).ok()?)?;
                        let l = usize::try_from(r.n(len_sz)?).ok()?;
                        let o = match (method, idat) {
                            (1, Some(i)) => i.checked_add(o)?,
                            (0, _) => o,
                            _ => continue,
                        };
                        v.push((o, l));
                    }
                    m.locs.push((id, v));
                }
            }
            b"iprp" => {
                for (pty, ps, pe) in boxes(d, s, e) {
                    if &pty == b"ipco" {
                        m.props = boxes(d, ps, pe);
                    } else if &pty == b"ipma" && ps + 4 <= pe {
                        let pv = d[ps];
                        let pf = u32::from_be_bytes([0, d[ps + 1], d[ps + 2], d[ps + 3]]);
                        let mut pr = Rd {
                            d,
                            p: ps + 4,
                            end: pe,
                        };
                        let n = pr.n(4)?;
                        for _ in 0..n {
                            let id = pr.n(if pv < 1 { 2 } else { 4 })? as u32;
                            let k = pr.n(1)?;
                            let mut idx = Vec::new();
                            for _ in 0..k {
                                let v = if pf & 1 == 1 {
                                    pr.n(2)? & 0x7fff
                                } else {
                                    pr.n(1)? & 0x7f
                                };
                                idx.push(v as usize);
                            }
                            m.assoc.push((id, idx));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(m)
}

/// Payload of the item `Exif` (capture data), when it lies within the bytes read.
pub fn exif_item(d: &[u8]) -> Option<&[u8]> {
    if d.get(4..8)? != b"ftyp" {
        return None;
    }
    let m = parse_meta(d)?;
    let id = m.types.iter().find(|(_, ty)| ty == b"Exif")?.0;
    let &(off, len) = m.locs.iter().find(|(i, _)| *i == id)?.1.first()?;
    d.get(off..off.checked_add(len)?.min(d.len()))
}

/// Annex B HEVC stream of an image from the HEIF container (`None` if none is found).
pub fn hevc_stream(d: &[u8]) -> Option<Vec<u8>> {
    hevc_item_stream(d).map(|(s, _)| s)
}

/// Like [`hevc_stream`], also says whether the item shows the whole picture (the `thmb`
/// thumbnail or a primary image that is not a tile grid) or only its first tile.
pub fn hevc_item_stream(d: &[u8]) -> Option<(Vec<u8>, bool)> {
    let m = parse_meta(d)?;
    let ty = |id: u32| m.types.iter().find(|t| t.0 == id).map(|t| t.1);
    let primary = m.primary?;
    // Thumbnail: thmb reference to the primary image; otherwise primary image; otherwise first tile.
    let thumb = m
        .refs
        .iter()
        .find(|r| &r.0 == b"thmb" && r.2.contains(&primary) && ty(r.1) == Some(*b"hvc1"))
        .map(|r| r.1);
    let (item, whole) = thumb
        .or_else(|| (ty(primary) == Some(*b"hvc1")).then_some(primary))
        .map(|i| (i, true))
        .or_else(|| {
            m.refs
                .iter()
                .find(|r| &r.0 == b"dimg" && r.1 == primary)
                .and_then(|r| r.2.first().copied())
                .map(|i| (i, false))
        })?;
    let props = &m.assoc.iter().find(|a| a.0 == item)?.1;
    let (_, hs, he) = props
        .iter()
        .filter_map(|&i| i.checked_sub(1).and_then(|i| m.props.get(i)))
        .find(|p| &p.0 == b"hvcC")?;
    let (hs, he) = (*hs, *he);
    if he < hs + 23 {
        return None;
    }
    let len_size = usize::from(d[hs + 21] & 3) + 1;
    let mut out = Vec::new();
    let mut p = hs + 23;
    for _ in 0..d[hs + 22] {
        if p + 3 > he {
            return None;
        }
        let n = u16::from_be_bytes([d[p + 1], d[p + 2]]);
        p += 3;
        for _ in 0..n {
            if p + 2 > he {
                return None;
            }
            let l = usize::from(u16::from_be_bytes([d[p], d[p + 1]]));
            p += 2;
            if p + l > he {
                return None;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&d[p..p + l]);
            p += l;
        }
    }
    let extents = &m.locs.iter().find(|l| l.0 == item)?.1;
    let mut data = Vec::new();
    for &(o, l) in extents {
        // Ranges used several times must not inflate the buffer beyond the file size.
        if data.len().saturating_add(l) > d.len() {
            return None;
        }
        data.extend_from_slice(d.get(o..o.checked_add(l)?)?);
    }
    let mut q = 0;
    while q + len_size <= data.len() {
        let mut n = 0usize;
        for i in 0..len_size {
            n = (n << 8) | usize::from(data[q + i]);
        }
        q += len_size;
        if n == 0 || q + n > data.len() {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[q..q + n]);
        q += n;
    }
    (out.len() > 4).then_some((out, whole))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(body);
        v
    }
    fn full(ty: &[u8; 4], ver: u8, body: &[u8]) -> Vec<u8> {
        let mut b = vec![ver, 0, 0, 0];
        b.extend_from_slice(body);
        bx(ty, &b)
    }

    #[test]
    fn thumbnail_item_to_annexb() {
        // Item 1 = grid, 2 = thumbnail (hvc1, thmb → 1).
        let infe = |id: u16, ty: &[u8; 4]| {
            let mut b = id.to_be_bytes().to_vec();
            b.extend_from_slice(&[0, 0]);
            b.extend_from_slice(ty);
            b.push(0);
            full(b"infe", 2, &b)
        };
        let mut iinf_body = 2u16.to_be_bytes().to_vec();
        iinf_body.extend(infe(1, b"grid"));
        iinf_body.extend(infe(2, b"hvc1"));
        let mut thmb = 2u16.to_be_bytes().to_vec();
        thmb.extend_from_slice(&1u16.to_be_bytes());
        thmb.extend_from_slice(&1u16.to_be_bytes());
        let iref = full(b"iref", 0, &bx(b"thmb", &thmb));
        // hvcC: 22 bytes header (lengthSizeMinusOne = 3), 1 array with one NAL (VPS 0x40 0x01).
        let mut hvcc = vec![1u8; 21];
        hvcc.push(0xFF);
        hvcc.push(1);
        hvcc.extend_from_slice(&[0x20, 0, 1, 0, 2, 0x40, 0x01]);
        let ipco = bx(b"ipco", &bx(b"hvcC", &hvcc));
        let mut ipma_body = 1u32.to_be_bytes().to_vec();
        ipma_body.extend_from_slice(&2u16.to_be_bytes());
        ipma_body.extend_from_slice(&[1, 0x81]);
        let iprp = bx(b"iprp", &[ipco, full(b"ipma", 0, &ipma_body)].concat());
        let pitm = full(b"pitm", 0, &1u16.to_be_bytes());
        // Data of item 2: one NAL of length 3 (4-byte length prefix).
        let payload = [0, 0, 0, 3, 0x26, 0x01, 0xAF];
        let build = |data_off: u32| {
            let mut iloc_body = vec![0x44, 0x00];
            iloc_body.extend_from_slice(&1u16.to_be_bytes());
            iloc_body.extend_from_slice(&2u16.to_be_bytes());
            iloc_body.extend_from_slice(&0u16.to_be_bytes());
            iloc_body.extend_from_slice(&1u16.to_be_bytes());
            iloc_body.extend_from_slice(&data_off.to_be_bytes());
            iloc_body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            let meta_body = [
                pitm.clone(),
                full(b"iinf", 0, &iinf_body),
                iref.clone(),
                iprp.clone(),
                full(b"iloc", 0, &iloc_body),
            ]
            .concat();
            let mut f = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
            f.extend(full(b"meta", 0, &meta_body));
            f
        };
        let len = build(0).len();
        let mut file = build((len + 8) as u32);
        file.extend(bx(b"mdat", &payload));
        let s = hevc_stream(&file).expect("stream");
        assert_eq!(
            s,
            vec![0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x26, 0x01, 0xAF]
        );
        assert!(hevc_stream(b"garbage").is_none());
        // Damaged variants: no panic, no memory mountain.
        for m in crate::value::corrupt_variants(&file, 5000) {
            let _ = hevc_stream(&m);
        }
        // iloc with 0-byte fields and maximum extent count: bounded.
        let mut bomb = file.clone();
        if let Some(i) = bomb.windows(4).position(|w| w == b"iloc") {
            bomb[i + 8] = 0;
            bomb[i + 9] = 0;
        }
        let _ = hevc_stream(&bomb);
    }
}

#[cfg(test)]
mod real {
    /// Real HEIC files (not in the repo): `FLOW_HEIC_DIR=… cargo test -- --ignored heic_real`.
    #[test]
    #[ignore]
    fn heic_real() {
        let Ok(dir) = std::env::var("FLOW_HEIC_DIR") else {
            return;
        };
        for e in std::fs::read_dir(dir).expect("dir") {
            let p = e.expect("entry").path();
            if p.extension().is_some_and(|x| x == "heic") {
                let d = std::fs::read(&p).expect("read");
                // Files with a wrong extension (not HEIF) return None.
                if let Some(s) = super::hevc_stream(&d) {
                    std::fs::write(p.with_extension("hevc"), s).expect("write");
                }
            }
        }
    }
}
