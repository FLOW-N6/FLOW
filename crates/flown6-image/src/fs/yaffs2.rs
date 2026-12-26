//! YAFFS2 (NAND flash of older Android devices and embedded systems, read-only), following the
//! public format description "How YAFFS works" (Charles Manning, Aleph One) and the
//! structure layouts `yaffs_packedtags2.h`/`yaffs_guts.h` (object header 512 bytes, packed
//! tags 2: sequence number, object ID, chunk ID, byte count, "extra header info" in the
//! upper bits).
//!
//! YAFFS2 has no superblock. The geometry is determined from the first chunks:
//! dumps with OOB (chunk + spare one after the other, chunk size 512…16 384, spare 16…1280, tags at
//! usual spare offsets, with or without an ECC part) and dumps without OOB with in-band tags (the
//! last 16 bytes of every chunk). The variant with the most valid object
//! headers is chosen; only headers whose 512 bytes are plausible and (if present) match
//! the extra info in the tags are counted.
//!
//! YAFFS2 is log-structured: every block carries a sequence number, newer chunks replace
//! older ones. All chunks are replayed sorted by (sequence, position); the last header
//! and the last data chunk per chunk ID form the current state. Shrink headers
//! discard chunks beyond the new size.
//!
//! Deleted files: objects under the pseudo directories "unlinked" (3) and "deleted" (4)
//! appear with their last real name as `[deleted]/unlinked/<path>`; older states
//! of a file (an earlier header with different content whose chunks are still on the flash)
//! as `[deleted]/seq-<sequence>/<path>`, at most [`MAX_VERSIONS`] per object, without empty
//! states and without states with identical content. A live file whose parent directory has no
//! readable header is not deleted: it appears as `[orphan]/inode-<parent>/…`.
//!
//! Data written after the last header (power loss while appending) counts up to the first
//! missing chunk, with a note: the header then still carries the old size.
//!
//! Unallocated space ([`FileSystem::unallocated`], ADR 0028): deliberately `None`. YAFFS2 keeps no
//! allocation information on the flash; "free" would be erased (0xFF) chunks – there is
//! nothing there – and obsolete chunks. The reader already returns their content as older states
//! (`seq-<n>`) or `unlinked`, as far as a header for them exists. Carving beyond that
//! would only find files that fit into a single chunk: the chunks of a file lie in
//! write order interleaved with those of other objects, and between two chunks the dump contains
//! the spare area or the in-band tags – a contiguous byte range, as
//! carving needs it, does not exist.
//!
//! Not supported: YAFFS1 (tags in the old format), big-endian tags, tags spread across the spare
//! (MTD "auto" layouts with several free areas), checkpoint data (is
//! skipped; the state is always built from the chunks).

use super::FileSystem;
use super::util::{
    Damage, Index, Run, RunList, RunReader, allocated_bytes, check_count, check_size, component,
    join, le32, sub, valid_name,
};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const FMT: &str = "yaffs2";

const SEQ_MIN: u32 = 0x0000_1000;
const SEQ_MAX: u32 = 0xEFFF_FF00;
/// Sequence numbers of checkpoint and bad blocks: skipped.
const SEQ_CHECKPOINT: u32 = 0x21;
const SEQ_BAD: u32 = 0xFFFF_0000;

const EXTRA_HEADER_INFO: u32 = 0x8000_0000;
const EXTRA_SHRINK: u32 = 0x4000_0000;
const ALL_EXTRA: u32 = 0xF000_0000;
const OBJ_ID_MASK: u32 = 0x0FFF_FFFF;

const TYPE_FILE: u32 = 1;
const TYPE_DIR: u32 = 3;
const TYPE_HARDLINK: u32 = 4;
const TYPE_SPECIAL: u32 = 5;

const OBJ_ROOT: u32 = 1;
const OBJ_LOSTFOUND: u32 = 2;
const OBJ_UNLINKED: u32 = 3;
const OBJ_DELETED: u32 = 4;

const HDR_LEN: usize = 512;
const TAG_LEN: usize = 16;

const CHUNK_SIZES: [usize; 6] = [512, 1024, 2048, 4096, 8192, 16384];
const SPARE_SIZES: [usize; 13] = [
    16, 32, 64, 128, 224, 256, 436, 448, 512, 640, 744, 1024, 1280,
];
const TAG_OFFSETS: [usize; 13] = [0, 1, 2, 4, 8, 16, 24, 30, 32, 38, 40, 48, 64];

/// This many bytes from the start are read for geometry detection.
const PROBE_BYTES: u64 = 8 << 20;
/// Bytes per read of these.
const PROBE_STEP: usize = 256 << 10;
/// At most this many chunks are checked per geometry during detection.
const PROBE_CHUNKS: usize = 1024;
/// Minimum number of valid object headers for a detection.
const MIN_HEADERS: usize = 2;
/// Upper limit for the number of chunks in the dump.
const MAX_CHUNKS: u64 = 1 << 28;
/// Older states per object that are returned as deleted.
const MAX_VERSIONS: usize = 8;
/// States remembered per object during replay.
const KEEP_VERSIONS: usize = 4 * MAX_VERSIONS;

/// Live files whose parent directory has no readable header (`[orphan]/inode-<parent>/…`).
const ORPHAN_DIR: &str = "[orphan]";

/// Location of the tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Geometry {
    chunk: usize,
    /// 0 = dump without OOB, tags in-band.
    spare: usize,
    tag_off: usize,
}

impl Geometry {
    fn stride(&self) -> usize {
        self.chunk + self.spare
    }
    fn inband(&self) -> bool {
        self.spare == 0
    }
    fn data_size(&self) -> usize {
        if self.inband() {
            self.chunk - TAG_LEN
        } else {
            self.chunk
        }
    }
    fn tag_pos(&self) -> usize {
        if self.inband() {
            self.chunk - TAG_LEN
        } else {
            self.chunk + self.tag_off
        }
    }
}

/// Unpacked tags of a chunk.
#[derive(Debug, Clone, Copy)]
struct Tags {
    seq: u32,
    obj: u32,
    chunk: u32,
    n_bytes: u32,
    /// Extra info of a header: (parent object, shrink, type).
    extra: Option<(u32, bool, u32)>,
}

enum TagState {
    Erased,
    Ignored,
    Invalid,
    Valid(Tags),
}

fn parse_tags(raw: &[u8], data_size: usize) -> TagState {
    if raw.len() < TAG_LEN {
        return TagState::Invalid;
    }
    if raw[..TAG_LEN].iter().all(|&b| b == 0xFF) {
        return TagState::Erased;
    }
    let seq = le32(raw, 0);
    let mut obj = le32(raw, 4);
    let mut chunk = le32(raw, 8);
    let n_bytes = le32(raw, 12);
    if seq == SEQ_CHECKPOINT || seq == SEQ_BAD {
        return TagState::Ignored;
    }
    if !(SEQ_MIN..=SEQ_MAX).contains(&seq) {
        return TagState::Invalid;
    }
    let mut extra = None;
    if chunk & EXTRA_HEADER_INFO != 0 {
        let parent = chunk & OBJ_ID_MASK;
        let shrink = chunk & EXTRA_SHRINK != 0;
        let ty = obj >> 28;
        obj &= OBJ_ID_MASK;
        chunk = 0;
        if !(1..=TYPE_SPECIAL).contains(&ty) || parent == 0 {
            return TagState::Invalid;
        }
        extra = Some((parent, shrink, ty));
    } else if chunk & ALL_EXTRA != 0 {
        return TagState::Invalid;
    }
    if obj == 0 || obj > OBJ_ID_MASK {
        return TagState::Invalid;
    }
    if chunk != 0 && (n_bytes == 0 || n_bytes as usize > data_size) {
        return TagState::Invalid;
    }
    TagState::Valid(Tags {
        seq,
        obj,
        chunk,
        n_bytes,
        extra,
    })
}

/// Object header (the first 512 bytes of a header chunk).
#[derive(Debug, Clone)]
struct Header {
    ty: u32,
    parent: u32,
    name: String,
    size: u64,
    atime: Option<i64>,
    mtime: Option<i64>,
    ctime: Option<i64>,
    equiv: u32,
    shrink: bool,
}

fn time(v: u32) -> Option<i64> {
    (v != 0 && v != u32::MAX).then_some(i64::from(v))
}

/// Name without control characters and invalid UTF-8: what counts as evidence of YAFFS2 when the
/// geometry is still being guessed.
fn plain_name(h: &Header) -> bool {
    !h.name
        .contains(|c: char| c.is_ascii_control() || c == char::REPLACEMENT_CHARACTER)
}

/// Checks and decodes an object header; `None` if it is not plausible. The name may hold any
/// bytes (invalid UTF-8 is replaced); [`plain_name`] is stricter.
fn parse_header(b: &[u8], tags: &Tags) -> Option<Header> {
    if b.len() < HDR_LEN {
        return None;
    }
    let ty = le32(b, 0);
    let parent = le32(b, 4);
    if !(TYPE_FILE..=TYPE_SPECIAL).contains(&ty) || parent == 0 || parent > OBJ_ID_MASK {
        return None;
    }
    if let Some((p, _, t)) = tags.extra
        && (p != parent || t != ty)
    {
        return None;
    }
    let raw = sub(b, 10, 256);
    let end = raw.iter().position(|&c| c == 0)?;
    let name = String::from_utf8_lossy(&raw[..end]).into_owned();
    if name.is_empty() && tags.obj > OBJ_DELETED {
        return None;
    }
    let name = if name.is_empty() {
        name
    } else {
        component(name)?
    };
    let low = u64::from(le32(b, 292));
    let high = le32(b, 496);
    let size = if ty == TYPE_FILE {
        let high = if high == u32::MAX { 0 } else { u64::from(high) };
        (high << 32) | low
    } else {
        0
    };
    let shrink = tags.extra.is_some_and(|e| e.1) || le32(b, 508) == 1;
    Some(Header {
        ty,
        parent,
        name,
        size,
        atime: time(le32(b, 280)),
        mtime: time(le32(b, 284)),
        ctime: time(le32(b, 288)),
        equiv: le32(b, 296),
        shrink,
    })
}

#[derive(Default)]
struct Score {
    headers: usize,
    valid: usize,
    invalid: usize,
}

/// Rates a geometry on the first chunks of `sample`.
fn score(sample: &[u8], g: Geometry) -> Score {
    let mut s = Score::default();
    let n = (sample.len() / g.stride()).min(PROBE_CHUNKS);
    for i in 0..n {
        let base = i * g.stride();
        let chunk = sub(sample, base, g.stride());
        match parse_tags(sub(chunk, g.tag_pos(), TAG_LEN), g.data_size()) {
            TagState::Erased | TagState::Ignored => {}
            TagState::Invalid => s.invalid += 1,
            TagState::Valid(t) => {
                if t.chunk == 0 {
                    match parse_header(chunk, &t) {
                        Some(h) if plain_name(&h) => {
                            s.headers += 1;
                            s.valid += 1;
                        }
                        // Unusual name: speaks neither for nor against this geometry.
                        Some(_) => {}
                        None => s.invalid += 1,
                    }
                } else {
                    s.valid += 1;
                }
            }
        }
        if s.invalid > 32 && s.invalid > 2 * s.valid {
            break;
        }
    }
    s
}

/// All geometries that fit the device size.
fn candidates(size: u64) -> Vec<Geometry> {
    let mut out = Vec::new();
    for &chunk in &CHUNK_SIZES {
        for &spare in &SPARE_SIZES {
            if !size.is_multiple_of((chunk + spare) as u64) {
                continue;
            }
            for &tag_off in &TAG_OFFSETS {
                if tag_off + TAG_LEN <= spare {
                    out.push(Geometry {
                        chunk,
                        spare,
                        tag_off,
                    });
                }
            }
        }
        if size.is_multiple_of(chunk as u64) {
            out.push(Geometry {
                chunk,
                spare: 0,
                tag_off: 0,
            });
        }
    }
    out
}

/// Determines the geometry; `None` if no YAFFS2 is recognised.
fn detect(sample: &[u8], size: u64) -> Option<Geometry> {
    // Reject quickly: uniform data (empty flash, zeroed images).
    let first = *sample.first()?;
    if sample.iter().all(|&b| b == first) {
        return None;
    }
    let mut best: Option<(Geometry, Score)> = None;
    for g in candidates(size) {
        let s = score(sample, g);
        if s.headers < MIN_HEADERS || s.invalid.saturating_mul(10) > s.valid {
            continue;
        }
        let better = match &best {
            None => true,
            Some((_, b)) => {
                (s.headers, s.valid, usize::MAX - s.invalid)
                    > (b.headers, b.valid, usize::MAX - b.invalid)
            }
        };
        if better {
            best = Some((g, s));
        }
    }
    best.map(|(g, _)| g)
}

/// Recognises YAFFS2 by the tags of the first chunks and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    let size = dev.size();
    if size < 2 * 528 || head.is_empty() {
        return Ok(None);
    }
    let len = usize::try_from(size.min(PROBE_BYTES)).unwrap_or(0);
    let sample = if len <= head.len() {
        head[..len].to_vec()
    } else {
        // This is the last probe of every unrecognised volume: an unreadable sector must not end
        // the search for copies of a boot sector (`fs::probe_recover`). What lies before it
        // decides; reading on would cost minutes on a dying disk.
        let mut b = Vec::with_capacity(len);
        let mut part = vec![0u8; PROBE_STEP];
        while b.len() < len {
            let n = PROBE_STEP.min(len - b.len());
            if dev.read_exact_at(b.len() as u64, &mut part[..n]).is_err() {
                break;
            }
            b.extend_from_slice(&part[..n]);
        }
        b
    };
    let Some(geo) = detect(&sample, size) else {
        return Ok(None);
    };
    Ok(Some(Box::new(Yaffs2::open(dev.clone(), geo)?)))
}

/// A chunk of an object: (chunk ID, chunk index in the dump, byte count).
type ChunkRef = (u32, u32, u32);

/// A state of an object: header plus the data chunks valid at that time.
#[derive(Clone)]
struct Version {
    seq: u32,
    hdr: Arc<Header>,
    chunks: Arc<Vec<ChunkRef>>,
}

#[derive(Default)]
struct ObjState {
    versions: Vec<Version>,
    chunks: std::collections::BTreeMap<u32, (u32, u32)>,
    dirty: bool,
    /// Data chunks written after the last header.
    fresh: HashSet<u32>,
    /// Size in the last header if the data written after it goes further.
    grown_from: Option<u64>,
}

impl ObjState {
    fn snapshot(&self) -> Arc<Vec<ChunkRef>> {
        Arc::new(self.chunks.iter().map(|(&c, &(i, n))| (c, i, n)).collect())
    }

    /// File size including the data written after the last header with size `size`: as far as
    /// those chunks (`ds` data bytes each) continue the file without a gap. Not further, so that
    /// a damaged chunk ID does not blow up the file.
    fn grown(&self, size: u64, ds: u64) -> u64 {
        let mut end = size;
        let mut c = size / ds + 1;
        while let Ok(id) = u32::try_from(c)
            && self.fresh.contains(&id)
            && let Some(&(_, n)) = self.chunks.get(&id)
        {
            let n = u64::from(n).min(ds);
            end = end.max((c - 1) * ds + n);
            if n < ds {
                break;
            }
            c += 1;
        }
        end
    }
}

/// Locator of a file.
struct Loc {
    chunks: Arc<Vec<ChunkRef>>,
    size: u64,
}

pub(crate) struct Yaffs2 {
    dev: Arc<dyn BlockDevice>,
    geo: Geometry,
    index: Index<Loc>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
}

/// Location of an object in the tree.
#[derive(Clone)]
enum Place {
    Live(String),
    /// Deleted (under unlinked/deleted or without a reachable root): last known path.
    Gone(String),
}

impl Yaffs2 {
    fn open(dev: Arc<dyn BlockDevice>, geo: Geometry) -> Result<Yaffs2> {
        let stride = geo.stride() as u64;
        let n_chunks = dev.size() / stride;
        if n_chunks > MAX_CHUNKS {
            return Err(ImageError::Unsupported(format!(
                "YAFFS2 dump with {n_chunks} chunks too large"
            )));
        }
        let damage = Damage::default();
        // 1. Read all chunks: headers completely, of data chunks only the tags.
        struct Rec {
            seq: u32,
            idx: u32,
            obj: u32,
            chunk: u32,
            n_bytes: u32,
            hdr: Option<Arc<Header>>,
        }
        let mut recs: Vec<Rec> = Vec::new();
        let per_read = (1usize << 20) / geo.stride() + 1;
        let mut buf = vec![0u8; per_read * geo.stride()];
        let mut i = 0u64;
        while i < n_chunks {
            let n = (n_chunks - i).min(per_read as u64) as usize;
            let b = &mut buf[..n * geo.stride()];
            // A bad sector only costs its chunk.
            let bad = dev.read_exact_at(i * stride, b).is_err();
            for k in 0..n {
                let chunk = &mut b[k * geo.stride()..(k + 1) * geo.stride()];
                let at = i + k as u64;
                if bad && let Err(e) = dev.read_exact_at(at * stride, chunk) {
                    damage.note("chunk unreadable", || format!("Chunk {at}: {e}"));
                    continue;
                }
                let chunk = &*chunk;
                let t = match parse_tags(sub(chunk, geo.tag_pos(), TAG_LEN), geo.data_size()) {
                    TagState::Valid(t) => t,
                    // Erased (0xFF), checkpoint and bad blocks: normal.
                    TagState::Erased | TagState::Ignored => continue,
                    TagState::Invalid => {
                        damage.note("chunk tags invalid", || format!("Chunk {at}"));
                        continue;
                    }
                };
                let hdr = if t.chunk == 0 {
                    match parse_header(chunk, &t) {
                        Some(h) => Some(Arc::new(h)),
                        None => {
                            damage.note("object header invalid", || {
                                format!("Chunk {at} (object {})", t.obj)
                            });
                            continue;
                        }
                    }
                } else {
                    None
                };
                check_count(recs.len(), FMT)?;
                recs.push(Rec {
                    seq: t.seq,
                    idx: at as u32,
                    obj: t.obj,
                    chunk: t.chunk,
                    n_bytes: t.n_bytes,
                    hdr,
                });
            }
            i += n as u64;
        }
        // 2. Replay in write order.
        recs.sort_by_key(|r| (r.seq, r.idx));
        let ds = geo.data_size() as u64;
        let mut objs: HashMap<u32, ObjState> = HashMap::new();
        for r in &recs {
            let st = objs.entry(r.obj).or_default();
            let Some(h) = &r.hdr else {
                st.chunks.insert(r.chunk, (r.idx, r.n_bytes));
                st.fresh.insert(r.chunk);
                st.dirty = true;
                continue;
            };
            if h.shrink && h.ty == TYPE_FILE {
                let keep = h.size.div_ceil(ds);
                let before = st.chunks.len();
                st.chunks.retain(|&c, _| u64::from(c) <= keep);
                st.dirty |= st.chunks.len() != before;
            }
            let same_place = st
                .versions
                .last()
                .is_some_and(|v| v.hdr.parent == h.parent && v.hdr.name == h.name);
            let chunks = match st.versions.last() {
                Some(v) if !st.dirty => v.chunks.clone(),
                _ => st.snapshot(),
            };
            let v = Version {
                seq: r.seq,
                hdr: h.clone(),
                chunks,
            };
            match st.versions.last_mut() {
                // Only metadata changed: replace the state.
                Some(last) if !st.dirty && same_place => *last = v,
                _ => st.versions.push(v),
            }
            st.dirty = false;
            st.fresh.clear();
            if st.versions.len() > KEEP_VERSIONS {
                st.versions.remove(0);
            }
        }
        // Data chunks after the last header belong to the current state.
        for st in objs.values_mut() {
            if st.dirty {
                let chunks = st.snapshot();
                let last = st.versions.last().map(|v| v.hdr.clone());
                let size = last.as_ref().map_or(0, |h| st.grown(h.size, ds));
                if let Some(last) = st.versions.last_mut() {
                    last.chunks = chunks;
                    let h = &last.hdr;
                    if h.ty == TYPE_FILE
                        && !matches!(h.parent, OBJ_UNLINKED | OBJ_DELETED)
                        && size > h.size
                    {
                        st.grown_from = Some(h.size);
                        let mut h = (**h).clone();
                        h.size = size;
                        last.hdr = Arc::new(h);
                    }
                }
            }
            st.chunks.clear();
            st.fresh.clear();
        }
        drop(recs);
        // 3. Paths and entries.
        let mut items: Vec<(Entry, Loc)> = Vec::new();
        let mut ids: Vec<u32> = objs.keys().copied().collect();
        ids.sort_unstable();
        let mut places: HashMap<u32, Option<Place>> = HashMap::new();
        for &id in &ids {
            if id <= OBJ_DELETED {
                continue;
            }
            let Some(st) = objs.get(&id) else { continue };
            let Some(cur) = st.versions.last() else {
                damage.note("object without a readable header, not listed", || {
                    format!("object {id}: data without name and size")
                });
                continue;
            };
            let cur_hdr = cur.hdr.clone();
            let place = place_of(&objs, &mut places, id, Some(&damage));
            let mut seen: HashSet<(u64, Vec<ChunkRef>)> = HashSet::new();
            match (cur_hdr.ty, place) {
                (TYPE_FILE, Some(Place::Live(path))) => {
                    if path.starts_with(ORPHAN_DIR) {
                        damage.note(
                            "file whose directory is lost, listed under [orphan]/",
                            || format!("/{path} (object {id})"),
                        );
                    }
                    if let Some(old) = st.grown_from {
                        damage.note(
                            "file with data after its last header, size taken from the data",
                            || format!("/{path}: {} instead of {old} bytes", cur_hdr.size),
                        );
                    }
                    let Ok((e, l)) = entry(&path, None, &cur_hdr, cur, id, ds, &damage) else {
                        continue;
                    };
                    seen.insert(content_key(&l, ds));
                    items.push((e, l));
                }
                (TYPE_HARDLINK, Some(Place::Live(path))) => {
                    let target = objs.get(&cur_hdr.equiv).and_then(|s| s.versions.last());
                    if let Some(t) = target
                        && t.hdr.ty == TYPE_FILE
                    {
                        let Ok((e, l)) = entry(&path, None, &t.hdr, t, cur_hdr.equiv, ds, &damage)
                        else {
                            continue;
                        };
                        items.push((e, l));
                    } else {
                        damage.note("hard link without target", || {
                            format!("/{path} (object {id} → {})", cur_hdr.equiv)
                        });
                    }
                }
                (TYPE_FILE, Some(Place::Gone(path))) => {
                    // Size: current header, otherwise the last one with a size.
                    let mut h = (*cur_hdr).clone();
                    if h.size == 0 {
                        h.size = objs
                            .get(&id)
                            .and_then(|s| s.versions.iter().rev().find(|v| v.hdr.size > 0))
                            .map_or(0, |v| v.hdr.size);
                    }
                    let Ok((e, l)) = entry(&path, Some("unlinked"), &h, cur, id, ds, &damage)
                    else {
                        continue;
                    };
                    if !l.chunks.is_empty() || h.size == 0 {
                        seen.insert(content_key(&l, ds));
                        items.push((e, l));
                    }
                }
                (TYPE_FILE, None) => {
                    damage.note("object orphaned", || {
                        format!(
                            "file {:?} (object {id}): parent chain cyclic or invalid",
                            cur_hdr.name
                        )
                    });
                    continue;
                }
                _ => continue,
            }
            // Older states.
            let Some(st) = objs.get(&id) else { continue };
            let mut emitted = 0;
            for v in st.versions.iter().rev().skip(1) {
                if emitted >= MAX_VERSIONS {
                    break;
                }
                if v.hdr.ty != TYPE_FILE || v.hdr.size == 0 || v.chunks.is_empty() {
                    continue;
                }
                if matches!(v.hdr.parent, OBJ_UNLINKED | OBJ_DELETED) {
                    continue;
                }
                let parent = match place_of(&objs, &mut places, v.hdr.parent, None) {
                    Some(Place::Live(p) | Place::Gone(p)) => p,
                    None => format!("inode-{}", v.hdr.parent),
                };
                let name = if valid_name(&v.hdr.name) {
                    v.hdr.name.clone()
                } else {
                    format!("inode-{id}")
                };
                let path = join(&parent, &name);
                let state = format!("seq-{}", v.seq);
                let Ok((e, l)) = entry(&path, Some(&state), &v.hdr, v, id, ds, &damage) else {
                    continue;
                };
                if seen.insert(content_key(&l, ds)) {
                    items.push((e, l));
                    emitted += 1;
                }
            }
            check_count(items.len(), FMT)?;
        }
        Ok(Yaffs2 {
            dev,
            geo,
            index: Index::new(items),
            damage,
        })
    }

    fn runs(&self, loc: &Loc) -> Vec<Run> {
        let ds = self.geo.data_size() as u64;
        let stride = self.geo.stride() as u64;
        let mut rl = RunList::new();
        for &(c, idx, n) in loc.chunks.iter() {
            let Some(logical) = u64::from(c).checked_sub(1).map(|c| c * ds) else {
                continue;
            };
            rl.push(logical, u64::from(n).min(ds), Some(u64::from(idx) * stride));
        }
        rl.finish(loc.size)
    }
}

/// Content key of a state (size + chunks used), to detect identical states.
fn content_key(l: &Loc, ds: u64) -> (u64, Vec<ChunkRef>) {
    let n = l.size.div_ceil(ds);
    (
        l.size,
        l.chunks
            .iter()
            .filter(|c| u64::from(c.0) <= n)
            .copied()
            .collect(),
    )
}

fn entry(
    path: &str,
    state: Option<&str>,
    h: &Header,
    v: &Version,
    id: u32,
    ds: u64,
    damage: &Damage,
) -> Result<(Entry, Loc)> {
    if let Err(e) = check_size(h.size, FMT) {
        damage.note("object header invalid", || {
            format!("/{path} (object {id}): {e}")
        });
        return Err(e);
    }
    let mut e = match state {
        Some(s) => Entry::deleted(s, path, h.size),
        None => Entry::new(path, h.size),
    };
    e.mtime = h.mtime;
    e.atime = h.atime;
    e.ctime = h.ctime;
    e.inode = Some(id.to_string());
    let n = h.size.div_ceil(ds);
    let chunks: Vec<ChunkRef> = v
        .chunks
        .iter()
        .filter(|c| u64::from(c.0) <= n)
        .copied()
        .collect();
    Ok((
        e,
        Loc {
            chunks: Arc::new(chunks),
            size: h.size,
        },
    ))
}

/// Path of an object (directory or file) from the headers; with cycle protection. If the
/// header of a parent directory is missing, `[orphan]/inode-<n>` (deleted objects: `inode-<n>`)
/// is used as the path and reported (with `damage`);
/// not for older states, where the directory may have been deleted long ago.
fn place_of(
    objs: &HashMap<u32, ObjState>,
    memo: &mut HashMap<u32, Option<Place>>,
    id: u32,
    damage: Option<&Damage>,
) -> Option<Place> {
    if let Some(p) = memo.get(&id) {
        return p.clone();
    }
    // Collect the chain up to the root.
    let mut chain: Vec<(u32, String, bool)> = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = id;
    let mut gone = false;
    let mut prefix = String::new();
    loop {
        if let Some(p) = memo.get(&cur) {
            match p {
                Some(Place::Live(s)) => prefix.clone_from(s),
                Some(Place::Gone(s)) => {
                    prefix.clone_from(s);
                    gone = true;
                }
                None => return None,
            }
            break;
        }
        match cur {
            OBJ_ROOT => break,
            OBJ_LOSTFOUND => {
                prefix = "lost+found".into();
                break;
            }
            _ => {}
        }
        if !visited.insert(cur) || chain.len() > super::util::MAX_DEPTH {
            memo.insert(id, None);
            return None;
        }
        let Some(st) = objs.get(&cur) else {
            // Parent object without header: orphaned.
            if let Some(d) = damage {
                d.note("parent directory missing", || {
                    format!("object {cur} (needed by object {id})")
                });
            }
            prefix = format!("{ORPHAN_DIR}/inode-{cur}");
            break;
        };
        let Some(last) = st.versions.last() else {
            prefix = format!("{ORPHAN_DIR}/inode-{cur}");
            break;
        };
        // Under unlinked/deleted: last real name.
        let (hdr, deleted) = if matches!(last.hdr.parent, OBJ_UNLINKED | OBJ_DELETED) {
            let real = st
                .versions
                .iter()
                .rev()
                .find(|v| !matches!(v.hdr.parent, OBJ_UNLINKED | OBJ_DELETED));
            match real {
                Some(v) => (v.hdr.clone(), true),
                None => {
                    chain.push((cur, format!("inode-{cur}"), true));
                    break;
                }
            }
        } else {
            (last.hdr.clone(), false)
        };
        if cur != id && hdr.ty != TYPE_DIR {
            memo.insert(id, None);
            return None;
        }
        let name = if valid_name(&hdr.name) {
            hdr.name.clone()
        } else {
            format!("inode-{cur}")
        };
        chain.push((cur, name, deleted));
        cur = hdr.parent;
    }
    // Assemble from top to bottom and remember directories.
    let mut path = prefix;
    let mut result = None;
    for (obj, name, deleted) in chain.into_iter().rev() {
        if deleted && !gone {
            gone = true;
            // `[orphan]` is only for live objects.
            if let Some(rest) = path.strip_prefix(ORPHAN_DIR)
                && let Some(rest) = rest.strip_prefix('/')
            {
                path = rest.to_string();
            }
        }
        path = join(&path, &name);
        let place = if gone {
            Place::Gone(path.clone())
        } else {
            Place::Live(path.clone())
        };
        if obj == id {
            result = Some(place);
        } else {
            memo.insert(obj, Some(place));
        }
    }
    if result.is_none() && id == OBJ_ROOT {
        return Some(Place::Live(String::new()));
    }
    if result.is_none() && id == OBJ_LOSTFOUND {
        return Some(Place::Live("lost+found".into()));
    }
    result
}

impl FileSystem for Yaffs2 {
    fn kind(&self) -> &'static str {
        FMT
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = self.index.get(path)?;
        let runs = self.runs(loc);
        Ok(Box::new(RunReader::new(self.dev.clone(), runs, loc.size)))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        Some(allocated_bytes(&self.runs(loc)))
    }

    /// Deliberately no information (see module docs): no allocation information, and chunks are
    /// never contiguous in the dump.
    fn unallocated(&self) -> Option<super::FreeSpace> {
        None
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        self.runs(loc).iter().find_map(|r| r.phys)
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.list()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;
    use std::io::Read;

    /// Reads fail in `bad` (bad sectors of a live device).
    struct Bad(Vec<u8>, std::ops::Range<u64>);

    impl BlockDevice for Bad {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = (self.0.len() as u64)
                .saturating_sub(offset)
                .min(buf.len() as u64) as usize;
            if offset < self.1.end && offset + n as u64 > self.1.start {
                return Err(std::io::Error::other("I/O error (test)"));
            }
            let at = offset as usize;
            buf[..n].copy_from_slice(&self.0[at..at + n]);
            Ok(n)
        }
    }

    fn content(fs: &dyn FileSystem, path: &str) -> Vec<u8> {
        let mut v = Vec::new();
        fs.open(path).unwrap().read_to_end(&mut v).unwrap();
        v
    }

    #[test]
    fn unreadable_sectors_do_not_end_the_probe() {
        // Not YAFFS2, first sector bad: `None`, so that the copies of a boot sector are tried.
        let dev: Arc<dyn BlockDevice> = Arc::new(Bad(vec![7u8; 1 << 20], 0..512));
        assert!(probe(&dev, &[0u8; 128 * 1024]).unwrap().is_none());
        // YAFFS2 with a bad chunk far behind: only that chunk is missing.
        let mut img = sample().out;
        img.resize(528 * 2048, 0xFF);
        let at = 528 * 1500;
        let dev: Arc<dyn BlockDevice> = Arc::new(Bad(img, at..at + 1));
        let head = vec![0u8; 128 * 1024];
        let fs = probe(&dev, &head).unwrap().unwrap();
        assert_eq!(content(&*fs, "b.txt"), b"xyz");
        let w = fs.warnings();
        assert!(
            w[0].starts_with("1× chunk unreadable (e.g. Chunk 1500:"),
            "{w:?}"
        );
    }

    /// NTFS volume on a disk whose first sector is unreadable: read through the boot sector copy.
    #[test]
    fn ntfs_copy_is_used_despite_a_bad_first_sector() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/fs/ntfs.img.gz");
        let mut img = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
            .read_to_end(&mut img)
            .unwrap();
        // The copy lies in the last sector of the volume.
        let sectors = u64::from_le_bytes(img[40..48].try_into().unwrap()) as usize;
        let boot = img[..512].to_vec();
        img.resize((sectors + 1) * 512, 0);
        img[sectors * 512..].copy_from_slice(&boot);
        let fs = crate::fs::probe(Arc::new(Bad(img, 0..512)))
            .unwrap()
            .unwrap();
        assert_eq!(fs.kind(), "ntfs");
        assert!(fs.entries().iter().any(|e| e.path == "hello.txt"));
        assert!(fs.warnings().iter().any(|w| w.contains("boot sector")));
    }

    #[test]
    fn unusual_names_are_listed() {
        let mut i = sample();
        i.hdr(0x110, TYPE_FILE, OBJ_ROOT, "xx.txt", 0);
        let at = i.out.windows(6).position(|w| w == b"xx.txt").unwrap();
        i.out[at..at + 2].copy_from_slice(&[0xFC, 0x01]); // Latin-1 and a control character
        let fs = open(i.out).unwrap().unwrap();
        assert!(fs.entries().iter().any(|e| e.path == "\u{fffd}\u{1}.txt"));
        assert_eq!(fs.warnings(), Vec::<String>::new());
    }

    #[test]
    fn live_file_of_a_lost_directory_is_an_orphan() {
        let mut i = Img {
            out: Vec::new(),
            chunk: 512,
            spare: 16,
        };
        i.hdr(0x102, TYPE_FILE, 0x101, "a.txt", 3);
        i.put(0x102, 1, 3, b"abc");
        // Deleted, last known name in the same lost directory.
        i.hdr(0x103, TYPE_FILE, 0x101, "gone.txt", 3);
        i.put(0x103, 1, 3, b"xyz");
        i.hdr(0x103, TYPE_FILE, OBJ_UNLINKED, "gone.txt", 3);
        let fs = open(i.out).unwrap().unwrap();
        let got: Vec<_> = fs
            .entries()
            .iter()
            .map(|e| (e.path.as_str(), e.deleted.is_some()))
            .collect();
        assert_eq!(
            got,
            [
                ("[deleted]/unlinked/inode-257/gone.txt", true),
                ("[orphan]/inode-257/a.txt", false)
            ]
        );
        assert_eq!(content(&*fs, "[orphan]/inode-257/a.txt"), b"abc");
        assert!(
            fs.warnings()
                .iter()
                .any(|w| w.contains("listed under [orphan]/"))
        );
    }

    #[test]
    fn data_after_the_last_header_counts() {
        let mut i = sample();
        // d/a.txt (700 bytes) appended to 1100 bytes, power loss before the new header; chunk 9
        // does not continue the file.
        i.out.truncate(6 * 528);
        i.put(0x102, 2, 512, &[b'B'; 512]);
        i.put(0x102, 3, 76, &[b'c'; 76]);
        i.put(0x102, 9, 512, &[b'z'; 512]);
        i.put(0x105, 1, 4, b"lost");
        let fs = open(i.out).unwrap().unwrap();
        let want = [vec![b'a'; 512], vec![b'B'; 512], vec![b'c'; 76]].concat();
        assert_eq!(content(&*fs, "d/a.txt"), want);
        assert_eq!(content(&*fs, "b.txt"), b"xyz");
        assert_eq!(
            fs.warnings(),
            [
                "1× file with data after its last header, size taken from the data (e.g. /d/a.txt: 1100 instead of 700 bytes)",
                "1× object without a readable header, not listed (e.g. object 261: data without name and size)"
            ]
        );
    }

    /// Mini dump in the style of mkyaffs2image: tags without extra info at spare offset 0, all
    /// chunks with the same sequence number, headers padded with 0xFF.
    struct Img {
        out: Vec<u8>,
        chunk: usize,
        spare: usize,
    }

    impl Img {
        fn put(&mut self, obj: u32, chunk_id: u32, n: u32, data: &[u8]) {
            let mut c = vec![0xFFu8; self.chunk + self.spare];
            c[..data.len()].copy_from_slice(data);
            let t = &mut c[self.chunk..];
            t[..4].copy_from_slice(&0x1000u32.to_le_bytes());
            t[4..8].copy_from_slice(&obj.to_le_bytes());
            t[8..12].copy_from_slice(&chunk_id.to_le_bytes());
            t[12..16].copy_from_slice(&n.to_le_bytes());
            self.out.extend_from_slice(&c);
        }
        fn hdr(&mut self, obj: u32, ty: u32, parent: u32, name: &str, size: u32) {
            let mut h = vec![0xFFu8; 512];
            h[..4].copy_from_slice(&ty.to_le_bytes());
            h[4..8].copy_from_slice(&parent.to_le_bytes());
            h[10..266].fill(0);
            h[10..10 + name.len()].copy_from_slice(name.as_bytes());
            h[284..288].copy_from_slice(&1_600_000_000u32.to_le_bytes());
            h[292..296].copy_from_slice(&size.to_le_bytes());
            self.put(obj, 0, 0xFFFF, &h);
        }
    }

    fn sample() -> Img {
        let mut i = Img {
            out: Vec::new(),
            chunk: 512,
            spare: 16,
        };
        i.hdr(0x101, TYPE_DIR, OBJ_ROOT, "d", 0);
        i.hdr(0x102, TYPE_FILE, 0x101, "a.txt", 700);
        i.put(0x102, 1, 512, &[b'a'; 512]);
        i.put(0x102, 2, 188, &[b'b'; 188]);
        i.hdr(0x103, TYPE_FILE, OBJ_ROOT, "b.txt", 3);
        i.put(0x103, 1, 3, b"xyz");
        for _ in 0..4 {
            i.out.extend_from_slice(&[0xFF; 528]);
        }
        i
    }

    fn open(img: Vec<u8>) -> Result<Option<Box<dyn FileSystem>>> {
        let dev: Arc<dyn BlockDevice> = Arc::new(MemDevice(img));
        let head = dev_head(&dev);
        probe(&dev, &head)
    }

    fn dev_head(dev: &Arc<dyn BlockDevice>) -> Vec<u8> {
        let mut h = vec![0u8; dev.size().min(128 * 1024) as usize];
        dev.read_exact_at(0, &mut h).unwrap();
        h
    }

    #[test]
    fn mkyaffs_style_small_page() {
        let fs = open(sample().out).unwrap().unwrap();
        let paths: Vec<_> = fs.entries().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["b.txt", "d/a.txt"]);
        let mut s = String::new();
        fs.open("d/a.txt").unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, format!("{}{}", "a".repeat(512), "b".repeat(188)));
        assert_eq!(fs.entries()[1].mtime, Some(1_600_000_000));
    }

    #[test]
    fn parent_cycle_and_bad_values() {
        let mut i = Img {
            out: Vec::new(),
            chunk: 512,
            spare: 16,
        };
        // Directories that contain each other, and a file inside.
        i.hdr(0x201, TYPE_DIR, 0x202, "x", 0);
        i.hdr(0x202, TYPE_DIR, 0x201, "y", 0);
        i.hdr(0x203, TYPE_FILE, 0x201, "f", 10);
        i.put(0x203, 1, 10, b"0123456789");
        // Huge size and chunk ID at the upper edge.
        i.hdr(0x204, TYPE_FILE, OBJ_ROOT, "huge", u32::MAX);
        i.put(0x204, 0x0FFF_FFFF, 512, &[1; 512]);
        let fs = open(i.out).unwrap().unwrap();
        let mut buf = Vec::new();
        for e in fs.entries() {
            if let Ok(mut r) = fs.open(&e.path) {
                let _ = r.by_ref().take(1 << 20).read_to_end(&mut buf);
            }
        }
        assert!(
            !fs.entries()
                .iter()
                .any(|e| e.path == "x/f" || e.path == "y/x/f")
        );
    }

    #[test]
    fn truncated_and_flipped_never_panic() {
        let base = sample().out;
        for len in (0..base.len()).step_by(37) {
            let _ = open(base[..len].to_vec());
        }
        let mut rng = 0x1234_5678_u64;
        for _ in 0..2000 {
            let mut img = base.clone();
            for _ in 0..4 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let p = (rng as usize) % img.len();
                img[p] ^= 1 << (rng % 8);
            }
            if let Ok(Some(fs)) = open(img) {
                for e in fs.entries() {
                    if let Ok(mut r) = fs.open(&e.path) {
                        let _ = r.by_ref().take(1 << 20).read_to_end(&mut Vec::new());
                    }
                }
            }
        }
    }

    #[test]
    fn uniform_and_random_rejected() {
        for b in [0u8, 0xFF, 0x55] {
            assert!(open(vec![b; 528 * 64]).unwrap().is_none());
        }
        let mut x = 7u64;
        let r: Vec<u8> = (0..528 * 256)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (x >> 33) as u8
            })
            .collect();
        assert!(open(r).unwrap().is_none());
    }
}
