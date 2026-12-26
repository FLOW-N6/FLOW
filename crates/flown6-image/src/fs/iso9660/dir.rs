//! Directory trees: directory records (ECMA-119 9.1), multi-extent files, interleave and
//! Rock Ridge via SUSP (SP, CE, NM, PX, TF, SL, RE, CL, ZF).

use super::{FMT, Loc, SECTOR, Vd, Zf};
use crate::fs::util::days_from_civil;
use crate::fs::util::{
    Damage, MAX_DEPTH, MAX_META_READ, check_count, join, le32, read_vec, sub, u8_at,
};
use crate::{BlockDevice, ImageError, Result};
use std::collections::HashSet;

/// At most this many continuation areas (CE) per directory record.
const MAX_CE: usize = 32;
/// Largest continuation area that is read.
const MAX_CE_LEN: u64 = 64 * 1024;

/// The "hidden" flag (0x01) is ignored: hidden files are listed normally.
const FLAG_DIR: u8 = 0x02;
const FLAG_ASSOC: u8 = 0x04;
const FLAG_MULTI: u8 = 0x80;

/// Namespace of a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ns {
    /// Primary tree with Rock Ridge (SUSP, skip bytes before each system use area).
    RockRidge(u8),
    /// Joliet (UCS-2 BE).
    Joliet,
    /// ISO 9660 without extensions (PVD or Enhanced VD).
    Plain,
}

/// A regular file from a tree.
#[derive(Debug, Clone)]
pub(super) struct FileRec {
    pub path: String,
    pub loc: Loc,
    /// Extent LBA of the first record (inode text).
    pub lba: u64,
    pub mtime: Option<i64>,
    pub ctime: Option<i64>,
    pub atime: Option<i64>,
    pub btime: Option<i64>,
}

/// Result of a tree walk.
#[derive(Default)]
pub(super) struct Tree {
    pub files: Vec<FileRec>,
    /// Byte offsets of all directory extents (for the boundary of the boot images).
    pub dirs: Vec<u64>,
}

/// Rock Ridge information of a record.
#[derive(Default)]
struct Rr {
    name: Vec<u8>,
    has_name: bool,
    mode: Option<u32>,
    symlink: bool,
    btime: Option<i64>,
    mtime: Option<i64>,
    atime: Option<i64>,
    ctime: Option<i64>,
    relocated: bool,
    child: Option<u64>,
    zf: Option<Zf>,
}

/// A decoded directory record.
struct Rec<'a> {
    extent: u64,
    xar: u64,
    len: u64,
    date: &'a [u8],
    flags: u8,
    unit: u8,
    gap: u8,
    ident: &'a [u8],
    su: &'a [u8],
}

fn parse_rec(r: &[u8]) -> Option<Rec<'_>> {
    let nlen = u8_at(r, 32) as usize;
    let ident = r.get(33..33 + nlen)?;
    let su_off = 33 + nlen + usize::from(nlen.is_multiple_of(2));
    Some(Rec {
        extent: le32(r, 2) as u64,
        xar: u8_at(r, 1) as u64,
        len: le32(r, 10) as u64,
        date: sub(r, 18, 7),
        flags: u8_at(r, 25),
        unit: u8_at(r, 26),
        gap: u8_at(r, 27),
        ident,
        su: r.get(su_off..).unwrap_or_default(),
    })
}

/// Date in the 7-byte format (ECMA-119 9.1.5) to Unix seconds; all 0 = unknown.
/// The record carries its GMT offset (byte 6, 15-minute units), so the result is true UTC and
/// the entry is not marked as local time (`Entry::local_times`, ADR 0088) – unlike FAT or ZIP.
pub(super) fn date7(d: &[u8]) -> Option<i64> {
    if d.len() < 7 || d[..6].iter().all(|&b| b == 0) {
        return None;
    }
    let (mon, day) = (d[1] as i64, d[2] as i64);
    if !(1..=12).contains(&mon) || !(1..=31).contains(&day) || d[3] > 23 || d[4] > 59 || d[5] > 60 {
        return None;
    }
    let days = days_from_civil(1900 + d[0] as i64, mon, day);
    let off = (d[6] as i8) as i64;
    Some(days * 86400 + d[3] as i64 * 3600 + d[4] as i64 * 60 + d[5] as i64 - off * 900)
}

/// Date in the 17-byte format (ECMA-119 8.4.26.1, ASCII digits plus GMT offset).
pub(super) fn date17(d: &[u8]) -> Option<i64> {
    if d.len() < 17 {
        return None;
    }
    let num = |a: usize, n: usize| -> Option<i64> {
        let s = std::str::from_utf8(d.get(a..a + n)?).ok()?;
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    let (y, mon, day) = (num(0, 4)?, num(4, 2)?, num(6, 2)?);
    let (h, mi, s) = (num(8, 2)?, num(10, 2)?, num(12, 2)?);
    if y == 0 || !(1..=12).contains(&mon) || !(1..=31).contains(&day) || h > 23 || mi > 59 {
        return None;
    }
    let off = (d[16] as i8) as i64;
    Some(days_from_civil(y, mon, day) * 86400 + h * 3600 + mi * 60 + s.min(60) - off * 900)
}

/// Reads a SUSP area including continuation areas (Rock Ridge, RRIP 1.12 / SUSP 1.12).
fn parse_susp(dev: &dyn BlockDevice, lbs: u64, first: &[u8], rr: &mut Rr, damage: &Damage) {
    let mut owned;
    let mut area: &[u8] = first;
    let mut hops = 0;
    loop {
        let mut next: Option<(u64, u64)> = None;
        let mut p = 0usize;
        while p + 4 <= area.len() {
            let l = area[p + 2] as usize;
            if l < 4 || p + l > area.len() {
                break;
            }
            let e = &area[p..p + l];
            let d = &e[4..];
            match &e[..2] {
                b"ST" => break,
                b"CE" => {
                    let off = (le32(d, 0) as u64)
                        .checked_mul(lbs)
                        .and_then(|b| b.checked_add(le32(d, 8) as u64));
                    if let Some(off) = off {
                        next = Some((off, le32(d, 16) as u64));
                    }
                }
                b"NM" => {
                    let f = u8_at(d, 0);
                    // "current"/"parent" directory: no name
                    if f & 0x06 == 0 && rr.name.len() < 4096 {
                        rr.name.extend_from_slice(d.get(1..).unwrap_or_default());
                        rr.has_name = true;
                    }
                }
                b"PX" => rr.mode = Some(le32(d, 0)),
                b"SL" => rr.symlink = true,
                b"RE" => rr.relocated = true,
                b"CL" => rr.child = Some(le32(d, 0) as u64),
                b"TF" => parse_tf(d, rr),
                b"ZF" => {
                    rr.zf = Some(Zf {
                        algo: [u8_at(d, 0), u8_at(d, 1)],
                        header: u8_at(d, 2),
                        log2: u8_at(d, 3),
                        size: le32(d, 4) as u64,
                    })
                }
                // SP, ER, ES, PN, PL, RR, SF, AA/BA (Apple) etc.: not needed
                _ => {}
            }
            p += l;
        }
        hops += 1;
        let Some((off, len)) = next else { break };
        if hops > MAX_CE || len == 0 || len > MAX_CE_LEN {
            break;
        }
        match read_vec(dev, off, len as usize, FMT) {
            Ok(v) => owned = v,
            Err(e) => {
                damage.note("Rock Ridge continuation unreadable", || {
                    format!("Byte {off}: {e}")
                });
                break;
            }
        }
        area = &owned;
    }
}

/// TF entry: times in the order of the set bits, short (7) or long (17 bytes).
fn parse_tf(d: &[u8], rr: &mut Rr) {
    let flags = u8_at(d, 0);
    let long = flags & 0x80 != 0;
    let size = if long { 17 } else { 7 };
    let mut p = 1usize;
    for bit in 0..7 {
        if flags & (1 << bit) == 0 {
            continue;
        }
        let raw = sub(d, p, size);
        p += size;
        let t = if long { date17(raw) } else { date7(raw) };
        match bit {
            0 => rr.btime = t,
            1 => rr.mtime = t,
            2 => rr.atime = t,
            3 => rr.ctime = t,
            _ => {}
        }
    }
}

/// Rock Ridge on this tree? Checks the SP entry in the root's "." record
/// (SUSP 5.3) and returns the number of bytes to skip.
pub(super) fn susp_skip(dev: &dyn BlockDevice, vd: &Vd) -> Option<u8> {
    let buf = read_vec(
        dev,
        vd.root_off,
        SECTOR.min(vd.root_len.max(34)) as usize,
        FMT,
    )
    .ok()?;
    let len = u8_at(&buf, 0) as usize;
    let rec = parse_rec(buf.get(..len)?)?;
    let su = rec.su;
    (su.get(..2) == Some(b"SP") && su.get(4..6) == Some(&[0xBE, 0xEF])).then(|| u8_at(su, 6))
}

/// Removes a version number `;n` at the end of the name.
fn strip_version(s: &str) -> &str {
    match s.rfind(';') {
        Some(i) if s[i + 1..].bytes().all(|c| c.is_ascii_digit()) => &s[..i],
        _ => s,
    }
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// Makes a name usable in a path; `None` if nothing usable remains.
fn clean(name: &str) -> Option<String> {
    let s: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    crate::fs::util::valid_name(&s).then(|| crate::fs::util::escaped(s))
}

fn decode_name(ns: Ns, ident: &[u8], rr: &Rr) -> Option<String> {
    let s = match ns {
        Ns::RockRidge(_) if rr.has_name => match String::from_utf8(rr.name.clone()) {
            Ok(s) => s,
            Err(_) => latin1(&rr.name),
        },
        Ns::Joliet => strip_version(&crate::fs::util::utf16be(ident)).to_string(),
        Ns::RockRidge(_) | Ns::Plain => {
            let s = latin1(ident);
            let s = strip_version(&s);
            // "NAME." without extension: drop the dot
            let s = s.strip_suffix('.').filter(|t| !t.is_empty()).unwrap_or(s);
            s.to_string()
        }
    };
    clean(&s)
}

/// Collected parts of a file (several records for multi-extent).
struct Pending {
    ident: Vec<u8>,
    first: FileRec,
    skip: bool,
}

/// Walks the tree from `vd.root`; broken subdirectories are skipped and noted in
/// `damage`.
pub(super) fn walk(dev: &dyn BlockDevice, vd: &Vd, ns: Ns, damage: &Damage) -> Result<Tree> {
    let mut tree = Tree::default();
    let mut seen: HashSet<u64> = HashSet::new();
    // Total directory bytes read: a device cannot carry more directories.
    let mut budget = dev.size().saturating_add(64 << 20);
    let mut stack: Vec<(u64, Option<u64>, String, usize)> =
        vec![(vd.root_off, Some(vd.root_len), String::new(), 0)];
    let mut first = true;
    while let Some((off, len, path, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            damage.note("directory skipped", || {
                format!("/{path}: nested too deeply")
            });
            continue;
        }
        if !seen.insert(off) {
            continue;
        }
        let res = read_dir(dev, off, len, &mut budget);
        let buf = match res {
            Ok(b) => b,
            Err(e) if first => return Err(e),
            Err(e) => {
                damage.note("directory skipped", || format!("/{path} (Byte {off}): {e}"));
                continue;
            }
        };
        first = false;
        tree.dirs.push(off);
        parse_dir(
            dev, vd, ns, off, &buf, &path, depth, &mut tree, &mut stack, damage,
        )?;
    }
    Ok(tree)
}

/// Reads a directory; without a known length (CL) from the "." record.
fn read_dir(
    dev: &dyn BlockDevice,
    off: u64,
    len: Option<u64>,
    budget: &mut u64,
) -> Result<Vec<u8>> {
    let len = match len {
        Some(l) => l,
        None => {
            let head = read_vec(dev, off, 34, FMT)?;
            let rec = parse_rec(&head).ok_or_else(|| ImageError::corrupt(FMT, "\".\" missing"))?;
            if rec.ident != [0] {
                return Err(ImageError::corrupt(
                    FMT,
                    "relocated directory without \".\"",
                ));
            }
            rec.len
        }
    };
    if len == 0 || len > MAX_META_READ as u64 || len > *budget {
        return Err(ImageError::corrupt(
            FMT,
            format!("implausible directory size {len}"),
        ));
    }
    *budget -= len;
    read_vec(dev, off, len as usize, FMT)
}

#[allow(clippy::too_many_arguments)]
fn parse_dir(
    dev: &dyn BlockDevice,
    vd: &Vd,
    ns: Ns,
    dir_off: u64,
    buf: &[u8],
    path: &str,
    depth: usize,
    tree: &mut Tree,
    stack: &mut Vec<(u64, Option<u64>, String, usize)>,
    damage: &Damage,
) -> Result<()> {
    let lbs = vd.lbs;
    let mut pending: Option<Pending> = None;
    let mut names: HashSet<String> = HashSet::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let rlen = buf[pos] as usize;
        if rlen == 0 {
            // Rest of the logical sector (2048 bytes, absolute) is padding.
            let abs = dir_off.saturating_add(pos as u64);
            let next = (abs / SECTOR + 1) * SECTOR - dir_off;
            pos = usize::try_from(next).unwrap_or(usize::MAX);
            continue;
        }
        if rlen < 34 || pos + rlen > buf.len() {
            damage.note("directory entry invalid", || {
                format!(
                    "/{path} byte {}: record length {rlen}, rest discarded",
                    dir_off + pos as u64
                )
            });
            break;
        }
        let raw = &buf[pos..pos + rlen];
        pos += rlen;
        let Some(rec) = parse_rec(raw) else {
            damage.note("directory entry invalid", || {
                format!(
                    "/{path} byte {}: record unreadable",
                    dir_off + (pos - rlen) as u64
                )
            });
            continue;
        };
        if rec.ident == [0] || rec.ident == [1] {
            continue;
        }
        let mut rr = Rr::default();
        if let Ns::RockRidge(skip) = ns {
            parse_susp(
                dev,
                lbs,
                rec.su.get(skip as usize..).unwrap_or_default(),
                &mut rr,
                damage,
            );
        }
        // Does the record belong to a multi-extent file in progress?
        let cont = pending.as_ref().is_some_and(|p| p.ident == rec.ident);
        if !cont && let Some(p) = pending.take() {
            finish(p, &mut names, tree, damage)?;
        }
        let data_off = rec
            .extent
            .checked_add(rec.xar)
            .and_then(|b| b.checked_mul(lbs))
            .unwrap_or(u64::MAX);
        if cont {
            if let Some(p) = pending.as_mut() {
                p.first.loc.push(data_off, rec.len, rec.unit, rec.gap, lbs);
            }
            if rec.flags & FLAG_MULTI == 0
                && let Some(p) = pending.take()
            {
                finish(p, &mut names, tree, damage)?;
            }
            continue;
        }
        if rr.relocated {
            continue; // visible under its original location (CL)
        }
        let Some(mut name) = decode_name(ns, rec.ident, &rr) else {
            damage.note("directory entry invalid", || {
                format!("/{path} extent {}: name unusable", rec.extent)
            });
            continue;
        };
        if let Some(child) = rr.child {
            if let Some(off) = child.checked_mul(lbs) {
                stack.push((off, None, join(path, &name), depth + 1));
            }
            continue;
        }
        if rec.flags & FLAG_DIR != 0 {
            if depth < MAX_DEPTH {
                stack.push((data_off, Some(rec.len), join(path, &name), depth + 1));
            }
            continue;
        }
        // Rock Ridge: skip symlinks, devices, FIFOs, sockets
        let special = rr.symlink
            || rr
                .mode
                .is_some_and(|m| m & 0o170000 != 0 && m & 0o170000 != 0o100000);
        if rec.flags & FLAG_ASSOC != 0 {
            name.push_str(":associated");
        }
        let rec_time = date7(rec.date);
        let mut loc = Loc::default();
        loc.push(data_off, rec.len, rec.unit, rec.gap, lbs);
        if let Some(zf) = rr.zf {
            loc.zf = Some(zf);
        }
        let file = FileRec {
            path: join(path, &name),
            loc,
            lba: rec.extent,
            mtime: rr.mtime.or(rec_time),
            ctime: rr.ctime,
            atime: rr.atime,
            btime: rr.btime,
        };
        let p = Pending {
            ident: rec.ident.to_vec(),
            first: file,
            skip: special,
        };
        if rec.flags & FLAG_MULTI != 0 {
            pending = Some(p);
        } else {
            finish(p, &mut names, tree, damage)?;
        }
    }
    if let Some(p) = pending.take() {
        finish(p, &mut names, tree, damage)?;
    }
    Ok(())
}

fn finish(p: Pending, names: &mut HashSet<String>, tree: &mut Tree, damage: &Damage) -> Result<()> {
    if p.skip {
        return Ok(());
    }
    // Older versions (`;2`, `;1`) follow the newest: the first wins.
    if !names.insert(p.first.path.clone()) {
        return Ok(());
    }
    // Implausible size: only this file is missing.
    if let Err(e) = crate::fs::util::check_size(p.first.loc.raw_size(), FMT) {
        damage.note("file skipped", || format!("/{}: {e}", p.first.path));
        return Ok(());
    }
    check_count(tree.files.len(), FMT)?;
    tree.files.push(p.first);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        // 2021-03-04 07:06:06 at GMT+2 (8 × 15 min) = 05:06:06 UTC
        assert_eq!(date7(&[121, 3, 4, 7, 6, 6, 8]), Some(1_614_834_366));
        assert_eq!(date7(&[0; 7]), None);
        assert_eq!(date7(&[121, 13, 4, 7, 6, 6, 8]), None);
        assert_eq!(date17(b"2021030405060600\0"), Some(1_614_834_366));
        assert_eq!(date17(b"0000000000000000\0"), None);
        assert_eq!(strip_version("A.TXT;1"), "A.TXT");
        assert_eq!(strip_version("A;B"), "A;B");
    }
}
