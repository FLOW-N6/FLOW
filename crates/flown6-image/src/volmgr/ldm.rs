//! Windows LDM (dynamic disks): 1 MiB database at the end of the disk.
//! Detected via MBR partition 0x42 (PRIVHEAD in sector 6) or the GPT partition
//! "LDM metadata" (PRIVHEAD in the last sector of that partition). The PRIVHEAD names its own
//! disk GUID, the range of the data partitions (`logical_disk_start`) and the database
//! (`config_start`); inside it TOCBLOCK (sector 1, 2, 2045, 2046), VMDB and the VBLK records
//! (disk group, disk, volume, component, partition; records spanning several VBLKs are
//! reassembled). All fields big endian; variable numbers and strings with a length byte.
//!
//! Volumes: simple and spanned (all parts on this disk), mirrored (one
//! complete plex on this disk is enough), striped only if all columns lie
//! here. Parts on other disks and RAID-5 → warning. Name: drive letter
//! (`E`), otherwise volume name (`Volume1`). Non-LDM partitions of a GPT disk (EFI, MSR)
//! appear as `p<N>`.
//!
//! Format knowledge: Linux kernel documentation `Documentation/admin-guide/ldm.rst` and the
//! structures described there (offsets of the kernel implementation read only as format
//! knowledge), description of the LDM format by the Linux NTFS project. No code taken over.

use super::lvm2::map::{MapDevice, Segment, Target};
use super::{Assembled, Volume};
use crate::fs::util::{be16, be32, be64};
use crate::partition::{self, Scheme};
use crate::{BlockDevice, ImageError, Result};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const SECTOR: u64 = 512;
const FMT: &str = "ldm";
pub(crate) const GUID_LDM_META: &str = "5808C8AA-7E8F-42E0-85D2-E1E90434CFB3";
pub(crate) const GUID_LDM_DATA: &str = "AF9B60A0-1431-4F62-BC68-3311714A69AD";
const MBR_LDM: u8 = 0x42;
/// Maximum number of VBLK slots and fragments per record.
const MAX_SLOTS: u64 = 1 << 20;
const MAX_FRAGS: usize = 16;
/// Maximum size of the VBLK area that is read.
const MAX_AREA: u64 = 64 << 20;

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

fn read(dev: &dyn BlockDevice, off: u64, len: usize) -> Result<Vec<u8>> {
    crate::fs::util::read_vec(dev, off, len, FMT)
}

#[derive(Debug)]
struct PrivHead {
    disk_id: String,
    lds: u64,
    config_start: u64,
    config_size: u64,
}

fn parse_privhead(b: &[u8], total: u64) -> Result<Option<PrivHead>> {
    if b.get(..8) != Some(b"PRIVHEAD") {
        return Ok(None);
    }
    let (maj, min) = (be16(b, 0x0C), be16(b, 0x0E));
    if maj != 2 || !matches!(min, 11 | 12) {
        return Err(corrupt(format!("PRIVHEAD version {maj}.{min} unknown")));
    }
    let raw = b.get(0x30..0x30 + 64).unwrap_or(&[]);
    let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
    let disk_id = norm_guid(&String::from_utf8_lossy(&raw[..end]));
    let lds = be64(b, 0x11B);
    let ldsize = be64(b, 0x123);
    let config_start = be64(b, 0x12B);
    let config_size = be64(b, 0x133);
    let ok = config_size >= 32
        && config_start
            .checked_add(config_size)
            .is_some_and(|e| e <= total)
        && lds.checked_add(ldsize).is_some_and(|e| e <= config_start);
    if !ok || disk_id.len() != 32 {
        return Err(corrupt("PRIVHEAD values implausible"));
    }
    Ok(Some(PrivHead {
        disk_id,
        lds,
        config_start,
        config_size,
    }))
}

/// GUID as 32 hex digits in lower case (text order).
fn norm_guid(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Reads a length-prefixed field at `off`: (content, offset after it).
fn field(b: &[u8], off: usize) -> Option<(&[u8], usize)> {
    let n = *b.get(off)? as usize;
    let s = b.get(off + 1..off + 1 + n)?;
    Some((s, off + 1 + n))
}

/// Variable number (1–8 bytes big endian).
fn vnum(b: &[u8], off: usize) -> Option<(u64, usize)> {
    let (s, next) = field(b, off)?;
    if s.is_empty() || s.len() > 8 {
        return None;
    }
    Some((s.iter().fold(0u64, |a, c| (a << 8) | u64::from(*c)), next))
}

fn vstr(b: &[u8], off: usize) -> Option<(String, usize)> {
    let (s, next) = field(b, off)?;
    Some((String::from_utf8_lossy(s).into_owned(), next))
}

#[derive(Debug, Default)]
struct Vol {
    name: String,
    vtype: String,
    size: u64,
    drive: Option<String>,
}

#[derive(Debug)]
struct Comp {
    name: String,
    ctype: u8,
    parent: u64,
    chunk: u64,
}

#[derive(Debug)]
struct Part {
    start: u64,
    vol_off: u64,
    size: u64,
    parent: u64,
    disk: u64,
    index: u64,
}

#[derive(Debug, Default)]
struct Db {
    vols: BTreeMap<u64, Vol>,
    comps: BTreeMap<u64, Comp>,
    parts: Vec<Part>,
    /// Object ID → (name, GUID).
    disks: HashMap<u64, (String, String)>,
}

/// Evaluates an assembled record (header 0x10–0x17, data from 0x18).
fn parse_record(r: &[u8], db: &mut Db) -> Option<()> {
    let flags = *r.get(0x12)?;
    let ty = *r.get(0x13)?;
    let (id, p) = vnum(r, 0x18)?;
    let (name, p) = vstr(r, p)?;
    match ty {
        0x51 => {
            let (vtype, p) = vstr(r, p)?;
            let (_, p) = field(r, p)?; // "disable drive letter"
            let (_, p) = vnum(r, p + 0x15)?; // number of components
            let (size, p) = vnum(r, p + 0x10)?;
            let mut p = p + 0x15; // partition type, GUID
            for f in [0x08u8, 0x20] {
                if flags & f != 0 {
                    p = field(r, p)?.1;
                }
            }
            if flags & 0x80 != 0 {
                p = vnum(r, p)?.1;
            }
            let drive = if flags & 0x02 != 0 {
                Some(vstr(r, p)?.0)
            } else {
                None
            };
            db.vols.insert(
                id,
                Vol {
                    name,
                    vtype,
                    size,
                    drive,
                },
            );
        }
        0x32 => {
            let (_, p) = vstr(r, p)?; // state
            let ctype = *r.get(p)?;
            let (_, p) = vnum(r, p + 5)?; // number of partitions
            let (parent, p) = vnum(r, p + 0x10)?;
            let chunk = if flags & 0x10 != 0 {
                vnum(r, p + 1)?.0
            } else {
                0
            };
            db.comps.insert(
                id,
                Comp {
                    name,
                    ctype,
                    parent,
                    chunk,
                },
            );
        }
        0x33 => {
            let start = be64(r, p + 0x0C);
            let vol_off = be64(r, p + 0x14);
            if r.len() < p + 0x1C {
                return None;
            }
            let (size, q) = vnum(r, p + 0x1C)?;
            let (parent, q) = vnum(r, q)?;
            let (disk, q) = vnum(r, q)?;
            let index = if flags & 0x08 != 0 { vnum(r, q)?.0 } else { 0 };
            db.parts.push(Part {
                start,
                vol_off,
                size,
                parent,
                disk,
                index,
            });
        }
        0x34 => {
            let (guid, _) = vstr(r, p)?;
            db.disks.insert(id, (name, norm_guid(&guid)));
        }
        0x44 => {
            let g = r.get(p..p + 16)?;
            let hex: String = g.iter().map(|c| format!("{c:02x}")).collect();
            db.disks.insert(id, (name, hex));
        }
        _ => {} // disk groups and unknown records
    }
    Some(())
}

/// Reads TOCBLOCK, VMDB and all VBLKs of the database.
fn read_db(dev: &dyn BlockDevice, ph: &PrivHead, warnings: &mut Vec<String>) -> Result<Db> {
    let base = ph.config_start * SECTOR;
    let mut toc = None;
    for s in [1u64, 2, 2045, 2046] {
        if s >= ph.config_size {
            continue;
        }
        let b = read(dev, base + s * SECTOR, 512)?;
        if b.starts_with(b"TOCBLOCK") && b.get(0x24..0x2A) == Some(b"config") {
            toc = Some((be64(&b, 0x2E), be64(&b, 0x36)));
            break;
        }
    }
    let (cfg_start, cfg_size) = toc.ok_or_else(|| corrupt("no valid TOCBLOCK"))?;
    if cfg_start
        .checked_add(cfg_size)
        .is_none_or(|e| e > ph.config_size)
    {
        return Err(corrupt("TOCBLOCK area outside the database"));
    }
    let vmdb_off = base + cfg_start * SECTOR;
    let v = read(dev, vmdb_off, 512)?;
    if !v.starts_with(b"VMDB") {
        return Err(corrupt("VMDB missing"));
    }
    let last_seq = u64::from(be32(&v, 4));
    let vsize = u64::from(be32(&v, 8));
    let voff = u64::from(be32(&v, 0x0C));
    if !(32..=4096).contains(&vsize) || voff % vsize != 0 {
        return Err(corrupt(format!("VBLK size {vsize} implausible")));
    }
    // Slots up to `last_seq`, at most up to the end of the configuration area and at most
    // [`MAX_AREA`] bytes (the database is normally 1 MiB).
    let max_slots = (cfg_size.saturating_mul(SECTOR) / vsize)
        .min(MAX_SLOTS)
        .min(MAX_AREA / vsize);
    let slots = last_seq.min(max_slots);
    let first = voff / vsize;
    if slots <= first {
        return Ok(Db::default());
    }
    let area = read(
        dev,
        vmdb_off,
        usize::try_from(slots * vsize).map_err(|_| corrupt("VBLK area too large"))?,
    )?;
    let mut db = Db::default();
    // Fragments: group → (count, parts).
    let mut frags: BTreeMap<u32, (u16, BTreeMap<u16, &[u8]>)> = BTreeMap::new();
    for rec in area.chunks_exact(vsize as usize).skip(first as usize) {
        if !rec.starts_with(b"VBLK") {
            continue;
        }
        let (group, idx, count) = (be32(rec, 8), be16(rec, 0x0C), be16(rec, 0x0E));
        match count {
            0 => {}
            1 => {
                if parse_record(rec, &mut db).is_none() {
                    warnings.push(format!("LDM: VBLK record {group} unreadable"));
                }
            }
            n if usize::from(n) <= MAX_FRAGS && idx < n => {
                let e = frags.entry(group).or_insert((n, BTreeMap::new()));
                if e.0 == n {
                    e.1.insert(idx, rec);
                }
            }
            _ => warnings.push(format!("LDM: VBLK fragment {group} invalid")),
        }
    }
    for (group, (n, parts)) in frags {
        if parts.len() != usize::from(n) {
            warnings.push(format!("LDM: VBLK record {group} incomplete"));
            continue;
        }
        let mut r: Vec<u8> = Vec::new();
        for (i, p) in parts.values().enumerate() {
            if i == 0 {
                r.extend_from_slice(&p[..16]);
            }
            r.extend_from_slice(&p[16..]);
        }
        if parse_record(&r, &mut db).is_none() {
            warnings.push(format!("LDM: VBLK record {group} unreadable"));
        }
    }
    Ok(db)
}

pub(crate) fn assemble(dev: &Arc<dyn BlockDevice>, _head: &[u8]) -> Result<Option<Assembled>> {
    let Ok(Some((scheme, parts))) = partition::read_table(dev.as_ref()) else {
        return Ok(None);
    };
    let total = dev.size() / SECTOR;
    let is_ldm = |p: &partition::Partition| {
        p.mbr_type == Some(MBR_LDM)
            || matches!(p.type_guid.as_deref(), Some(GUID_LDM_META | GUID_LDM_DATA))
    };
    let ph_sector = match scheme {
        Scheme::Mbr if parts.iter().any(|p| p.mbr_type == Some(MBR_LDM)) => 6,
        Scheme::Gpt => {
            let Some(m) = parts
                .iter()
                .find(|p| p.type_guid.as_deref() == Some(GUID_LDM_META))
            else {
                return Ok(None);
            };
            (m.start.saturating_add(m.len) / SECTOR).saturating_sub(1)
        }
        _ => return Ok(None),
    };
    let b = read(dev.as_ref(), ph_sector * SECTOR, 512)?;
    let Some(ph) = parse_privhead(&b, total)? else {
        return Ok(None);
    };
    let mut warnings = Vec::new();
    let db = read_db(dev.as_ref(), &ph, &mut warnings)?;
    let own = db
        .disks
        .iter()
        .find(|(_, (_, g))| *g == ph.disk_id)
        .map(|(id, _)| *id)
        .ok_or_else(|| corrupt("own disk missing in the LDM database"))?;
    let disk_name = |id: u64| {
        db.disks
            .get(&id)
            .map_or_else(|| format!("#{id}"), |(n, _)| n.clone())
    };
    let mut volumes = Vec::new();
    for (vid, vol) in &db.vols {
        let label = vol
            .drive
            .as_deref()
            .map(|d| d.trim_end_matches([':', '\\']).to_string())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| vol.name.clone());
        let comps: Vec<(u64, &Comp)> = db
            .comps
            .iter()
            .filter(|(_, c)| c.parent == *vid)
            .map(|(k, c)| (*k, c))
            .collect();
        let mut why = Vec::new();
        let mut built = None;
        if vol.vtype.eq_ignore_ascii_case("raid5") || comps.iter().any(|(_, c)| c.ctype == 3) {
            why.push("RAID-5 is not supported".to_string());
        } else {
            for (cid, c) in &comps {
                let mut ps: Vec<&Part> = db.parts.iter().filter(|p| p.parent == *cid).collect();
                let foreign: Vec<String> = ps
                    .iter()
                    .filter(|p| p.disk != own)
                    .map(|p| disk_name(p.disk))
                    .collect();
                let kind = match c.ctype {
                    1 => "striped",
                    _ if ps.len() > 1 => "spanned",
                    _ => "simple",
                };
                if ps.is_empty() {
                    why.push(format!("plex \"{}\" without partitions", c.name));
                    continue;
                }
                if !foreign.is_empty() {
                    why.push(format!(
                        "{kind}, {} of {} parts on other disks ({})",
                        foreign.len(),
                        ps.len(),
                        foreign.join(", ")
                    ));
                    continue;
                }
                match plex(dev, &ph, c, &mut ps, vol.size) {
                    Ok((m, start)) => {
                        let beyond = m.beyond_end();
                        if beyond > 0 {
                            warnings.push(format!(
                                "LDM volume \"{}\" ({label}): {beyond} bytes lie beyond the end of the image (truncated) and read as zeros",
                                vol.name
                            ));
                        }
                        built = Some((m, start));
                        break;
                    }
                    Err(e) => why.push(e),
                }
            }
            if comps.is_empty() {
                why.push("without components".into());
            }
        }
        match built {
            Some((d, start)) => volumes.push(Volume {
                name: label,
                dev: Arc::new(d),
                start,
            }),
            None => warnings.push(format!(
                "LDM volume \"{}\" ({label}) left out – {}",
                vol.name,
                why.join("; ")
            )),
        }
    }
    // Remaining partitions (EFI, MSR, …) as usual.
    for p in parts.iter().filter(|p| !is_ldm(p)) {
        volumes.push(Volume {
            name: format!("p{}", p.index),
            dev: Arc::new(crate::SliceDevice::new(dev.clone(), p.start, p.len)),
            start: Some(p.start),
        });
    }
    Ok(Some(Assembled {
        scheme: FMT,
        volumes,
        warnings,
    }))
}

type Plex = (MapDevice, Option<u64>);

/// Builds a plex whose partitions all lie on this disk.
fn plex(
    dev: &Arc<dyn BlockDevice>,
    ph: &PrivHead,
    c: &Comp,
    ps: &mut [&Part],
    vol_sectors: u64,
) -> std::result::Result<Plex, String> {
    let size = vol_sectors
        .checked_mul(SECTOR)
        .ok_or("volume size implausible")?;
    let disk_off = |p: &Part| {
        ph.lds
            .checked_add(p.start)
            .and_then(|s| s.checked_mul(SECTOR))
            .filter(|o| *o < dev.size())
            .ok_or_else(|| "partition outside the disk".to_string())
    };
    if c.ctype == 1 {
        let chunk = c
            .chunk
            .checked_mul(SECTOR)
            .filter(|c| *c > 0)
            .ok_or("stripe size missing")?;
        ps.sort_by_key(|p| p.index);
        let mut areas = Vec::new();
        for p in ps.iter() {
            areas.push((dev.clone(), disk_off(p)?));
        }
        let m = MapDevice::new(
            vec![Segment {
                start: 0,
                len: size,
                target: Target::Striped { areas, chunk },
            }],
            size,
        );
        return Ok((m, None));
    }
    ps.sort_by_key(|p| p.vol_off);
    let mut segs = Vec::new();
    let mut covered = 0u64;
    for p in ps.iter() {
        let start = p.vol_off.checked_mul(SECTOR).ok_or("offset implausible")?;
        let len = p.size.checked_mul(SECTOR).ok_or("size implausible")?;
        if start != covered {
            return Err("gap between the parts".into());
        }
        covered = start.checked_add(len).ok_or("size implausible")?;
        segs.push(Segment {
            start,
            len,
            target: Target::Linear {
                dev: dev.clone(),
                off: disk_off(p)?,
            },
        });
    }
    if covered < size {
        return Err("parts do not cover the volume".into());
    }
    let m = MapDevice::new(segs, size);
    let start = m.contiguous_on(dev);
    Ok((m, start))
}

/// Test disk built after the specification (also rebuilt for `tests/volmgr.rs`).
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::MemDevice;

    pub(crate) fn vn(v: u64) -> Vec<u8> {
        let b = v.to_be_bytes();
        let skip = b.iter().take_while(|c| **c == 0).count().min(7);
        let mut o = vec![(8 - skip) as u8];
        o.extend_from_slice(&b[skip..]);
        o
    }
    pub(crate) fn vs(s: &str) -> Vec<u8> {
        let mut o = vec![s.len() as u8];
        o.extend_from_slice(s.as_bytes());
        o
    }

    /// Record content from 0x18 → complete record (header 0x00–0x17).
    pub(crate) fn record(ty: u8, flags: u8, body: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8; 0x18];
        r[0x12] = flags;
        r[0x13] = ty;
        r[0x14..0x18].copy_from_slice(&(body.len() as u32).to_be_bytes());
        r.extend_from_slice(body);
        r
    }

    pub(crate) fn vol(id: u64, name: &str, size: u64, drive: Option<&str>) -> Vec<u8> {
        let mut b = [vn(id), vs(name), vs("gen"), vs("")].concat();
        b.extend_from_slice(&[0u8; 0x15]);
        b.extend(vn(1));
        b.extend_from_slice(&[0u8; 0x10]);
        b.extend(vn(size));
        b.extend_from_slice(&[0u8; 0x15]);
        if let Some(d) = drive {
            b.extend(vs(d));
        }
        b.extend_from_slice(&[0u8; 8]);
        record(0x51, if drive.is_some() { 0x02 } else { 0 }, &b)
    }

    pub(crate) fn comp(
        id: u64,
        name: &str,
        ctype: u8,
        parts: u64,
        parent: u64,
        chunk: u64,
    ) -> Vec<u8> {
        let mut b = [vn(id), vs(name), vs("ACTIVE")].concat();
        b.push(ctype);
        b.extend_from_slice(&[0u8; 4]);
        b.extend(vn(parts));
        b.extend_from_slice(&[0u8; 0x10]);
        b.extend(vn(parent));
        let mut flags = 0;
        if chunk > 0 {
            b.push(0);
            b.extend(vn(chunk));
            b.extend(vn(parts));
            flags = 0x10;
        }
        b.extend_from_slice(&[0u8; 4]);
        record(0x32, flags, &b)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn part(
        id: u64,
        name: &str,
        start: u64,
        vol_off: u64,
        size: u64,
        parent: u64,
        disk: u64,
        index: u64,
    ) -> Vec<u8> {
        let mut b = [vn(id), vs(name)].concat();
        b.extend_from_slice(&[0u8; 12]);
        b.extend_from_slice(&start.to_be_bytes());
        b.extend_from_slice(&vol_off.to_be_bytes());
        b.extend(vn(size));
        b.extend(vn(parent));
        b.extend(vn(disk));
        b.extend(vn(index));
        b.extend_from_slice(&[0u8; 4]);
        record(0x33, 0x08, &b)
    }

    pub(crate) fn disk3(id: u64, name: &str, guid: &str) -> Vec<u8> {
        let b = [vn(id), vs(name), vs(guid), vs(""), vec![0u8; 8]].concat();
        record(0x34, 0, &b)
    }

    pub(crate) fn disk4(id: u64, name: &str, guid: [u8; 16]) -> Vec<u8> {
        let b = [vn(id), vs(name), guid.to_vec(), vec![0u8; 32]].concat();
        record(0x44, 0, &b)
    }

    pub(crate) const OWN_GUID: &str = "11223344-5566-7788-99aa-bbccddeeff00";

    /// MBR disk (0x42) with database at the end; `records` are distributed over VBLKs of 128 bytes
    /// (longer ones as fragments).
    pub(crate) fn disk(total: u64, records: &[Vec<u8>]) -> Vec<u8> {
        let mut img = vec![0u8; (total * SECTOR) as usize];
        img[446 + 4] = MBR_LDM;
        img[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        img[446 + 12..446 + 16].copy_from_slice(&((total - 1) as u32).to_le_bytes());
        img[510] = 0x55;
        img[511] = 0xAA;
        let cs = total - 2048;
        let ph = &mut img[6 * 512..7 * 512];
        ph[..8].copy_from_slice(b"PRIVHEAD");
        ph[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
        ph[0x0E..0x10].copy_from_slice(&11u16.to_be_bytes());
        ph[0x30..0x30 + 36].copy_from_slice(OWN_GUID.as_bytes());
        ph[0x11B..0x123].copy_from_slice(&63u64.to_be_bytes());
        ph[0x123..0x12B].copy_from_slice(&(cs - 63).to_be_bytes());
        ph[0x12B..0x133].copy_from_slice(&cs.to_be_bytes());
        ph[0x133..0x13B].copy_from_slice(&2048u64.to_be_bytes());
        let base = (cs * SECTOR) as usize;
        let t = &mut img[base + 512..base + 1024];
        t[..8].copy_from_slice(b"TOCBLOCK");
        t[0x24..0x2A].copy_from_slice(b"config");
        t[0x2E..0x36].copy_from_slice(&17u64.to_be_bytes());
        t[0x36..0x3E].copy_from_slice(&1500u64.to_be_bytes());
        t[0x46..0x49].copy_from_slice(b"log");
        t[0x50..0x58].copy_from_slice(&1517u64.to_be_bytes());
        t[0x58..0x60].copy_from_slice(&224u64.to_be_bytes());
        let vm = base + 17 * 512;
        let mut slot = 4usize;
        for (group, r) in (1u32..).zip(records) {
            let payload = &r[16..];
            let n = payload.len().div_ceil(112).max(1);
            for k in 0..n {
                let o = vm + slot * 128;
                let v = &mut img[o..o + 128];
                v[..4].copy_from_slice(b"VBLK");
                v[4..8].copy_from_slice(&(slot as u32).to_be_bytes());
                v[8..12].copy_from_slice(&group.to_be_bytes());
                v[12..14].copy_from_slice(&(k as u16).to_be_bytes());
                v[14..16].copy_from_slice(&(n as u16).to_be_bytes());
                let chunk = &payload[k * 112..((k + 1) * 112).min(payload.len())];
                v[16..16 + chunk.len()].copy_from_slice(chunk);
                slot += 1;
            }
        }
        let v = &mut img[vm..vm + 512];
        v[..4].copy_from_slice(b"VMDB");
        v[4..8].copy_from_slice(&(slot as u32).to_be_bytes());
        v[8..12].copy_from_slice(&128u32.to_be_bytes());
        v[12..16].copy_from_slice(&512u32.to_be_bytes());
        v[0x10..0x12].copy_from_slice(&1u16.to_be_bytes());
        v[0x12..0x14].copy_from_slice(&4u16.to_be_bytes());
        v[0x14..0x16].copy_from_slice(&10u16.to_be_bytes());
        img
    }

    fn sample() -> Vec<u8> {
        let other = [0xAAu8; 16];
        let recs = vec![
            disk3(1, "Disk1", OWN_GUID),
            disk4(2, "Disk2", other),
            // Volume1 simple (E:), 64 sectors from LBA 63+100
            vol(10, "Volume1", 64, Some("E:")),
            comp(11, "Volume1-01", 2, 1, 10, 0),
            part(12, "Disk1-01", 100, 0, 64, 11, 1, 0),
            // Volume2 spanned, part 2 lies before part 1
            vol(20, "Volume2", 64, None),
            comp(21, "Volume2-01", 2, 2, 20, 0),
            // long name: record spread over three VBLKs
            part(22, &"Disk1-02-".repeat(28), 300, 0, 32, 21, 1, 0),
            part(23, "Disk1-03", 200, 32, 32, 21, 1, 0),
            // Volume3 striped across two disks
            vol(30, "Volume3", 64, None),
            comp(31, "Volume3-01", 1, 2, 30, 16),
            part(32, "Disk1-04", 400, 0, 32, 31, 1, 0),
            part(33, "Disk2-01", 0, 0, 32, 31, 2, 1),
            // Volume4 mirrored: plex 1 on Disk2, plex 2 here
            vol(40, "Volume4", 32, Some("G:")),
            comp(41, "Volume4-01", 2, 1, 40, 0),
            part(42, "Disk2-02", 100, 0, 32, 41, 2, 0),
            comp(43, "Volume4-02", 2, 1, 40, 0),
            part(44, "Disk1-05", 500, 0, 32, 43, 1, 0),
        ];
        let mut img = disk(4096, &recs);
        for (lba, tag) in [(163u64, 1u8), (263, 3), (363, 2), (563, 4)] {
            let o = (lba * SECTOR) as usize;
            img[o..o + 512].fill(tag);
        }
        img
    }

    fn run(img: Vec<u8>) -> Result<Option<Assembled>> {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        assemble(&dev, &[])
    }

    #[test]
    fn simple_spanned_mirror_and_striped_warning() {
        let a = run(sample()).unwrap().unwrap();
        let names: Vec<_> = a.volumes.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, vec!["E", "Volume2", "G"]);
        assert_eq!(a.warnings.len(), 1, "{:?}", a.warnings);
        assert!(
            a.warnings[0].contains("Volume3") && a.warnings[0].contains("Disk2"),
            "{:?}",
            a.warnings
        );
        let e = &a.volumes[0];
        assert_eq!(e.start, Some(163 * 512));
        assert_eq!(e.dev.size(), 64 * 512);
        let mut b = [0u8; 1];
        e.dev.read_exact_at(0, &mut b).unwrap();
        assert_eq!(b[0], 1);
        let v2 = &a.volumes[1];
        assert_eq!(v2.start, None);
        v2.dev.read_exact_at(0, &mut b).unwrap();
        assert_eq!(b[0], 2);
        v2.dev.read_exact_at(32 * 512, &mut b).unwrap();
        assert_eq!(b[0], 3);
        a.volumes[2].dev.read_exact_at(0, &mut b).unwrap();
        assert_eq!(b[0], 4);
    }

    /// GUID text in GPT byte order (first three fields little endian).
    fn guid_bytes(s: &str) -> [u8; 16] {
        let h: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&norm_guid(s)[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let mut g = [0u8; 16];
        g[..4].copy_from_slice(&[h[3], h[2], h[1], h[0]]);
        g[4..6].copy_from_slice(&[h[5], h[4]]);
        g[6..8].copy_from_slice(&[h[7], h[6]]);
        g[8..].copy_from_slice(&h[8..]);
        g
    }

    /// Dynamic GPT disk: PRIVHEAD in the last sector of the partition "LDM metadata",
    /// plus an ordinary partition that appears as `p1`.
    #[test]
    fn gpt_dynamic_disk() {
        let total = 4096u64;
        let mut img = sample();
        let ph: Vec<u8> = img[6 * 512..7 * 512].to_vec();
        img[..34 * 512].fill(0);
        let cs = total - 2048;
        img[((total - 1) * 512) as usize..].copy_from_slice(&ph);
        img[446 + 4] = 0xEE;
        img[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        img[446 + 12..446 + 16].copy_from_slice(&((total - 1) as u32).to_le_bytes());
        img[510] = 0x55;
        img[511] = 0xAA;
        let mut entries = vec![0u8; 128 * 128];
        for (i, (ty, first, last)) in [
            ("C12A7328-F81F-11D2-BA4B-00A0C93EC93B", 34u64, 62u64),
            (GUID_LDM_META, cs, total - 1),
            (GUID_LDM_DATA, 63, cs - 1),
        ]
        .iter()
        .enumerate()
        {
            let e = &mut entries[i * 128..(i + 1) * 128];
            e[..16].copy_from_slice(&guid_bytes(ty));
            e[16] = i as u8 + 1;
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&last.to_le_bytes());
        }
        img[1024..1024 + entries.len()].copy_from_slice(&entries);
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        let mut c = flate2::Crc::new();
        c.update(&entries);
        h[88..92].copy_from_slice(&c.sum().to_le_bytes());
        let mut c = flate2::Crc::new();
        c.update(&h);
        h[16..20].copy_from_slice(&c.sum().to_le_bytes());
        img[512..604].copy_from_slice(&h);
        let a = run(img).unwrap().unwrap();
        let names: Vec<_> = a.volumes.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, vec!["E", "Volume2", "G", "p1"]);
        assert_eq!(a.volumes[3].start, Some(34 * 512));
        let mut b = [0u8; 1];
        a.volumes[0].dev.read_exact_at(0, &mut b).unwrap();
        assert_eq!(b[0], 1);
    }

    #[test]
    fn not_ldm_and_hostile() {
        assert!(run(vec![0u8; 8192]).unwrap().is_none());
        let img = sample();
        let db = (4096 - 2048) * 512;
        let mut seed = 3u32;
        for _ in 0..400 {
            let mut m = img.clone();
            for _ in 0..6 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let i = db + (seed as usize >> 4) % (20 * 512);
                m[i] ^= 1 << (seed % 8);
            }
            if seed.is_multiple_of(3) {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let i = 6 * 512 + (seed as usize >> 4) % 512;
                m[i] ^= 0xFF;
            }
            if let Ok(Some(a)) = run(m) {
                for v in a.volumes {
                    let mut b = [0u8; 512];
                    let _ = v.dev.read_at(0, &mut b);
                }
            }
        }
        for cut in (0..img.len()).step_by(4099) {
            let _ = run(img[..cut].to_vec());
        }
    }
}
