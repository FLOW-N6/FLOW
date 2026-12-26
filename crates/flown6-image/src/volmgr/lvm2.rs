//! LVM2: label `LABELONE`/`LVM2 001` in one of sectors 0–3, PV header (UUID, data and
//! metadata areas), metadata area with header (` LVM2 x[5A%r0N*>`) and ring buffer, inside it
//! the volume group as text in the LVM configuration format (newest version = highest `seqno`).
//!
//! Supported: linear and striped segments (also several stripes on this PV),
//! `mirror`/`raid1` (one complete leg on this PV is enough; data offset from the
//! dm-raid superblock in the `_rmeta` LV), `raid0`/`raid0_meta`, `zero`, thin LVs (B-tree of the
//! thin metadata, see `thin.rs`) and old COW snapshots (exception table in the COW LV).
//! Not supported (warning): RAID 4/5/6/10, `cache`, `writecache`, `vdo`, `integrity`.
//! LVs with extents on other PVs are left out and reported.
//!
//! Deleted LVs: the ring buffer often contains older versions of the metadata. A visible,
//! purely linear/striped LV that only occurs in an older version (LV UUID unknown
//! today) is returned as `<vg>-<lv>-deleted-seq<N>` (N = newest version with the LV),
//! but only if all its extents lie on this PV and belong to no LV today – otherwise
//! the data would already be overwritten or belong to something else.
//!
//! Format knowledge: LVM2 source documentation (`doc/lvm2-raid.txt`, description of the
//! on-disk format in `lib/format_text/layout.h` read as a format description), Linux kernel
//! documentation on dm-raid, dm-snapshot and dm-thin (`Documentation/admin-guide/device-mapper/`).
//! No code taken over.

pub(super) mod map;
mod text;
mod thin;

use self::map::{MAX_SEGMENTS, MapDevice, Segment, Target};
use self::text::{Section, Value};
use super::{Assembled, Volume};
use crate::fs::util::{le32, le64};
use crate::{BlockDevice, ImageError, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const SECTOR: u64 = 512;
const MDA_MAGIC: &[u8; 16] = b" LVM2 x[5A%r0N*>";
const MDA_HEADER: u64 = 512;
const INITIAL_CRC: u32 = 0xf597_a6cf;
/// Largest metadata text or ring buffer that is read.
const MAX_TEXT: u64 = 64 << 20;
/// Maximum number of older metadata versions searched for deleted LVs.
const MAX_OLD_VERSIONS: usize = 256;
/// Nesting of sub-LVs (thin → pool → tdata → …).
const MAX_LV_DEPTH: usize = 8;
const FMT: &str = "lvm2";

/// CRC of the LVM metadata: CRC-32 (polynomial 0xEDB88320) with initial value 0xf597a6cf, without
/// final inversion.
fn lvm_crc(data: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new_with_initial(!INITIAL_CRC);
    h.update(data);
    !h.finalize()
}

struct Label {
    uuid: String,
    mdas: Vec<(u64, u64)>,
}

/// Searches the label in sectors 0–3.
fn find_label(head: &[u8]) -> Option<Label> {
    for i in 0..4usize {
        let Some(s) = head.get(i * 512..i * 512 + 512) else {
            break;
        };
        if &s[..8] != b"LABELONE" || &s[24..32] != b"LVM2 001" {
            continue;
        }
        if le64(s, 8) != i as u64 || lvm_crc(&s[20..]) != le32(s, 16) {
            continue;
        }
        let off = le32(s, 20) as usize;
        let Some(pvh) = s.get(off..) else { continue };
        if pvh.len() < 48 {
            continue;
        }
        let uuid = String::from_utf8_lossy(&pvh[..32]).into_owned();
        // Data areas, then metadata areas; each list ends with (0, 0).
        let mut pos = 40;
        let mut lists: [Vec<(u64, u64)>; 2] = [Vec::new(), Vec::new()];
        for list in &mut lists {
            loop {
                if pos + 16 > pvh.len() {
                    break;
                }
                let (o, l) = (le64(pvh, pos), le64(pvh, pos + 8));
                pos += 16;
                if o == 0 && l == 0 {
                    break;
                }
                list.push((o, l));
            }
        }
        let [_, mdas] = lists;
        return Some(Label { uuid, mdas });
    }
    None
}

/// A metadata version that was read.
struct Meta {
    seqno: u64,
    vgname: String,
    root: Section,
}

fn parse_meta(text: &[u8]) -> Option<Meta> {
    let root = text::parse(text)?;
    let (vgname, seqno) = {
        let (name, vg) = root.sections().next()?;
        vg.sect("physical_volumes")?;
        (name.to_string(), vg.u64("seqno")?)
    };
    Some(Meta {
        seqno,
        vgname,
        root,
    })
}

impl Meta {
    fn vg(&self) -> Option<&Section> {
        self.root.sect(&self.vgname)
    }
}

/// Content of a metadata area: current version and older ones from the ring buffer.
struct Mda {
    current: Option<Meta>,
    ring: Vec<u8>,
}

fn read_mda(
    dev: &dyn BlockDevice,
    start: u64,
    size: u64,
    warnings: &mut Vec<String>,
) -> Result<Mda> {
    let mut h = vec![0u8; MDA_HEADER as usize];
    if start.saturating_add(MDA_HEADER) > dev.size() {
        return Err(ImageError::corrupt(FMT, "metadata area outside the device"));
    }
    dev.read_exact_at(start, &mut h)?;
    if &h[4..20] != MDA_MAGIC {
        return Err(ImageError::corrupt(
            FMT,
            format!("metadata area at {start}: magic missing"),
        ));
    }
    if lvm_crc(&h[4..]) != le32(&h, 0) {
        warnings.push(format!(
            "LVM2: checksum of the metadata area header at offset {start} does not match"
        ));
    }
    let msize = le64(&h, 32);
    if msize <= MDA_HEADER
        || msize > size.max(MDA_HEADER + 1)
        || start.saturating_add(msize) > dev.size()
    {
        return Err(ImageError::corrupt(
            FMT,
            "size of the metadata area implausible",
        ));
    }
    // Read the ring buffer (without header) completely: for the current and older versions.
    let ring_len = (msize - MDA_HEADER).min(MAX_TEXT);
    let mut ring = vec![0u8; ring_len as usize];
    dev.read_exact_at(start + MDA_HEADER, &mut ring)?;
    let mut current = None;
    let mut pos = 40;
    while pos + 24 <= h.len() {
        let (off, len, crc, flags) = (
            le64(&h, pos),
            le64(&h, pos + 8),
            le32(&h, pos + 16),
            le32(&h, pos + 20),
        );
        pos += 24;
        if off == 0 && len == 0 {
            break;
        }
        if flags & 1 != 0 {
            continue; // RAW_LOCN_IGNORED
        }
        let Some(text) = ring_text(&ring, off, len) else {
            warnings.push(format!(
                "LVM2: metadata text at offset {off} outside the ring buffer"
            ));
            continue;
        };
        if lvm_crc(&text) != crc {
            warnings.push(format!(
                "LVM2: checksum of the metadata text at offset {off} does not match"
            ));
        }
        if let Some(m) = parse_meta(&text) {
            current = Some(m);
            break;
        }
    }
    Ok(Mda { current, ring })
}

/// Text from `off` (relative to the area start, i.e. ≥ 512) with wrap-around at the buffer end.
fn ring_text(ring: &[u8], off: u64, len: u64) -> Option<Vec<u8>> {
    let r = usize::try_from(off.checked_sub(MDA_HEADER)?).ok()?;
    let len = usize::try_from(len).ok()?;
    if r >= ring.len() || len > ring.len() {
        return None;
    }
    let first = len.min(ring.len() - r);
    let mut v = ring[r..r + first].to_vec();
    v.extend_from_slice(&ring[..len - first]);
    Some(v)
}

/// Older metadata versions in the ring buffer: texts start at sector boundaries with `<vg> {`.
fn old_versions(ring: &[u8], vgname: &str, below: u64) -> Vec<Meta> {
    let pat = format!("{vgname} {{");
    let mut out: Vec<Meta> = Vec::new();
    let mut seen = HashSet::new();
    // Every candidate copies and parses its text (up to the whole ring): bound the attempts, not
    // only the hits, so that a ring full of `<vg> {` without valid text stays cheap.
    let mut attempts = 0usize;
    for p in (0..ring.len()).step_by(SECTOR as usize) {
        if out.len() >= MAX_OLD_VERSIONS || attempts >= 4 * MAX_OLD_VERSIONS {
            break;
        }
        if !ring[p..].starts_with(pat.as_bytes()) {
            continue;
        }
        attempts += 1;
        // Text up to the NUL, parsed in place; only a text that wraps around the end of the
        // ring is copied. A text without any NUL is not complete metadata and is skipped
        // (instead of copying the whole ring per attempt).
        let text: std::borrow::Cow<[u8]> = match ring[p..].iter().position(|b| *b == 0) {
            Some(n) => ring[p..p + n].into(),
            None => match ring[..p].iter().position(|b| *b == 0) {
                Some(n) => [&ring[p..], &ring[..n]].concat().into(),
                None => continue,
            },
        };
        if let Some(m) = parse_meta(&text)
            && m.vgname == vgname
            && m.seqno < below
            && seen.insert(m.seqno)
        {
            out.push(m);
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.seqno));
    out
}

pub(crate) fn assemble(dev: &Arc<dyn BlockDevice>, head: &[u8]) -> Result<Option<Assembled>> {
    let Some(label) = find_label(head) else {
        return Ok(None);
    };
    let mut warnings = Vec::new();
    if label.mdas.is_empty() {
        warnings.push(format!(
            "LVM2: PV {} has no metadata area (--metadatacopies 0); layout of the volume group \
             only known with a further PV",
            fmt_uuid(&label.uuid)
        ));
        return Ok(Some(Assembled {
            scheme: FMT,
            volumes: Vec::new(),
            warnings,
        }));
    }
    let mut best: Option<Meta> = None;
    let mut rings = Vec::new();
    let mut first_err = None;
    for (start, size) in &label.mdas {
        match read_mda(dev.as_ref(), *start, *size, &mut warnings) {
            Ok(m) => {
                rings.push(m.ring);
                if let Some(c) = m.current
                    && best.as_ref().is_none_or(|b| c.seqno > b.seqno)
                {
                    best = Some(c);
                }
            }
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let Some(meta) = best else {
        if rings.iter().any(|r| r.iter().all(|b| *b == 0)) {
            // Freshly created PV without a volume group.
            warnings.push(format!(
                "LVM2: PV {} belongs to no volume group",
                fmt_uuid(&label.uuid)
            ));
            return Ok(Some(Assembled {
                scheme: FMT,
                volumes: Vec::new(),
                warnings,
            }));
        }
        return Err(first_err.unwrap_or_else(|| ImageError::corrupt(FMT, "no readable metadata")));
    };
    let mut volumes = Vec::new();
    let Some(vg) = meta.vg() else {
        return Err(ImageError::corrupt(FMT, "volume group missing"));
    };
    let mut ctx = Ctx::new(&meta.vgname, vg, dev, &label.uuid)?;
    for (lvname, lv) in vg
        .sect("logical_volumes")
        .map(|s| s.sections().collect::<Vec<_>>())
        .unwrap_or_default()
    {
        if !lv.has_flag("status", "VISIBLE") || Ctx::is_pool(lv) {
            continue;
        }
        let shown = display_name(lvname, lv);
        match ctx.build(lvname) {
            Ok(b) => volumes.push(Volume {
                name: format!("{}-{shown}", meta.vgname),
                dev: b.dev,
                start: b.start,
            }),
            Err(why) => warnings.push(format!(
                "LVM2 {}: LV \"{shown}\" left out – {why}",
                meta.vgname
            )),
        }
    }

    if ctx.beyond > 0 {
        warnings.push(format!(
            "LVM2 {}: {} bytes of the logical volumes lie beyond the end of the image (truncated) and read as zeros",
            meta.vgname, ctx.beyond
        ));
    }

    for (pool, bytes) in &ctx.thin_lost {
        warnings.push(format!(
            "LVM2 {}: thin metadata of pool \"{pool}\" damaged, {bytes} bytes of a thin LV are not readable",
            meta.vgname
        ));
    }

    // Deleted LVs from older versions in the ring buffer.
    let current_ids: HashSet<String> = lv_ids(vg);
    let used = ctx.used_extents();
    let mut done: HashSet<String> = HashSet::new();
    let mut olds: Vec<Meta> = Vec::new();
    for r in &rings {
        for m in old_versions(r, &meta.vgname, meta.seqno) {
            if !olds.iter().any(|o| o.seqno == m.seqno) {
                olds.push(m);
            }
        }
    }
    olds.sort_by_key(|m| std::cmp::Reverse(m.seqno));
    for old in &olds {
        let Some(ovg) = old.vg() else { continue };
        let Ok(mut octx) = Ctx::new(&old.vgname, ovg, dev, &label.uuid) else {
            continue;
        };
        if octx.ext != ctx.ext || octx.pe_start != ctx.pe_start {
            continue;
        }
        let Some(lvs) = ovg.sect("logical_volumes") else {
            continue;
        };
        for (lvname, lv) in lvs.sections() {
            let Some(id) = lv.str("id") else { continue };
            if current_ids.contains(id)
                || !lv.has_flag("status", "VISIBLE")
                || !done.insert(id.to_string())
            {
                continue;
            }
            let Some(ranges) = octx.own_ranges(lv) else {
                continue;
            };
            if ranges
                .iter()
                .any(|r| used.iter().any(|u| r.0 < u.1 && u.0 < r.1))
            {
                continue;
            }
            if let Ok(b) = octx.build(lvname) {
                volumes.push(Volume {
                    name: format!("{}-{lvname}-deleted-seq{}", old.vgname, old.seqno),
                    dev: b.dev,
                    start: b.start,
                });
            }
        }
    }
    Ok(Some(Assembled {
        scheme: FMT,
        volumes,
        warnings,
    }))
}

fn lv_ids(vg: &Section) -> HashSet<String> {
    vg.sect("logical_volumes")
        .map(|s| {
            s.sections()
                .filter_map(|(_, lv)| lv.str("id").map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// UUID in the usual format 6-4-4-4-4-4-6.
fn fmt_uuid(u: &str) -> String {
    if u.len() != 32 || !u.is_ascii() {
        return u.to_string();
    }
    let parts = [6, 4, 4, 4, 4, 4, 6];
    let mut out = String::new();
    let mut p = 0;
    for (i, l) in parts.iter().enumerate() {
        if i > 0 {
            out.push('-');
        }
        out.push_str(&u[p..p + l]);
        p += l;
    }
    out
}

#[derive(Clone)]
struct Built {
    dev: Arc<dyn BlockDevice>,
    start: Option<u64>,
}

/// Layout of the LVs of a metadata version.
struct Ctx<'a> {
    vg: &'a Section,
    /// Bytes per extent.
    ext: u64,
    pv: Arc<dyn BlockDevice>,
    /// Name of this PV in the metadata (`pv0`).
    own: String,
    /// Byte offset of extent 0 on this PV.
    pe_start: u64,
    cache: HashMap<String, std::result::Result<Built, String>>,
    stack: Vec<String>,
    /// Bytes of the LVs built so far past the end of this PV (truncated image).
    beyond: u64,
    /// Bytes of the thin LVs built so far whose mapping is lost, per pool.
    thin_lost: Vec<(String, u64)>,
}

type R<T> = std::result::Result<T, String>;
/// Source device and start offset of an area.
type Area = (Arc<dyn BlockDevice>, u64);

impl<'a> Ctx<'a> {
    fn new(
        vgname: &str,
        vg: &'a Section,
        pv: &Arc<dyn BlockDevice>,
        uuid: &str,
    ) -> Result<Ctx<'a>> {
        let ext = vg
            .u64("extent_size")
            .and_then(|e| e.checked_mul(SECTOR))
            .filter(|e| *e > 0)
            .ok_or_else(|| ImageError::corrupt(FMT, "extent_size missing or 0"))?;
        let pvs = vg
            .sect("physical_volumes")
            .ok_or_else(|| ImageError::corrupt(FMT, "physical_volumes missing"))?;
        let (own, sec) = pvs
            .sections()
            .find(|(_, p)| p.str("id").is_some_and(|id| id.replace('-', "") == uuid))
            .ok_or_else(|| {
                ImageError::corrupt(
                    FMT,
                    format!(
                        "PV {} missing in the metadata of VG {vgname}",
                        fmt_uuid(uuid)
                    ),
                )
            })?;
        let pe_start = sec
            .u64("pe_start")
            .and_then(|s| s.checked_mul(SECTOR))
            .ok_or_else(|| ImageError::corrupt(FMT, "pe_start missing"))?;
        Ok(Ctx {
            vg,
            ext,
            pv: pv.clone(),
            own: own.to_string(),
            pe_start,
            cache: HashMap::new(),
            stack: Vec::new(),
            beyond: 0,
            thin_lost: Vec::new(),
        })
    }

    fn lv(&self, name: &str) -> Option<&'a Section> {
        self.vg.sect("logical_volumes")?.sect(name)
    }

    fn is_pool(lv: &Section) -> bool {
        segments(lv).iter().any(|(_, s)| {
            matches!(
                s.str("type"),
                Some("thin-pool" | "cache-pool" | "vdo-pool" | "writecache-pool")
            )
        })
    }

    fn pv_desc(&self, name: &str) -> String {
        let uuid = self
            .vg
            .sect("physical_volumes")
            .and_then(|p| p.sect(name))
            .and_then(|p| p.str("id"))
            .unwrap_or("?");
        format!("PV {name} (UUID {uuid}) is not in this image")
    }

    fn build(&mut self, name: &str) -> R<Built> {
        if let Some(r) = self.cache.get(name) {
            return r.clone();
        }
        if self.stack.iter().any(|s| s == name) {
            return Err(format!("cyclic reference to LV \"{name}\""));
        }
        if self.stack.len() >= MAX_LV_DEPTH {
            return Err("LVs nested too deeply".into());
        }
        self.stack.push(name.to_string());
        let r = self.build_inner(name);
        self.stack.pop();
        self.cache.insert(name.to_string(), r.clone());
        r
    }

    fn build_inner(&mut self, name: &str) -> R<Built> {
        let lv = self
            .lv(name)
            .ok_or_else(|| format!("LV \"{name}\" missing in the metadata"))?;
        // Old snapshot: a visible helper LV (`snapshot0`) with segment `snapshot` refers
        // to the origin and the COW LV.
        if let Some(seg) = snapshot_segment(lv) {
            let origin = seg.str("origin").ok_or("snapshot without origin")?;
            let cow_name = seg.str("cow_store").ok_or("snapshot without cow_store")?;
            let cow = self
                .build(cow_name)
                .map_err(|e| format!("COW LV \"{cow_name}\": {e}"))?;
            return self.snapshot(cow.dev, origin, seg.u64("chunk_size").unwrap_or(0));
        }
        self.plain(lv)
    }

    /// An LV from its segments (without snapshot mapping).
    fn plain(&mut self, lv: &Section) -> R<Built> {
        let size = self.lv_size(lv)?;
        let mut segs = Vec::new();
        for (sname, seg) in segments(lv) {
            let start = seg
                .u64("start_extent")
                .and_then(|s| s.checked_mul(self.ext))
                .ok_or_else(|| format!("{sname}: start_extent missing"))?;
            let len = seg
                .u64("extent_count")
                .and_then(|s| s.checked_mul(self.ext))
                .ok_or_else(|| format!("{sname}: extent_count missing"))?;
            let mut more = self.segment(seg, start, len)?;
            if segs.len() + more.len() > MAX_SEGMENTS {
                return Err("too many segments".into());
            }
            segs.append(&mut more);
        }
        let m = MapDevice::new(segs, size);
        self.beyond = self.beyond.saturating_add(m.beyond_end());
        let start = m.contiguous_on(&self.pv);
        Ok(Built {
            dev: Arc::new(m),
            start,
        })
    }

    fn lv_size(&self, lv: &Section) -> R<u64> {
        let mut size = 0u64;
        for (_, seg) in segments(lv) {
            let end = seg
                .u64("start_extent")
                .zip(seg.u64("extent_count"))
                .and_then(|(s, c)| s.checked_add(c))
                .and_then(|e| e.checked_mul(self.ext))
                .ok_or("segment boundaries missing or implausible")?;
            size = size.max(end);
        }
        if size == 0 {
            return Err("LV without segments".into());
        }
        Ok(size)
    }

    /// An area (`stripes`/`mirrors`/`raids`): PV name or LV name plus start extent.
    fn area(&mut self, name: &str, le: u64) -> R<Area> {
        let off = le.checked_mul(self.ext).ok_or("extent offset too large")?;
        let is_pv = self
            .vg
            .sect("physical_volumes")
            .and_then(|p| p.sect(name))
            .is_some();
        if is_pv {
            if name != self.own {
                return Err(self.pv_desc(name));
            }
            let at = self.pe_start.checked_add(off).ok_or("offset overflow")?;
            return Ok((self.pv.clone(), at));
        }
        let b = self
            .build(name)
            .map_err(|e| format!("sub-LV \"{name}\": {e}"))?;
        Ok((b.dev, off))
    }

    fn segment(&mut self, seg: &Section, start: u64, len: u64) -> R<Vec<Segment>> {
        let ty = seg.str("type").unwrap_or("");
        let one = |target| Ok(vec![Segment { start, len, target }]);
        match ty {
            "striped" => {
                let pairs = pairs(seg.arr("stripes").ok_or("stripes missing")?)?;
                let count = pairs.len() as u64;
                if count == 0 || seg.u64("stripe_count").is_some_and(|c| c != count) {
                    return Err("stripe_count does not match stripes".into());
                }
                let mut areas = Vec::new();
                for (n, le) in &pairs {
                    areas.push(self.area(n, *le)?);
                }
                if count == 1 {
                    let (dev, off) = areas.remove(0);
                    return one(Target::Linear { dev, off });
                }
                let chunk = seg
                    .u64("stripe_size")
                    .and_then(|s| s.checked_mul(SECTOR))
                    .filter(|c| *c > 0)
                    .ok_or("stripe_size missing")?;
                one(Target::Striped { areas, chunk })
            }
            "mirror" => {
                let legs = pairs(seg.arr("mirrors").ok_or("mirrors missing")?)?;
                let mut why = Vec::new();
                for (n, le) in &legs {
                    match self.area(n, *le) {
                        Ok((dev, off)) => return one(Target::Linear { dev, off }),
                        Err(e) => why.push(e),
                    }
                }
                Err(format!("no mirror leg readable: {}", why.join("; ")))
            }
            "raid1" | "raid10" | "raid0" | "raid0_meta" => self.raid(ty, seg, start, len),
            "thin" => self.thin(seg, start, len),
            "zero" | "error" => one(Target::Zero),
            "snapshot" => Err("snapshot helper LV".into()),
            t if t.starts_with("raid") => Err(format!(
                "RAID type \"{t}\" not supported (parity across several PVs cannot be reconstructed from one image)"
            )),
            t => Err(format!("segment type \"{t}\" not supported")),
        }
    }

    /// Images (`_rimage_N`) with data offset from the metadata LVs (`_rmeta_N`).
    fn raid_images(&mut self, ty: &str, seg: &Section) -> R<Vec<R<Area>>> {
        let names: Vec<&str> = seg
            .arr("raids")
            .ok_or("raids missing")?
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let with_meta = ty != "raid0";
        let list: Vec<(Option<&str>, &str)> = if with_meta {
            if !names.len().is_multiple_of(2) {
                return Err("raids: odd count".into());
            }
            names.chunks(2).map(|c| (Some(c[0]), c[1])).collect()
        } else {
            names.iter().map(|n| (None, *n)).collect()
        };
        if list.is_empty() || list.len() > 64 {
            return Err("raids: implausible count".into());
        }
        let mut out = Vec::new();
        for (meta, image) in list {
            let r = self.area(image, 0).and_then(|(dev, _)| {
                let off = match meta {
                    Some(m) => self.raid_data_offset(m)?,
                    None => 0,
                };
                Ok((dev, off))
            });
            out.push(r);
        }
        Ok(out)
    }

    /// Data offset from the dm-raid superblock (magic `DmRd`, from version 1.9.0 with
    /// `data_offset` at byte 96). Without a readable superblock 0.
    fn raid_data_offset(&mut self, meta: &str) -> R<u64> {
        let Ok((dev, _)) = self.area(meta, 0) else {
            return Ok(0);
        };
        let mut sb = [0u8; 512];
        if dev.read_exact_at(0, &mut sb).is_err() || le32(&sb, 0) != 0x6452_6D44 {
            return Ok(0);
        }
        if le32(&sb, 4) & 1 == 0 {
            return Ok(0);
        }
        le64(&sb, 96)
            .checked_mul(SECTOR)
            .ok_or_else(|| "data_offset too large".into())
    }

    fn raid(&mut self, ty: &str, seg: &Section, start: u64, len: u64) -> R<Vec<Segment>> {
        let images = self.raid_images(ty, seg)?;
        let n = images.len() as u64;
        match ty {
            // raid10 with two images is a mirror.
            "raid1" | "raid10" if ty == "raid1" || n == 2 => {
                let mut why = Vec::new();
                for r in images {
                    match r {
                        Ok((dev, off)) => {
                            let off = off.checked_add(start).ok_or("offset overflow")?;
                            return Ok(vec![Segment {
                                start,
                                len,
                                target: Target::Linear { dev, off },
                            }]);
                        }
                        Err(e) => why.push(e),
                    }
                }
                Err(format!("no RAID 1 image readable: {}", why.join("; ")))
            }
            "raid0" | "raid0_meta" => {
                let chunk = seg
                    .u64("stripe_size")
                    .and_then(|s| s.checked_mul(SECTOR))
                    .filter(|c| *c > 0)
                    .ok_or("stripe_size missing")?;
                let row = start / n;
                let mut areas = Vec::new();
                let mut missing = 0;
                let mut why = String::new();
                for r in images {
                    match r {
                        Ok((dev, off)) => areas.push((dev, off.saturating_add(row))),
                        Err(e) => {
                            missing += 1;
                            why = e;
                        }
                    }
                }
                if missing > 0 {
                    return Err(format!("RAID 0: {missing} of {n} images missing ({why})"));
                }
                Ok(vec![Segment {
                    start,
                    len,
                    target: Target::Striped { areas, chunk },
                }])
            }
            _ => Err(format!("RAID type \"{ty}\" with {n} images not supported")),
        }
    }

    fn thin(&mut self, seg: &Section, start: u64, len: u64) -> R<Vec<Segment>> {
        let pool = seg.str("thin_pool").ok_or("thin_pool missing")?;
        let dev_id = seg.u64("device_id").ok_or("device_id missing")?;
        let plv = self.lv(pool).ok_or("thin pool missing")?;
        let pseg = segments(plv)
            .into_iter()
            .map(|(_, s)| s)
            .find(|s| s.str("type") == Some("thin-pool"))
            .ok_or("thin pool without thin-pool segment")?;
        let meta_name = pseg.str("metadata").ok_or("thin pool without metadata")?;
        let data_name = pseg.str("pool").ok_or("thin pool without pool")?;
        let meta = self
            .build(meta_name)
            .map_err(|e| format!("thin metadata: {e}"))?;
        let data = self
            .build(data_name)
            .map_err(|e| format!("thin data: {e}"))?;
        let m = thin::read(meta.dev.as_ref(), dev_id, MAX_SEGMENTS).map_err(|e| e.to_string())?;
        let bs = m
            .block_sectors
            .checked_mul(SECTOR)
            .ok_or("block size too large")?;
        let mut out: Vec<Segment> = Vec::new();
        let mut run: Option<(u64, u64, u64)> = None; // (virtual, physical, count)
        let flush = |r: (u64, u64, u64), out: &mut Vec<Segment>| -> R<()> {
            let (v, p, c) = r;
            let vs = v.checked_mul(bs).ok_or("offset overflow")?;
            if vs >= len {
                return Ok(());
            }
            out.push(Segment {
                start: start.checked_add(vs).ok_or("offset overflow")?,
                len: c.saturating_mul(bs).min(len - vs),
                target: Target::Linear {
                    dev: data.dev.clone(),
                    off: p.checked_mul(bs).ok_or("offset overflow")?,
                },
            });
            Ok(())
        };
        for (v, p) in m.mappings {
            run = match run {
                Some((rv, rp, c)) if rv + c == v && rp.checked_add(c) == Some(p) => {
                    Some((rv, rp, c + 1))
                }
                Some(r) => {
                    flush(r, &mut out)?;
                    Some((v, p, 1))
                }
                None => Some((v, p, 1)),
            };
        }
        if let Some(r) = run {
            flush(r, &mut out)?;
        }
        let mut lost = 0u64;
        for (from, to) in m.lost {
            let from = from.saturating_mul(bs).min(len);
            let part = to.saturating_mul(bs).min(len) - from;
            if part > 0 {
                lost = lost.saturating_add(part);
                out.push(Segment {
                    start: start.checked_add(from).ok_or("offset overflow")?,
                    len: part,
                    target: Target::Lost,
                });
            }
        }
        if lost > 0 {
            self.thin_lost.push((pool.to_string(), lost));
        }
        Ok(out)
    }

    /// Old COW snapshot: header `SnAp` in chunk 0, then areas of one chunk each with
    /// exceptions (old chunk, new chunk; 2 × u64 LE each), followed by their data chunks.
    fn snapshot(&mut self, cow: Arc<dyn BlockDevice>, origin: &str, chunk_meta: u64) -> R<Built> {
        let o = self
            .build(origin)
            .map_err(|e| format!("origin \"{origin}\": {e}"))?;
        let mut h = [0u8; 16];
        cow.read_exact_at(0, &mut h)
            .map_err(|e| format!("COW header: {e}"))?;
        if le32(&h, 0) != 0x7041_6e53 {
            return Err("COW header without magic".into());
        }
        if le32(&h, 4) == 0 {
            return Err("snapshot is invalid (overflowed or dropped)".into());
        }
        let chunk_sectors = u64::from(le32(&h, 12));
        if chunk_sectors == 0
            || (chunk_meta != 0 && chunk_meta != chunk_sectors)
            || chunk_sectors > 1024 * 2
        {
            return Err("chunk size of the snapshot implausible".into());
        }
        let cb = chunk_sectors * SECTOR;
        let per_area = cb / 16;
        let total_chunks = cow.size() / cb;
        let mut ex: Vec<(u64, u64)> = Vec::new();
        let mut area = 0u64;
        'areas: loop {
            let ch = area
                .checked_mul(per_area + 1)
                .and_then(|v| v.checked_add(1))
                .ok_or("overflow")?;
            if ch >= total_chunks {
                break;
            }
            let mut buf = vec![0u8; cb as usize];
            cow.read_exact_at(ch * cb, &mut buf)
                .map_err(|e| format!("COW area: {e}"))?;
            for e in buf.as_chunks::<16>().0 {
                let (old, new) = (le64(e, 0), le64(e, 8));
                if new == 0 {
                    break 'areas;
                }
                if new >= total_chunks || ex.len() as u64 >= total_chunks {
                    return Err("COW exception points outside the COW LV".into());
                }
                ex.push((old, new));
            }
            area += 1;
        }
        let size = o.dev.size();
        ex.sort_by_key(|e| e.0);
        ex.dedup_by_key(|e| e.0);
        let mut segs = Vec::with_capacity(ex.len() * 2 + 1);
        let mut pos = 0u64;
        for (old, new) in ex {
            let Some(s) = old.checked_mul(cb).filter(|s| *s < size) else {
                break;
            };
            if s > pos {
                segs.push(Segment {
                    start: pos,
                    len: s - pos,
                    target: Target::Linear {
                        dev: o.dev.clone(),
                        off: pos,
                    },
                });
            }
            segs.push(Segment {
                start: s,
                len: cb,
                target: Target::Linear {
                    dev: cow.clone(),
                    off: new * cb,
                },
            });
            pos = s + cb;
        }
        if pos < size {
            segs.push(Segment {
                start: pos,
                len: size - pos,
                target: Target::Linear {
                    dev: o.dev.clone(),
                    off: pos,
                },
            });
        }
        Ok(Built {
            dev: Arc::new(MapDevice::new(segs, size)),
            start: None,
        })
    }

    /// Extent ranges on this PV that belong to some LV today.
    fn used_extents(&self) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        if let Some(lvs) = self.vg.sect("logical_volumes") {
            for (_, lv) in lvs.sections() {
                out.extend(self.pv_ranges(lv, false).unwrap_or_default());
            }
        }
        out
    }

    /// Extent ranges of a purely linear/striped LV, only if all of them lie on this PV.
    fn own_ranges(&self, lv: &Section) -> Option<Vec<(u64, u64)>> {
        self.pv_ranges(lv, true)
    }

    fn pv_ranges(&self, lv: &Section, strict: bool) -> Option<Vec<(u64, u64)>> {
        let mut out = Vec::new();
        let segs = segments(lv);
        if strict && segs.is_empty() {
            return None;
        }
        for (_, seg) in segs {
            if seg.str("type") != Some("striped") {
                if strict {
                    return None;
                }
                continue;
            }
            let count = seg.u64("extent_count")?;
            let ps = pairs(seg.arr("stripes")?).ok()?;
            let per = count.checked_div(ps.len() as u64)?;
            for (n, le) in ps {
                if n != self.own {
                    if strict {
                        return None;
                    }
                    continue;
                }
                out.push((le, le.checked_add(per)?));
            }
        }
        Some(out)
    }
}

/// The `snapshot` segment of a snapshot helper LV.
fn snapshot_segment(lv: &Section) -> Option<&Section> {
    segments(lv)
        .into_iter()
        .map(|(_, s)| s)
        .find(|s| s.str("type") == Some("snapshot"))
}

/// Name under which an LV appears: snapshots under the name of their COW LV (as in `lvs`).
fn display_name<'s>(lvname: &'s str, lv: &'s Section) -> &'s str {
    snapshot_segment(lv)
        .and_then(|s| s.str("cow_store"))
        .unwrap_or(lvname)
}

/// Segments of an LV (`segment1`, `segment2`, …) in file order.
fn segments(lv: &Section) -> Vec<(&str, &Section)> {
    lv.sections()
        .filter(|(k, _)| k.starts_with("segment"))
        .collect()
}

/// Pairs (name, extent) from `["pv0", 0, "pv1", 10]`.
fn pairs(a: &[Value]) -> R<Vec<(String, u64)>> {
    if !a.len().is_multiple_of(2) || a.len() > 2 * 256 {
        return Err("area list implausible".into());
    }
    a.chunks(2)
        .map(|c| match (&c[0], &c[1]) {
            (Value::Str(n), Value::Int(le)) if *le >= 0 => Ok((n.clone(), *le as u64)),
            _ => Err("area list implausible".into()),
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
