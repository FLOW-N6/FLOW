//! Windows shadow copies (Volume Shadow Copies, VSS) on NTFS volumes, read-only (ADR 0028).
//!
//! The only source is the public format description "Volume Shadow Snapshot (VSS)
//! format" (libyal, documentation of libvshadow). So far the reader has only been checked against
//! our own generator (`tests/data/fs/scripts/gen_vss.py`), not against a volume written by
//! Windows. Every assumption taken from the description is therefore marked below as
//! `ASSUMPTION (spec)` or `ASSUMPTION (own interpretation)`.
//!
//! Layout according to the description:
//!
//! - **Volume header** at byte 0x1E00 (in the NTFS boot area): identifier (GUID), version,
//!   record type 1, offset of the catalog.
//! - **Catalog**: chain of 16 KiB blocks (header 128 bytes, record type 2), containing entries of
//!   128 bytes: type 2 (shadow copy: volume size, store GUID, creation time) and type 3 (location
//!   of the store: offsets of block list, store header, block range list, bitmap and
//!   previous bitmap). The entries are not sorted by age.
//! - **Store** per shadow copy: chains of 16 KiB blocks with a 128-byte header. The block list
//!   (record type 3) maps a block of the volume (16 KiB) to the location where its content
//!   was saved at the time of the shadow copy (copy-on-write). The bitmap (record type 6)
//!   lists the blocks that were unused at that time.
//!
//! All offsets the reader follows are relative to the start of the volume. It is not assumed
//! that the stores lie as NTFS files under `System Volume Information`.
//!
//! View of a shadow copy ([`SnapDev`]): a block comes from its own store; if it is missing
//! there, from the next newer store and so on; if it is missing everywhere, from the current
//! volume. Blocks that were unused according to the bitmap read as zeros in the newest shadow copy.
//!
//! Mounting ([`open_ntfs`]): the wrapper returns the entries of the current state unchanged
//! plus versions from the shadow copies as `[deleted]/vss-<n>/<path>` (n = sequential
//! number by creation time, 1 = oldest shadow copy): files that are missing today, and files
//! that differ from the next newer state ([`VersionDiff`], ADR 0064). The content is
//! fully readable: the shadow copy holds the data.
//!
//! Limitations:
//!
//! - Whether a version differs is decided by size and modification time (seconds), not by
//!   content: a change of equal size within the same second goes undetected.
//! - Deleted files within a shadow copy (`[deleted]/mft/…` of the old state) are not
//!   returned.
//! - A renamed or moved file appears as deleted under its old path.
//! - `data_offset` is `None` for these entries (carving does not match against them).
//! - At most [`MAX_STORES`] shadow copies (the newest) and [`MAX_DESCRIPTORS`] entries
//!   per block list. If a store is unreadable, it and all older shadow copies are missing
//!   (their view goes through this store); the volume itself always opens.
//! - Catalogs without type 3 entries (Windows Server 2003) are not read.
//! - Every shadow copy costs a full pass over its `$MFT`.
//!
//! Memory: the shadow copies are read one after another. During a pass, the directories of the
//! old state and one packed record per file are held in memory (`Ntfs::open_selected`);
//! afterwards only a reader for the files that contribute a version remains per shadow copy.
//! Memory use therefore depends on the number of files of the volume and of versions, not on
//! the number of shadow copies.

use super::ntfs::{Loc, Ntfs};
use super::util::{Index, MAX_ENTRIES, filetime, le32, le64, read_vec, sub};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, DELETED_DIR, Entry, ImageError, ReadSeek, Result};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;

const FMT: &str = "vss";
/// Identifier of all VSS structures: GUID 3808876B-C176-4E48-B7AE-04046E6CC752 in the usual
/// mixed byte order.
const VSS_ID: [u8; 16] = [
    0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E, 0xB7, 0xAE, 0x04, 0x04, 0x6E, 0x6C, 0xC7, 0x52,
];
/// Location of the volume header.
const HEADER_OFFSET: usize = 0x1E00;
/// Block size of the shadow copies and of all VSS metadata blocks.
const BLOCK: u64 = 16384;
/// Header of every catalog and store block.
const BLOCK_HEADER: usize = 128;
const CATALOG_ENTRY: usize = 128;
const DESCRIPTOR: usize = 32;
/// One bit of the overlay bitmap stands for this many bytes of the block.
const OVERLAY_UNIT: u64 = 512;

const REC_VOLUME_HEADER: u32 = 1;
const REC_CATALOG: u32 = 2;
const REC_BLOCK_LIST: u32 = 3;
const REC_STORE_HEADER: u32 = 4;
const REC_BITMAP: u32 = 6;

const FLAG_FORWARDER: u32 = 0x01;
const FLAG_OVERLAY: u32 = 0x02;
const FLAG_NOT_USED: u32 = 0x04;

/// At most this many shadow copies are opened (the newest).
pub(crate) const MAX_STORES: usize = 64;
/// Upper limit for catalog blocks (127 entries each) and shadow copies in the catalog.
const MAX_CATALOG_BLOCKS: usize = 1024;
const MAX_SNAPSHOTS: usize = 4096;
/// Upper limit of the entries of a block list (corresponds to 128 GiB of saved blocks; 24 bytes
/// per entry while reading, 16 bytes afterwards).
pub(crate) const MAX_DESCRIPTORS: usize = 8_000_000;
/// Upper limit of a bitmap (one bit per 16 KiB).
const MAX_BITMAP_BYTES: u64 = 64 << 20;

fn corrupt(detail: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, detail)
}

/// Offset of the catalog from the volume header in `head` (start of the device); `None` if
/// there is no VSS header or it names no catalog.
fn catalog_offset(head: &[u8]) -> Option<u64> {
    let h = head.get(HEADER_OFFSET..HEADER_OFFSET + 64)?;
    // ASSUMPTION (spec): identifier at 0, version at 16 (1 = Vista/7, 2 = Windows 8 and later),
    // record type 1 at 20, catalog offset at 48 (0 = no catalog). Other versions are not read.
    if h[..16] != VSS_ID || !matches!(le32(h, 16), 1 | 2) || le32(h, 20) != REC_VOLUME_HEADER {
        return None;
    }
    Some(le64(h, 48)).filter(|&o| o != 0)
}

/// Reads a 16 KiB block and checks identifier and record type. Returns the block and the
/// offset of the next block in the chain (0 = end).
fn read_block(dev: &dyn BlockDevice, off: u64, rec: u32) -> Result<(Vec<u8>, u64)> {
    if off == 0 {
        return Err(corrupt("block offset 0"));
    }
    let b = read_vec(dev, off, BLOCK as usize, FMT)?;
    // ASSUMPTION (spec): header 128 bytes: identifier at 0, record type at 20, relative offset
    // at 24, own offset at 32, next block at 40 (relative to the volume, 0 for the last one).
    // Only identifier and record type are checked; version and own offset are not, because it
    // is unclear how strictly Windows maintains them.
    if sub(&b, 0, 16) != VSS_ID {
        return Err(corrupt(format!("block at {off} without VSS identifier")));
    }
    if le32(&b, 20) != rec {
        return Err(corrupt(format!(
            "block at {off}: record type {} instead of {rec}",
            le32(&b, 20)
        )));
    }
    let next = le64(&b, 40);
    Ok((b, next))
}

/// Follows a block chain from `first` and calls `f` with the payload (without header) of
/// each block until `f` returns `false` or the chain ends. Cycles and chains longer than
/// `max_blocks` are errors.
fn walk_chain(
    dev: &dyn BlockDevice,
    first: u64,
    rec: u32,
    max_blocks: usize,
    mut f: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<()> {
    let mut seen = HashSet::new();
    let mut off = first;
    while off != 0 {
        if seen.len() >= max_blocks {
            return Err(corrupt("block chain too long"));
        }
        if !seen.insert(off) {
            return Err(corrupt("cycle in a block chain"));
        }
        let (b, next) = read_block(dev, off, rec)?;
        if !f(b.get(BLOCK_HEADER..).unwrap_or_default())? {
            break;
        }
        off = next;
    }
    Ok(())
}

/// Location of a store according to catalog entry type 3 (offsets relative to the volume).
#[derive(Debug, Clone, Copy)]
struct StoreLoc {
    block_list: u64,
    header: u64,
    bitmap: u64,
    /// 0 = no previous bitmap.
    prev_bitmap: u64,
}

/// A shadow copy according to the catalog.
#[derive(Debug, Clone)]
struct SnapInfo {
    /// Sequential number by creation time, 1 = oldest.
    number: usize,
    volume_size: u64,
    /// Creation time as FILETIME (0 = unknown).
    created: u64,
    loc: Option<StoreLoc>,
}

/// Reads the catalog: all shadow copies, numbered in ascending order of creation time.
fn read_catalog(dev: &dyn BlockDevice, first: u64) -> Result<Vec<SnapInfo>> {
    // (store GUID, volume size, creation time)
    let mut snaps: Vec<([u8; 16], u64, u64)> = Vec::new();
    let mut locs: HashMap<[u8; 16], StoreLoc> = HashMap::new();
    walk_chain(dev, first, REC_CATALOG, MAX_CATALOG_BLOCKS, |payload| {
        for e in payload.as_chunks::<CATALOG_ENTRY>().0 {
            let mut guid = [0u8; 16];
            guid.copy_from_slice(sub(e, 16, 16));
            // ASSUMPTION (spec): entry type in the first 8 bytes; 0 = empty, 1 = unused.
            match le64(e, 0) {
                // ASSUMPTION (spec): type 2: volume size at 8, store GUID at 16, creation time
                // (FILETIME) at 48. The field at 32 ("possibly sequence number") is not used.
                2 => {
                    if snaps.len() >= MAX_SNAPSHOTS {
                        return Err(corrupt("too many shadow copies in the catalog"));
                    }
                    snaps.push((guid, le64(e, 8), le64(e, 48)));
                }
                // ASSUMPTION (spec): type 3: block list at 8, store GUID at 16, store header at
                // 32, block range list at 40, bitmap at 48, previous bitmap at 72 (0 = none).
                // The block range list only describes where the parts of the store file lie;
                // reading does not need it because the block list contains volume offsets.
                3 => {
                    // ASSUMPTION (own interpretation): for a duplicate GUID the first entry wins.
                    locs.entry(guid).or_insert(StoreLoc {
                        block_list: le64(e, 8),
                        header: le64(e, 32),
                        bitmap: le64(e, 48),
                        prev_bitmap: le64(e, 72),
                    });
                }
                _ => {}
            }
        }
        Ok(true)
    })?;
    // ASSUMPTION (own interpretation): the stores are chained by creation time ("next store"
    // = next newer shadow copy); at equal time the order in the catalog decides.
    let mut order: Vec<usize> = (0..snaps.len()).collect();
    order.sort_by_key(|&i| (snaps[i].2, i));
    Ok(order
        .into_iter()
        .enumerate()
        .map(|(n, i)| {
            let (guid, volume_size, created) = snaps[i];
            SnapInfo {
                number: n + 1,
                volume_size,
                created,
                loc: locs.get(&guid).copied(),
            }
        })
        .collect())
}

/// Block list of a store, sorted by original offset.
#[derive(Debug, Default)]
struct Store {
    /// (original offset, volume offset of the saved 16 KiB).
    regular: Vec<(u64, u64)>,
    /// Forwarders: (original offset, offset under which the block is to be looked up in the
    /// next store or in the current volume).
    forwarders: Vec<(u64, u64)>,
    /// (original offset, volume offset of the overlay data, bitmap of the valid 512-byte parts).
    overlays: Vec<(u64, u64, u32)>,
    /// Targets of the forwarders that were not superseded by a later entry.
    reverse: Vec<u64>,
}

/// Block list entry while reading.
struct Raw {
    orig: u64,
    val: u64,
    bitmap: u32,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Regular,
    Forwarder,
    Overlay,
}

fn lookup(v: &[(u64, u64)], key: u64) -> Option<u64> {
    v.binary_search_by_key(&key, |e| e.0).ok().map(|i| v[i].1)
}

impl Store {
    /// Reads store header and block list. `volume_size` limits the original offsets,
    /// the device size limits the location of the saved data.
    fn load(dev: &dyn BlockDevice, loc: &StoreLoc, volume_size: u64) -> Result<Store> {
        // The store header (record type 4) only carries descriptive data (GUIDs, computer names);
        // it is read to detect a wrong catalog entry early.
        read_block(dev, loc.header, REC_STORE_HEADER)?;

        let mut raw: Vec<Raw> = Vec::new();
        // Forwarder target → original offset ("reverse list" of the description).
        let mut reverse: HashMap<u64, u64> = HashMap::new();
        let max_blocks = MAX_DESCRIPTORS / ((BLOCK as usize - BLOCK_HEADER) / DESCRIPTOR) + 2;
        walk_chain(dev, loc.block_list, REC_BLOCK_LIST, max_blocks, |payload| {
            for d in payload.as_chunks::<DESCRIPTOR>().0 {
                // ASSUMPTION (spec): entry 32 bytes: original offset at 0 (relative to the volume),
                // offset relative to the store at 8, volume offset of the saved data at 16,
                // flags at 24, bitmap (overlay only) at 28.
                let mut orig = le64(d, 0);
                let rel = le64(d, 8);
                let data = le64(d, 16);
                let flags = le32(d, 24);
                let bitmap = le32(d, 28);
                // Empty entries fill the rest of a block.
                if orig == 0 && rel == 0 && data == 0 && flags == 0 {
                    continue;
                }
                // ASSUMPTION (spec): flag 0x04 = do not use entry. Flags 0x08–0x80 are
                // unknown and not evaluated.
                if flags & FLAG_NOT_USED != 0 {
                    continue;
                }
                let kind = if flags & FLAG_OVERLAY != 0 {
                    Kind::Overlay
                } else if flags & FLAG_FORWARDER != 0 {
                    Kind::Forwarder
                } else {
                    Kind::Regular
                };
                if kind != Kind::Overlay {
                    // ASSUMPTION (spec, section described as incomplete): if an earlier forwarder
                    // points to the original offset of this entry, the entry actually saves the
                    // forwarded block: it applies to the original offset of the forwarder, and the
                    // forwarder leaves the reverse list.
                    if let Some(o) = reverse.remove(&orig) {
                        orig = o;
                    }
                    // ASSUMPTION (spec): a forwarder to itself is ignored.
                    if kind == Kind::Forwarder && orig == rel {
                        continue;
                    }
                }
                if !orig.is_multiple_of(BLOCK) || orig >= volume_size {
                    return Err(corrupt(format!("block list: original offset {orig}")));
                }
                let val = match kind {
                    // ASSUMPTION (spec): for a forwarder the volume offset is 0; the target is in
                    // the "relative offset" field and is an original offset for the next store or
                    // the current volume.
                    Kind::Forwarder => {
                        if !rel.is_multiple_of(BLOCK) || rel >= volume_size {
                            return Err(corrupt(format!("block list: forwarder target {rel}")));
                        }
                        rel
                    }
                    Kind::Regular | Kind::Overlay => {
                        if data == 0 || data.checked_add(BLOCK).is_none_or(|e| e > dev.size()) {
                            return Err(corrupt(format!("block list: data offset {data}")));
                        }
                        data
                    }
                };
                if raw.len() >= MAX_DESCRIPTORS {
                    return Err(corrupt("block list too large"));
                }
                raw.push(Raw {
                    orig,
                    val,
                    bitmap,
                    kind,
                });
                // ASSUMPTION (spec): every forwarder goes into the reverse list (key: its
                // target) and replaces an earlier one with the same target there.
                if kind == Kind::Forwarder {
                    reverse.insert(rel, orig);
                }
            }
            Ok(true)
        })?;

        // Resolve several entries for the same original offset in list order
        // (stable sort).
        raw.sort_by_key(|r| r.orig);
        let mut st = Store::default();
        let mut i = 0;
        while i < raw.len() {
            let orig = raw[i].orig;
            let mut main: Option<(Kind, u64)> = None;
            let mut overlay: Option<(u64, u32)> = None;
            while let Some(r) = raw.get(i).filter(|r| r.orig == orig) {
                match r.kind {
                    // ASSUMPTION (spec): a further overlay entry extends the bitmap of the
                    // existing one; its data offset stays.
                    Kind::Overlay => match &mut overlay {
                        Some((_, bm)) => *bm |= r.bitmap,
                        None => overlay = Some((r.val, r.bitmap)),
                    },
                    // ASSUMPTION (own interpretation, left open in the description): with several
                    // non-overlay entries the last one wins; an overlay remains alongside it.
                    k => main = Some((k, r.val)),
                }
                i += 1;
            }
            match main {
                Some((Kind::Forwarder, to)) => st.forwarders.push((orig, to)),
                Some((_, data)) => st.regular.push((orig, data)),
                None => {}
            }
            if let Some((data, bm)) = overlay {
                st.overlays.push((orig, data, bm));
            }
        }
        st.reverse = reverse.into_keys().collect();
        st.reverse.sort_unstable();
        Ok(st)
    }
}

/// Bitmaps of the newest store: bit set = block unused.
struct Unused {
    current: Vec<u8>,
    previous: Option<Vec<u8>>,
}

fn flagged(bitmap: &[u8], block: u64) -> bool {
    usize::try_from(block / 8)
        .ok()
        .and_then(|i| bitmap.get(i))
        .is_some_and(|b| b >> (block % 8) & 1 == 1)
}

/// Reads a bitmap chain (record type 6), at most as many bytes as the volume has blocks.
/// Missing bytes at the end count as "used".
fn load_bitmap(dev: &dyn BlockDevice, off: u64, volume_size: u64) -> Result<Vec<u8>> {
    let need = volume_size.div_ceil(BLOCK).div_ceil(8);
    if need > MAX_BITMAP_BYTES {
        return Err(corrupt("bitmap too large"));
    }
    let need = need as usize;
    let per_block = BLOCK as usize - BLOCK_HEADER;
    let mut out = Vec::new();
    walk_chain(dev, off, REC_BITMAP, need / per_block + 2, |payload| {
        let take = payload.len().min(need - out.len());
        out.extend_from_slice(&payload[..take]);
        Ok(out.len() < need)
    })?;
    Ok(out)
}

impl Unused {
    fn load(dev: &dyn BlockDevice, loc: &StoreLoc, volume_size: u64) -> Option<Unused> {
        // An unreadable bitmap is no reason to discard the shadow copy: without it
        // unused blocks are read from the current volume instead of as zeros.
        let current = load_bitmap(dev, loc.bitmap, volume_size).ok()?;
        // ASSUMPTION (spec): "If a bit is set, the block counts as unused" (least significant
        // bit first). Cross-check, because an inverted meaning would zero almost the whole volume:
        // block 0 (NTFS boot sector) is always in use. If the bitmap calls it unused, it is
        // not applied.
        if flagged(&current, 0) {
            return None;
        }
        let previous = if loc.prev_bitmap != 0 {
            // Previous bitmap named but unreadable: zero nothing (see `SnapDev`).
            Some(load_bitmap(dev, loc.prev_bitmap, volume_size).ok()?)
        } else {
            None
        };
        Some(Unused { current, previous })
    }

    fn is_unused(&self, block: u64) -> bool {
        flagged(&self.current, block) && self.previous.as_ref().is_none_or(|p| flagged(p, block))
    }
}

/// View of the volume at the time of a shadow copy.
pub(crate) struct SnapDev {
    base: Arc<dyn BlockDevice>,
    size: u64,
    /// Own store first, then the newer ones in chronological order.
    chain: Vec<Arc<Store>>,
    /// Only for the newest shadow copy.
    unused: Option<Unused>,
}

/// Where a piece of a block comes from.
enum Source {
    Volume(u64),
    Zero,
}

impl SnapDev {
    /// Resolves `len` bytes from `off` (at most up to the end of the 16 KiB block); returns
    /// the source and the length it applies to.
    fn resolve(&self, off: u64, len: u64) -> (Source, u64) {
        let inb = off % BLOCK;
        let mut orig = off - inb;
        let mut len = len.min(BLOCK - inb);
        let mut forwarded = false;
        // ASSUMPTION (spec, read process): entry present in the store → data from there;
        // forwarder → continue searching under the target offset in the next store; no entry →
        // next store; after the newest store → current volume.
        for (i, st) in self.chain.iter().enumerate() {
            // ASSUMPTION (spec): overlays only apply in the store of the shadow copy being read
            // ("active store"). One bit of the bitmap stands for 512 bytes, least significant bit
            // first; the overlay data lie at the same position within their 16 KiB block.
            // ASSUMPTION (own interpretation): parts without a set bit are resolved as if
            // the overlay did not exist.
            if i == 0
                && let Ok(k) = st.overlays.binary_search_by_key(&orig, |e| e.0)
            {
                let (_, data, bm) = st.overlays[k];
                len = len.min(OVERLAY_UNIT - inb % OVERLAY_UNIT);
                if bm >> (inb / OVERLAY_UNIT) & 1 == 1 {
                    return (Source::Volume(data + inb), len);
                }
            }
            if let Some(data) = lookup(&st.regular, orig) {
                return (Source::Volume(data + inb), len);
            }
            if let Some(to) = lookup(&st.forwarders, orig) {
                orig = to;
                forwarded = true;
            }
        }
        // ASSUMPTION (own interpretation): a forwarder without a (further) hit points to the
        // current volume. Its target was unused at the time of the shadow copy, so it must not
        // be zeroed because of the bitmap.
        // ASSUMPTION (spec): the same applies to offsets that are the target of a forwarder
        // (reverse list). The description does not say which store is meant; all stores of
        // the chain are checked (zeroes too little rather than too much).
        if forwarded
            || self
                .chain
                .iter()
                .any(|st| st.reverse.binary_search(&orig).is_ok())
        {
            return (Source::Volume(orig + inb), len);
        }
        // ASSUMPTION (spec): zeroing only happens in the newest shadow copy, if the block is
        // listed as unused in its bitmap and – if present – in the previous bitmap.
        // Older shadow copies read such blocks from the current volume (their content is
        // undefined according to the description).
        if self
            .unused
            .as_ref()
            .is_some_and(|u| u.is_unused(orig / BLOCK))
        {
            return (Source::Zero, len);
        }
        (Source::Volume(orig + inb), len)
    }
}

impl BlockDevice for SnapDev {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - offset);
        let (src, len) = self.resolve(offset, want);
        // Following blocks that continue the same source contiguously are served in the same
        // call: otherwise every read is cut into 16 KiB pieces (one device access each).
        let mut total = len;
        while total < want {
            let (next, l) = self.resolve(offset + total, want - total);
            let continues = match (&src, &next) {
                (Source::Zero, Source::Zero) => true,
                (Source::Volume(a), Source::Volume(b)) => a.checked_add(total) == Some(*b),
                _ => false,
            };
            if !continues {
                break;
            }
            total += l;
        }
        let n = len as usize;
        let total = total as usize;
        match src {
            Source::Zero => {
                buf[..total].fill(0);
                Ok(total)
            }
            Source::Volume(pos) => {
                // Not `read_at`: a short read at the end of the device would mean "end of the
                // shadow copy" here. If the merged range fails, only the first piece counts
                // (as before merging), so that an error further on surfaces in the next call.
                if total > n && self.base.read_exact_at(pos, &mut buf[..total]).is_ok() {
                    return Ok(total);
                }
                self.base.read_exact_at(pos, &mut buf[..n])?;
                Ok(n)
            }
        }
    }
}

/// Opens the shadow copies of a volume one after another, newest first. Every store is
/// read once and shared by the views of the older shadow copies.
struct Opener {
    dev: Arc<dyn BlockDevice>,
    infos: Vec<SnapInfo>,
    /// Stores of the already opened (newer) shadow copies, newest first.
    newer: Vec<Arc<Store>>,
    opened: usize,
    /// Why older shadow copies are missing, once [`Opener::next`] has stopped before the end.
    stopped: Option<String>,
}

impl Opener {
    fn new(dev: Arc<dyn BlockDevice>, infos: Vec<SnapInfo>) -> Opener {
        Opener {
            dev,
            infos,
            newer: Vec::new(),
            opened: 0,
            stopped: None,
        }
    }

    /// Ends the chain at a shadow copy whose store cannot be read.
    fn stop(&mut self, info: &SnapInfo, why: &str) -> Option<(SnapInfo, SnapDev)> {
        self.stopped = Some(format!(
            "Shadow copy {}: store not readable ({why}); this shadow copy and {} older one(s) are missing",
            info.number,
            self.infos.len()
        ));
        self.infos.clear();
        None
    }

    /// Next older shadow copy; `None` if none follows, the upper limit is reached
    /// or a store is unreadable (then all older ones lack a link of the chain).
    fn next(&mut self) -> Option<(SnapInfo, SnapDev)> {
        if self.opened >= MAX_STORES {
            if !self.infos.is_empty() {
                self.stopped = Some(format!(
                    "{} older shadow copies not read (at most {MAX_STORES} are)",
                    self.infos.len()
                ));
                self.infos.clear();
            }
            return None;
        }
        let info = self.infos.pop()?;
        // Without a store location the chain of all older shadow copies is broken too.
        let Some(loc) = info.loc else {
            return self.stop(&info, "its store is missing in the catalog");
        };
        // ASSUMPTION (own interpretation): the volume size from the catalog applies as far as it
        // lies within the device; otherwise the device size.
        let size = match info.volume_size {
            0 => self.dev.size(),
            s => s.min(self.dev.size()),
        };
        let store = match Store::load(self.dev.as_ref(), &loc, size) {
            Ok(s) => Arc::new(s),
            Err(e) => return self.stop(&info, &e.to_string()),
        };
        let unused = if self.newer.is_empty() {
            Unused::load(self.dev.as_ref(), &loc, size)
        } else {
            None
        };
        self.newer.push(store);
        self.opened += 1;
        let chain = self.newer.iter().rev().cloned().collect();
        Some((
            info,
            SnapDev {
                base: self.dev.clone(),
                size,
                chain,
                unused,
            },
        ))
    }
}

/// Opens the NTFS on `dev` and – if `head` shows a VSS header with a non-empty catalog –
/// mounts the shadow copies. Errors in the VSS structures never prevent opening:
/// the NTFS is then returned on its own, with a note.
pub(crate) fn open_ntfs(dev: Arc<dyn BlockDevice>, head: &[u8]) -> Result<Box<dyn FileSystem>> {
    let cur = Ntfs::open(dev.clone())?;
    let infos = match catalog_offset(head).map(|off| read_catalog(dev.as_ref(), off)) {
        Some(Ok(infos)) if !infos.is_empty() => infos,
        Some(Err(e)) => {
            let mut fs = VssNtfs::build(dev, cur, Vec::new());
            fs.notes.push(format!(
                "Catalog of the shadow copies not readable ({e}), the shadow copies are missing"
            ));
            return Ok(Box::new(fs));
        }
        _ => return Ok(Box::new(cur)),
    };
    Ok(Box::new(VssNtfs::build(dev, cur, infos)))
}

/// A shadow copy of a volume as named by the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    /// Sequential number by creation time, 1 = oldest (as in `[deleted]/vss-<n>`).
    pub number: usize,
    /// Creation time in Unix seconds (UTC), if known.
    pub created: Option<i64>,
    /// Size of the volume at the time of the shadow copy.
    pub size: u64,
    /// Whether the store is described readably (otherwise the shadow copy cannot be opened).
    pub readable: bool,
}

/// The shadow copies of an NTFS volume, opened individually and only on demand (ADR 0061:
/// browsing a live system). [`open_ntfs`] by contrast reads all of them at once.
pub struct Snapshots {
    dev: Arc<dyn BlockDevice>,
    infos: Vec<SnapInfo>,
}

impl Snapshots {
    /// Reads only volume header and catalog; `None` if `dev` is not an NTFS with shadow copies.
    pub fn read(dev: Arc<dyn BlockDevice>) -> Option<Snapshots> {
        let len = usize::try_from((HEADER_OFFSET as u64 + 512).min(dev.size())).ok()?;
        let head = read_vec(dev.as_ref(), 0, len, FMT).ok()?;
        if !super::ntfs::detect(&head) {
            return None;
        }
        let infos = read_catalog(dev.as_ref(), catalog_offset(&head)?).ok()?;
        (!infos.is_empty()).then_some(Snapshots { dev, infos })
    }

    /// All shadow copies, oldest first.
    pub fn list(&self) -> Vec<SnapshotInfo> {
        self.infos
            .iter()
            .map(|i| SnapshotInfo {
                number: i.number,
                created: filetime(i.created),
                size: i.volume_size,
                readable: i.loc.is_some(),
            })
            .collect()
    }

    /// Opens the NTFS in the state of shadow copy `number` (without journals). The stores of
    /// all newer shadow copies are read as well: its view goes through them.
    pub fn open(&self, number: usize) -> Result<Box<dyn FileSystem>> {
        if !self.infos.iter().any(|i| i.number == number) {
            return Err(corrupt(format!("no shadow copy {number}")));
        }
        let mut opener = Opener::new(self.dev.clone(), self.infos.clone());
        while let Some((info, snap)) = opener.next() {
            if info.number == number {
                return Ok(Box::new(Ntfs::open_with(Arc::new(snap), false)?));
            }
        }
        Err(corrupt(format!(
            "shadow copy {number} not readable (store missing, damaged or more than {MAX_STORES} newer ones)"
        )))
    }

    /// The versions of shadow copy `number` compared with `diff` – the same entries as
    /// [`Snapshots::open`] followed by [`VersionDiff::add`] – and a file system that
    /// knows only these files (under their path in the shadow copy, for `open()` and
    /// `allocated()`). Needs a fraction of the memory of [`Snapshots::open`] because the
    /// full index of the old state is never built; intended for comparing all
    /// shadow copies one after another (newest first).
    pub fn versions(
        &self,
        number: usize,
        diff: &mut VersionDiff<'_>,
    ) -> Result<(Vec<Entry>, Box<dyn FileSystem>)> {
        if !self.infos.iter().any(|i| i.number == number) {
            return Err(corrupt(format!("no shadow copy {number}")));
        }
        let mut opener = Opener::new(self.dev.clone(), self.infos.clone());
        while let Some((info, snap)) = opener.next() {
            if info.number == number {
                let (mut fs, add) = snapshot_versions(Arc::new(snap), number, diff)?;
                // The reader keeps the files under their path in the shadow copy.
                let prefix = DELETED_DIR.len() + state_name(number).len() + 2;
                let (entries, items): (Vec<Entry>, Vec<(Entry, Loc)>) = add
                    .into_iter()
                    .map(|(d, loc)| {
                        let own = Entry {
                            path: d.path.get(prefix..).unwrap_or_default().to_string(),
                            deleted: None,
                            ..d.clone()
                        };
                        (d, (own, loc))
                    })
                    .unzip();
                fs.set_index(items);
                return Ok((entries, Box::new(fs)));
            }
        }
        Err(corrupt(format!(
            "shadow copy {number} not readable (store missing, damaged or more than {MAX_STORES} newer ones)"
        )))
    }
}

/// Determines the versions from shadow copies (ADR 0064): a file of a shadow copy is
/// returned if it does not exist today or differs from the next newer known state
/// (size or modification time). The shadow copies come newest first. Identical versions
/// in several shadow copies thus appear only once, from the newest. Deleted files
/// within a shadow copy, NTFS metadata files of the root (`$MFT` …) and the stores themselves
/// (`System Volume Information/`) are left out.
pub struct VersionDiff<'a> {
    current: &'a [Entry],
    /// Path → (size, modification time) of the newest version already returned.
    newer: HashMap<String, (u64, Option<i64>)>,
}

impl<'a> VersionDiff<'a> {
    /// `current`: the entries of the current state, sorted.
    pub fn new(current: &'a [Entry]) -> VersionDiff<'a> {
        VersionDiff {
            current,
            newer: HashMap::new(),
        }
    }

    /// Versions from shadow copy `number` as `[deleted]/vss-<n>/<path>`.
    pub fn add(&mut self, number: usize, snap: &[Entry]) -> Vec<Entry> {
        let state = state_name(number);
        let mut out = Vec::new();
        for e in snap {
            if let Some(d) = self.check(&state, e) {
                self.newer.insert(e.path.clone(), (e.size, e.mtime));
                out.push(d);
            }
        }
        out
    }

    /// The version for entry `e` of a shadow copy (state `state`), if it is one;
    /// it is not recorded here.
    fn check(&self, state: &str, e: &Entry) -> Option<Entry> {
        if e.deleted.is_some()
            || (e.path.starts_with('$') && !e.path.contains('/'))
            || e.path.starts_with("System Volume Information/")
        {
            return None;
        }
        let reference = self.newer.get(&e.path).copied().or_else(|| {
            self.current
                .binary_search_by(|x| x.path.as_str().cmp(&e.path))
                .ok()
                .map(|i| (self.current[i].size, self.current[i].mtime))
        });
        if reference == Some((e.size, e.mtime)) {
            return None;
        }
        let mut d = Entry::deleted(state, &e.path, e.size);
        d.mtime = e.mtime;
        d.ctime = e.ctime;
        d.atime = e.atime;
        d.btime = e.btime;
        d.inode = e.inode.clone();
        d.attributes = e.attributes;
        d.stream = e.stream.clone();
        Some(d)
    }

    /// All paths for which a shadow copy has returned a version.
    pub fn into_paths(self) -> HashSet<String> {
        self.newer.into_keys().collect()
    }
}

fn state_name(number: usize) -> String {
    format!("vss-{number}")
}

/// Reads shadow copy `number` (view `dev`) and returns its versions compared with `diff`,
/// sorted by path and with locator, together with the reader for them (without its own index).
/// The result equals `Ntfs::open_with(dev, false)` followed by [`VersionDiff::add`]; but the
/// full index of the old state is never held in memory, and only what contributes a version
/// remains. On error `diff` stays unchanged.
fn snapshot_versions(
    dev: Arc<dyn BlockDevice>,
    number: usize,
    diff: &mut VersionDiff,
) -> Result<(Ntfs, Vec<(Entry, Loc)>)> {
    let state = state_name(number);
    let (mut fs, unique) = Ntfs::open_selected(dev.clone(), &mut |e| diff.check(&state, e))?;
    // `[deleted]/vss-<n>/` before the path in the shadow copy.
    let prefix = DELETED_DIR.len() + state.len() + 2;
    if !unique {
        // Two entries with the same path: only the full reader knows which one applies.
        let mut fs = Ntfs::open_with(dev, false)?;
        let add = diff.add(number, fs.entries());
        let add = add
            .into_iter()
            .filter_map(|d| {
                let loc = fs.loc(d.path.get(prefix..)?)?.clone();
                Some((d, loc))
            })
            .collect();
        fs.take_index();
        return Ok((fs, add));
    }
    // The index is sorted by the path of the version.
    let add = fs.take_index().into_items();
    for (d, _) in &add {
        if let Some(orig) = d.path.get(prefix..) {
            diff.newer.insert(orig.to_string(), (d.size, d.mtime));
        }
    }
    Ok((fs, add))
}

/// NTFS with the files that only exist in shadow copies.
struct VssNtfs {
    /// Reader of the current state; its entries are in `index`.
    cur: Ntfs,
    /// Shadow copies that contribute entries: (number, reader of the old state, without index).
    snaps: Vec<(usize, Ntfs)>,
    /// Entries of the current state and of the shadow copies, sorted, with their locators.
    /// An entry with state `vss-<n>` belongs to the reader of shadow copy `n`.
    index: Index<Loc>,
    /// Entries of the current state that are dropped next to a version from a shadow copy
    /// (bare names): no longer in `entries()`, but still readable via their path.
    hidden: Index<Loc>,
    /// Notes from building: unreadable shadow copies, notes from shadow copies
    /// that contribute no entries (and are therefore not in `snaps`).
    notes: Vec<String>,
}

/// Maximum number of notes passed on (as for the NTFS reader).
const MAX_WARNINGS: usize = 100;

impl VssNtfs {
    fn build(dev: Arc<dyn BlockDevice>, mut cur: Ntfs, infos: Vec<SnapInfo>) -> VssNtfs {
        // Versions from the shadow copies; the entries of the current state stay in `cur`
        // until the end (no second copy of the whole list).
        let mut added: Vec<(Entry, Loc)> = Vec::new();
        let mut snaps = Vec::new();
        let mut notes = Vec::new();
        let current = cur.entries().len();
        let mut diff = VersionDiff::new(cur.entries());
        let mut opener = Opener::new(dev, infos);
        while let Some((info, snap)) = opener.next() {
            // An unreadable NTFS in this shadow copy does not affect the older ones.
            let (fs, mut add) = match snapshot_versions(Arc::new(snap), info.number, &mut diff) {
                Ok(x) => x,
                Err(e) => {
                    notes.push(format!("Shadow copy {}: not readable ({e})", info.number));
                    continue;
                }
            };
            let room = MAX_ENTRIES.saturating_sub(current + added.len());
            add.truncate(room);
            if !add.is_empty() {
                added.extend(add);
                snaps.push((info.number, fs));
            } else {
                notes.extend(snap_warnings(info.number, &fs));
            }
        }
        notes.extend(opener.stopped);
        let seen = diff.into_paths();
        let mut index = cur.take_index();
        // If a shadow copy knows the file including content, a bare name of the same file
        // from the journals or an MFT remnant without content is only a second, poorer record.
        let mut hidden = Vec::new();
        if !seen.is_empty() {
            hidden = index.remove(|e| {
                let Some(state) = e.deleted.as_deref() else {
                    return false;
                };
                let names_only =
                    matches!(state, "usn" | "i30" | "logfile") || (state == "mft" && e.size == 0);
                let orig = e
                    .path
                    .strip_prefix(DELETED_DIR)
                    .and_then(|r| r.strip_prefix('/'))
                    .and_then(|r| r.split_once('/'))
                    .map(|(_, o)| o);
                names_only && orig.is_some_and(|o| seen.contains(o))
            });
        }
        VssNtfs {
            cur,
            snaps,
            index: index.merge(added),
            hidden: Index::new(hidden),
            notes,
        }
    }

    /// Reader and locator for a path from `entries()`; the second value says whether the file
    /// comes from a shadow copy.
    fn locate(&self, path: &str) -> Result<(&Ntfs, &Loc, bool)> {
        let Some((e, loc)) = self.index.find(path) else {
            return Ok((&self.cur, self.hidden.get(path)?, false));
        };
        let snap = e
            .deleted
            .as_deref()
            .and_then(|s| s.strip_prefix("vss-"))
            .and_then(|n| n.parse::<usize>().ok());
        match snap {
            Some(n) => {
                let fs = self.snaps.iter().find(|s| s.0 == n).map(|s| &s.1);
                let fs = fs.ok_or_else(|| ImageError::NoSuchFile(path.to_string()))?;
                Ok((fs, loc, true))
            }
            None => Ok((&self.cur, loc, false)),
        }
    }
}

impl FileSystem for VssNtfs {
    fn kind(&self) -> &'static str {
        self.cur.kind()
    }

    /// Label and serial number of the current volume (without this they would be missing for
    /// every NTFS with shadow copies).
    fn volume_info(&self) -> super::VolumeInfo {
        self.cur.volume_info()
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let (fs, loc, _) = self.locate(path)?;
        fs.open_loc(loc)
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let (fs, loc, _) = self.locate(path).ok()?;
        fs.allocated_loc(loc)
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        // Offsets of a shadow copy do not apply to the current volume.
        match self.locate(path).ok()? {
            (_, _, true) => None,
            (_, loc, false) => loc.data_offset(),
        }
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        self.cur.unallocated()
    }

    /// Notes of the current NTFS, then those of the shadow copies (prefixed with their number),
    /// without repetitions, at most [`MAX_WARNINGS`]. Read at runtime: the NTFS reader
    /// reports some damage only when a file is opened.
    fn warnings(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.cur
            .warnings()
            .into_iter()
            .chain(self.notes.iter().cloned())
            .chain(self.snaps.iter().flat_map(|(n, fs)| snap_warnings(*n, fs)))
            .filter(|w| seen.insert(w.clone()))
            .take(MAX_WARNINGS)
            .collect()
    }
}

/// Notes of the NTFS of a shadow copy, prefixed with its number.
fn snap_warnings(number: usize, fs: &Ntfs) -> Vec<String> {
    fs.warnings()
        .into_iter()
        .map(|w| format!("Shadow copy {number}: {w}"))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
