//! HFS (Mac OS Standard, "classic" HFS), read-only, following Apple "Inside Macintosh: Files"
//! (1992), chapter 2 "File Manager", section "Data Organization on Volumes" (master
//! directory block, B*-trees, catalog and extents overflow file).
//!
//! - Master directory block (MDB) at byte 1024, signature `BD`. An HFS wrapper with
//!   embedded HFS+ (`drEmbedSigWord` = `H+`) belongs to `hfsplus` – here `Ok(None)`.
//! - Extents overflow and catalog B-tree (512-byte nodes), both via their three extents in the
//!   MDB plus (catalog) overflow extents. Leaves via the `ndFLink` chain, cycle-safe.
//! - Files: data fork under the path, a non-empty resource fork as a separate entry
//!   `<path>:rsrc` (like NTFS ADS `file:stream`; `:` cannot occur in HFS names, it is
//!   the path separator). Three extents each in the catalog record, more from the extents overflow tree.
//! - Names: Str31 in MacRoman → UTF-8; `/` in names becomes `:` as under macOS.
//! - Times: seconds since 1904-01-01 in the **local time** of the writing computer (HFS has
//!   no time zone). They are converted without time zone correction, i.e. as if they were
//!   UTC; the actual zone cannot be determined from the image. HFS has no ctime/atime.
//!
//! Deleted files: on deletion the B-tree shifts the following records in the leaf node
//! together; the old record stays in the free area behind the records until it is
//! overwritten. Likewise, leaf nodes the tree frees (map record) keep
//! their content. The search covers (a) the slack of allocated leaf nodes and (b) nodes free
//! according to the map record with a valid leaf descriptor, looking for file records
//! (`cdrFilRec`) with a plausible key, lengths and extents inside the volume. File IDs
//! that are still allocated (old copies after node splits) are skipped. The path follows
//! the parent ID as long as that folder still exists, otherwise `cnid-<parent-id>/<name>`. The
//! data blocks may have been reallocated in the meantime; whatever is there is read.

pub(super) mod common;
mod macroman;

use super::FileSystem;
use super::util::{
    Index, MAX_DEPTH, MAX_META_READ, Run, RunList, RunReader, be16, be32, check_count, check_size,
    join, sub, valid_name,
};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use common::{Child, add_map_bits, hfs_time};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const FMT: &str = "hfs";
const MDB_OFF: u64 = 1024;
const SIG_HFS: u16 = 0x4244; // "BD"
const SIG_HFSPLUS: u16 = 0x482B; // "H+"
const ROOT_DIR_ID: u32 = 2;
const EXTENTS_FILE_ID: u32 = 3;
const CATALOG_FILE_ID: u32 = 4;
/// First catalog ID for user files.
const FIRST_USER_ID: u32 = 16;
const DIR_RECORD: u8 = 1;
const FILE_RECORD: u8 = 2;
const FILE_RECORD_LEN: usize = 102;
const DATA_FORK: u8 = 0x00;
const RSRC_FORK: u8 = 0xFF;
const NODE_LEAF: i8 = -1;
const NODE_MAP: i8 = 2;
/// Upper limit for deleted finds (protection against garbage in huge catalogs).
const MAX_DELETED: usize = 100_000;
/// Upper limit of overflow records per fork.
const MAX_OVERFLOW_PER_FORK: usize = 1 << 16;
/// State for deleted files (`[deleted]/catalog/…`).
const DELETED_STATE: &str = "catalog";

/// Recognises HFS by its MDB and opens it. An HFS wrapper with HFS+ belongs to `hfsplus`.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    let mdb = sub(head, MDB_OFF as usize, 162);
    if mdb.len() < 162 || be16(mdb, 0) != SIG_HFS || be16(mdb, 0x7C) == SIG_HFSPLUS {
        return Ok(None);
    }
    // "BD" alone is a weak signature: block size and block count must fit.
    let al_blk_size = be32(mdb, 0x14);
    if al_blk_size == 0 || !al_blk_size.is_multiple_of(512) || be16(mdb, 0x12) == 0 {
        return Ok(None);
    }
    Ok(Some(Box::new(Hfs::open(dev.clone(), mdb)?)))
}

/// A fork: logical and physical length, three extents (start block, count).
#[derive(Debug, Clone, Copy)]
struct Fork {
    size: u64,
    phys: u64,
    extents: [(u16, u16); 3],
}

fn fork(size: u32, phys: u32, ext: &[u8]) -> Fork {
    let mut extents = [(0u16, 0u16); 3];
    for (i, e) in extents.iter_mut().enumerate() {
        *e = (be16(ext, i * 4), be16(ext, i * 4 + 2));
    }
    Fork {
        size: size as u64,
        phys: phys as u64,
        extents,
    }
}

/// (file ID, fork type) → [(first logical block, extents)].
type Overflow = HashMap<(u32, u8), Vec<(u16, [(u16, u16); 3])>>;

/// Location of an entry: file ID, fork type, fork.
struct Loc {
    id: u32,
    fork_type: u8,
    fork: Fork,
}

pub(crate) struct Hfs {
    dev: Arc<dyn BlockDevice>,
    /// Byte offset of allocation block 0 (`drAlBlSt` × 512).
    first_block: u64,
    /// Byte offset of the volume bitmap (`drVBMSt` × 512).
    bitmap: u64,
    block_size: u64,
    total_blocks: u32,
    overflow: Overflow,
    index: Index<Loc>,
    /// Notes on skipped damaged areas (at most 100).
    warnings: std::sync::Mutex<Vec<String>>,
}

/// A B*-tree, entirely in memory (HFS catalogs are small).
struct BTree {
    data: Vec<u8>,
    node_size: usize,
    first_leaf: u32,
    total_nodes: u32,
}

impl BTree {
    fn node(&self, n: u32) -> Option<&[u8]> {
        if n >= self.total_nodes {
            return None;
        }
        let start = (n as usize).checked_mul(self.node_size)?;
        self.data.get(start..start.checked_add(self.node_size)?)
    }

    /// Record offsets of a node (ascending, checked); `None` for a broken table.
    fn offsets(node: &[u8]) -> Option<Vec<usize>> {
        let nrec = be16(node, 10) as usize;
        let ns = node.len();
        let table = 2 * (nrec + 1);
        if 14 + table > ns {
            return None;
        }
        let mut out = Vec::with_capacity(nrec + 1);
        for i in 0..=nrec {
            let o = be16(node, ns - 2 * (i + 1)) as usize;
            if o < 14 || o > ns - table || out.last().is_some_and(|&p| o < p) {
                return None;
            }
            out.push(o);
        }
        Some(out)
    }

    /// Records of a node.
    fn records(node: &[u8]) -> Vec<&[u8]> {
        let Some(offs) = Self::offsets(node) else {
            return Vec::new();
        };
        offs.windows(2)
            .filter_map(|w| node.get(w[0]..w[1]))
            .filter(|r| !r.is_empty())
            .collect()
    }

    /// Leaf nodes in chain order (cycle-safe). If the chain breaks (node
    /// outside, non-leaf, cycle), the remaining leaf nodes allocated according to the map record
    /// follow in node order, together with a damage note.
    fn leaves(&self) -> (Vec<u32>, Option<String>) {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut n = self.first_leaf;
        let mut broken = None;
        while n != 0 {
            if !seen.insert(n) {
                broken = Some(format!("cycle in the leaf chain at node {n}"));
                break;
            }
            let Some(node) = self.node(n) else {
                broken = Some(format!("leaf node {n} outside the B-tree"));
                break;
            };
            if node[8] as i8 != NODE_LEAF {
                broken = Some(format!("leaf chain contains a non-leaf (node {n})"));
                break;
            }
            out.push(n);
            n = be32(node, 0);
        }
        if broken.is_some()
            && let Some(map) = self.node_map()
        {
            for (i, used) in map.iter().enumerate().skip(1) {
                let i = i as u32;
                if *used
                    && !seen.contains(&i)
                    && let Some(node) = self.node(i)
                    && node[8] as i8 == NODE_LEAF
                    && node[9] == 1
                {
                    out.push(i);
                }
            }
        }
        (out, broken)
    }

    /// Allocation bitmap of the nodes from the header node and the map nodes; `None` if
    /// it is not readable.
    fn node_map(&self) -> Option<Vec<bool>> {
        let total = self.total_nodes as usize;
        let mut used = vec![false; total];
        let mut bit = 0usize;
        let mut add = |bytes: &[u8], bit: &mut usize| add_map_bits(&mut used, bit, bytes);
        let header = self.node(0)?;
        let recs = Self::records(header);
        add(recs.get(2)?, &mut bit);
        let mut n = be32(header, 0);
        let mut seen = HashSet::new();
        while n != 0 && bit < total && seen.insert(n) {
            let node = self.node(n)?;
            if node[8] as i8 != NODE_MAP {
                return None;
            }
            add(Self::records(node).first()?, &mut bit);
            n = be32(node, 0);
        }
        Some(used)
    }
}

/// A file record (`cdrFilRec`) with the fields FLOW needs.
struct FileRec {
    id: u32,
    data: Fork,
    rsrc: Fork,
    btime: u32,
    mtime: u32,
}

fn file_rec(d: &[u8]) -> Option<FileRec> {
    if d.len() < FILE_RECORD_LEN || d[0] != FILE_RECORD {
        return None;
    }
    Some(FileRec {
        id: be32(d, 20),
        data: fork(be32(d, 26), be32(d, 30), sub(d, 74, 12)),
        rsrc: fork(be32(d, 36), be32(d, 40), sub(d, 86, 12)),
        btime: be32(d, 44),
        mtime: be32(d, 48),
    })
}

/// Catalog key: (parent ID, name bytes, offset of the data in the record).
fn cat_key(r: &[u8]) -> Option<(u32, &[u8], usize)> {
    let kl = *r.first()? as usize;
    if kl < 6 {
        return None;
    }
    let nl = (*r.get(6)? as usize).min(31);
    if 6 + nl > kl {
        return None;
    }
    let name = r.get(7..7 + nl)?;
    // Data aligned to an even address.
    let off = (1 + kl).next_multiple_of(2);
    (off <= r.len()).then_some((be32(r, 2), name, off))
}

/// HFS name as a POSIX path segment: MacRoman → UTF-8, `/` → `:` (as macOS).
fn posix_name(raw: &[u8]) -> String {
    common::posix_name(&macroman::decode(raw))
}

impl Hfs {
    fn open(dev: Arc<dyn BlockDevice>, mdb: &[u8]) -> Result<Hfs> {
        let block_size = be32(mdb, 0x14) as u64;
        let mut fs = Hfs {
            dev,
            first_block: be16(mdb, 0x1C) as u64 * 512,
            bitmap: be16(mdb, 0x0E) as u64 * 512,
            block_size,
            total_blocks: be16(mdb, 0x12) as u32,
            overflow: HashMap::new(),
            index: Index::new(Vec::new()),
            warnings: std::sync::Mutex::new(Vec::new()),
        };
        // A broken extents overflow tree only costs continuation extents, not the volume.
        match fs.load_tree(
            fork(be32(mdb, 0x82), be32(mdb, 0x82), sub(mdb, 0x86, 12)),
            EXTENTS_FILE_ID,
        ) {
            Ok(xt) => fs.overflow = read_overflow(&xt),
            Err(e) => fs.warn(format!("extents overflow tree: {e}")),
        }
        let ct = fs.load_tree(
            fork(be32(mdb, 0x92), be32(mdb, 0x92), sub(mdb, 0x96, 12)),
            CATALOG_FILE_ID,
        )?;
        fs.index = Index::new(fs.walk(&ct)?);
        Ok(fs)
    }

    fn warn(&self, msg: String) {
        if let Ok(mut w) = self.warnings.lock()
            && w.len() < 100
        {
            w.push(msg);
        }
    }

    fn volume_bytes(&self) -> u64 {
        self.total_blocks as u64 * self.block_size
    }

    /// Runs of a fork including overflow extents.
    fn runs(&self, f: &Fork, id: u32, fork_type: u8) -> Result<Vec<Run>> {
        if f.size > self.volume_bytes() {
            return Err(ImageError::corrupt(
                FMT,
                format!("fork larger than the volume ({} bytes)", f.size),
            ));
        }
        let mut rl = RunList::new();
        let mut lblk = 0u64;
        let mut add = |exts: &[(u16, u16)], lblk: &mut u64| {
            for &(start, count) in exts {
                if count == 0 {
                    continue;
                }
                if start as u32 + count as u32 <= self.total_blocks {
                    rl.push(
                        *lblk * self.block_size,
                        count as u64 * self.block_size,
                        Some(self.first_block + start as u64 * self.block_size),
                    );
                }
                *lblk += count as u64;
            }
        };
        add(&f.extents, &mut lblk);
        if lblk * self.block_size < f.size
            && let Some(more) = self.overflow.get(&(id, fork_type))
        {
            let mut more: Vec<&(u16, [(u16, u16); 3])> = more.iter().collect();
            more.sort_by_key(|m| m.0);
            for (start, exts) in more {
                if *start as u64 >= lblk {
                    lblk = *start as u64;
                    add(exts, &mut lblk);
                }
            }
        }
        Ok(rl.finish(f.size))
    }

    /// Reads a B-tree file (extents or catalog) entirely into memory.
    fn load_tree(&self, f: Fork, id: u32) -> Result<BTree> {
        if f.size as usize > MAX_META_READ || f.size < 512 {
            return Err(ImageError::corrupt(
                FMT,
                "implausible size of a B-tree file",
            ));
        }
        let runs = self.runs(&f, id, DATA_FORK)?;
        let r = RunReader::new(self.dev.clone(), runs, f.size);
        let mut data = vec![0u8; f.size as usize];
        // Unreadable nodes stay zeros (fail as nodes), the rest of the tree counts.
        if r.read_lossy(0, &mut data) > 0 {
            self.warn(format!("B-tree file {id}: parts unreadable"));
        }
        if data[8] != 1 {
            return Err(ImageError::corrupt(FMT, "B-tree without header node"));
        }
        let h = sub(&data, 14, 106);
        let node_size = be16(h, 18) as usize;
        if !(512..=32768).contains(&node_size) || !node_size.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, "invalid node size"));
        }
        let total_nodes = be32(h, 22).min((data.len() / node_size) as u32);
        Ok(BTree {
            first_leaf: be32(h, 10),
            data,
            node_size,
            total_nodes,
        })
    }

    fn walk(&self, cat: &BTree) -> Result<Vec<(Entry, Loc)>> {
        let mut children: HashMap<u32, Vec<(String, Child)>> = HashMap::new();
        let mut files: HashMap<u32, FileRec> = HashMap::new();
        let mut count = 0usize;
        let (leaves, damage) = cat.leaves();
        if let Some(why) = damage {
            self.warn(format!("Catalog: {why}"));
        }
        for &n in &leaves {
            let Some(node) = cat.node(n) else { continue };
            for r in BTree::records(node) {
                let Some((parent, name, off)) = cat_key(r) else {
                    continue;
                };
                let d = &r[off..];
                let child = match d.first().copied() {
                    Some(DIR_RECORD) if d.len() >= 10 => Child::Folder(be32(d, 6)),
                    Some(FILE_RECORD) => match file_rec(d) {
                        Some(f) => {
                            let id = f.id;
                            if files.insert(id, f).is_some() {
                                continue; // duplicate file ID
                            }
                            Child::File(id)
                        }
                        None => continue,
                    },
                    _ => continue,
                };
                children
                    .entry(parent)
                    .or_default()
                    .push((posix_name(name), child));
                count += 1;
                check_count(count, FMT)?;
            }
        }

        let mut out = Vec::new();
        let mut folders: HashMap<u32, String> = HashMap::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(ROOT_DIR_ID, String::new(), 0usize)];
        while let Some((dir, path, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !seen.insert(dir) {
                continue;
            }
            folders.insert(dir, path.clone());
            let Some(list) = children.get(&dir) else {
                continue;
            };
            for (name, child) in list {
                if !valid_name(name) {
                    continue;
                }
                let p = join(&path, name);
                match child {
                    Child::Folder(fid) => stack.push((*fid, p, depth + 1)),
                    Child::File(id) => {
                        if let Some(f) = files.get(id) {
                            self.push_file(&mut out, f, &p, None)?;
                        }
                    }
                }
            }
        }
        self.deleted(cat, &leaves, &files, &folders, &mut out)?;
        Ok(out)
    }

    /// Append the data fork (always) and a non-empty resource fork (`:rsrc`) as entries.
    fn push_file(
        &self,
        out: &mut Vec<(Entry, Loc)>,
        f: &FileRec,
        path: &str,
        deleted: Option<&str>,
    ) -> Result<()> {
        let rsrc_path = format!("{path}:rsrc");
        for (p, fork, ft) in [
            (path, f.data, DATA_FORK),
            (rsrc_path.as_str(), f.rsrc, RSRC_FORK),
        ] {
            if ft == RSRC_FORK && fork.size == 0 {
                continue;
            }
            check_size(fork.size, FMT)?;
            let mut e = match deleted {
                Some(state) => Entry::deleted(state, p, fork.size),
                None => Entry::new(p, fork.size),
            };
            e.btime = hfs_time(f.btime);
            e.mtime = hfs_time(f.mtime);
            // Classic HFS stores local time of the writing computer (module docs).
            e.local_times = e.present_times();
            e.inode = Some(f.id.to_string());
            out.push((
                e,
                Loc {
                    id: f.id,
                    fork_type: ft,
                    fork,
                },
            ));
            check_count(out.len(), FMT)?;
        }
        Ok(())
    }

    /// Deleted file records in the slack of allocated leaves and in free leaf nodes.
    fn deleted(
        &self,
        cat: &BTree,
        leaves: &[u32],
        live: &HashMap<u32, FileRec>,
        folders: &HashMap<u32, String>,
        out: &mut Vec<(Entry, Loc)>,
    ) -> Result<()> {
        let ns = cat.node_size;
        // (node, range) – slack of allocated leaves …
        let mut regions: Vec<(u32, usize, usize)> = Vec::new();
        let leaf_set: HashSet<u32> = leaves.iter().copied().collect();
        for &n in leaves {
            if let Some(node) = cat.node(n)
                && let Some(offs) = BTree::offsets(node)
                && let Some(&free) = offs.last()
            {
                regions.push((n, free, ns - 2 * offs.len()));
            }
        }
        // … and free nodes with a valid leaf descriptor (whole record area).
        if let Some(map) = cat.node_map() {
            for (n, used) in map.iter().enumerate() {
                let n = n as u32;
                if *used || leaf_set.contains(&n) {
                    continue;
                }
                if let Some(node) = cat.node(n)
                    && node[8] as i8 == NODE_LEAF
                    && node[9] == 1
                    && (be16(node, 10) as usize) < ns / 8
                {
                    regions.push((n, 14, ns - 2));
                }
            }
        }
        let mut found: HashSet<u32> = HashSet::new();
        let mut n_found = 0usize;
        for (n, start, end) in regions {
            let Some(node) = cat.node(n) else { continue };
            let mut pos = start.next_multiple_of(2);
            while pos + 7 < end {
                match self.deleted_record(node, pos, end) {
                    Some((len, parent, name, f)) => {
                        pos += len;
                        if live.contains_key(&f.id) || !found.insert(f.id) {
                            continue;
                        }
                        let dir = match folders.get(&parent) {
                            Some(p) => p.clone(),
                            None => format!("cnid-{parent}"),
                        };
                        let path = join(&dir, &name);
                        self.push_file(out, &f, &path, Some(DELETED_STATE))?;
                        n_found += 1;
                        if n_found >= MAX_DELETED {
                            return Ok(());
                        }
                    }
                    None => pos += 2,
                }
            }
        }
        Ok(())
    }

    /// Checks whether a plausible file record is at `pos` (up to `end`); returns
    /// (length, parent ID, name, record).
    fn deleted_record(
        &self,
        node: &[u8],
        pos: usize,
        end: usize,
    ) -> Option<(usize, u32, String, FileRec)> {
        let r = node.get(pos..end)?;
        let kl = *r.first()? as usize;
        let nl = *r.get(6)? as usize;
        // Leaf key: length 6 + name (plus 1 pad byte if needed), reserved byte 0. On
        // deletion the key length may be set to 0 (hfsutils); then the minimum
        // length applies.
        if r[1] != 0 || nl == 0 || nl > 31 || !(kl == 0 || kl == 6 + nl || kl == 7 + nl) {
            return None;
        }
        let parent = be32(r, 2);
        let raw = r.get(7..7 + nl)?;
        let off = (1 + kl.max(6 + nl)).next_multiple_of(2);
        if parent < ROOT_DIR_ID || raw.iter().any(|&c| c < 0x20) {
            return None;
        }
        let d = r.get(off..off + FILE_RECORD_LEN)?;
        if d[1] != 0 {
            return None;
        }
        let f = file_rec(d)?;
        if f.id < FIRST_USER_ID || !self.plausible(&f.data) || !self.plausible(&f.rsrc) {
            return None;
        }
        let name = posix_name(raw);
        if !valid_name(&name) {
            return None;
        }
        Some((off + FILE_RECORD_LEN, parent, name, f))
    }

    /// Fork of a deleted record: lengths consistent with each other and the volume, extents
    /// inside the volume, allocated extents first.
    fn plausible(&self, f: &Fork) -> bool {
        let bs = self.block_size;
        if f.size > f.phys || !f.phys.is_multiple_of(bs) || f.phys > self.volume_bytes() {
            return false;
        }
        let mut blocks = 0u64;
        let mut gap = false;
        for &(start, count) in &f.extents {
            if count == 0 {
                gap = true;
                if start != 0 {
                    return false;
                }
                continue;
            }
            if gap || start as u32 + count as u32 > self.total_blocks {
                return false;
            }
            blocks += count as u64;
        }
        let ext_bytes = blocks * bs;
        // Without overflow the extents cover exactly the physical length.
        ext_bytes <= f.phys
            && (ext_bytes == f.phys || f.extents[2].1 != 0)
            && (f.size == 0 || blocks > 0)
    }
}

/// Extents overflow tree: (file ID, fork type) → extent records.
fn read_overflow(xt: &BTree) -> Overflow {
    let mut map: Overflow = HashMap::new();
    for n in xt.leaves().0 {
        let Some(node) = xt.node(n) else { continue };
        for r in BTree::records(node) {
            // Key: xkrKeyLen(1)=7, xkrFkType(1), xkrFNum(4), xkrFABN(2); data from 8.
            if r.len() < 8 + 12 || r[0] < 7 {
                continue;
            }
            let key = (be32(r, 2), r[1]);
            let mut ext = [(0u16, 0u16); 3];
            for (i, e) in ext.iter_mut().enumerate() {
                *e = (be16(r, 8 + i * 4), be16(r, 10 + i * 4));
            }
            let v = map.entry(key).or_default();
            if v.len() < MAX_OVERFLOW_PER_FORK {
                v.push((be16(r, 6), ext));
            }
        }
    }
    map
}

impl FileSystem for Hfs {
    fn kind(&self) -> &'static str {
        "hfs"
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.lock().map(|w| w.clone()).unwrap_or_default()
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = self.index.get(path)?;
        let runs = self.runs(&loc.fork, loc.id, loc.fork_type)?;
        Ok(Box::new(RunReader::new(
            self.dev.clone(),
            runs,
            loc.fork.size,
        )))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        Some(loc.fork.phys)
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        let runs = self.runs(&loc.fork, loc.id, loc.fork_type).ok()?;
        runs.first().and_then(|r| r.phys)
    }

    /// Unallocated allocation blocks according to the volume bitmap (1 bit per block, MSB first, 1 = allocated;
    /// at most 65 535 blocks, i.e. 8 KiB of bitmap).
    fn unallocated(&self) -> Option<super::FreeSpace> {
        let total = self.total_blocks as u64;
        let map = super::util::read_vec(
            self.dev.as_ref(),
            self.bitmap,
            total.div_ceil(8) as usize,
            FMT,
        )
        .ok()?;
        let block = u32::try_from(self.block_size).ok()?;
        Some(super::FreeSpace::from_units(
            block,
            self.first_block,
            total,
            self.dev.size(),
            |i| map[(i / 8) as usize] & (0x80 >> (i % 8)) == 0,
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    #[test]
    fn names_and_times() {
        assert_eq!(posix_name(b"12/24.txt"), "12:24.txt");
        assert_eq!(posix_name(b"\x9fber"), "\u{fc}ber");
        assert_eq!(hfs_time(0), None);
        assert_eq!(hfs_time(2_082_844_800 + 5), Some(5));
    }

    #[test]
    fn key_parsing_is_bounded() {
        assert!(cat_key(&[]).is_none());
        assert!(cat_key(&[5, 0, 0, 0, 0, 2, 0]).is_none());
        // Name length larger than the key
        assert!(cat_key(&[7, 0, 0, 0, 0, 2, 9, b'a']).is_none());
        let (p, n, off) = cat_key(&[7, 0, 0, 0, 0, 2, 1, b'a', 0xAA]).unwrap();
        assert_eq!((p, n, off), (2, &b"a"[..], 8));
    }

    fn mdb_image(mut f: impl FnMut(&mut [u8])) -> Arc<dyn BlockDevice> {
        let mut img = vec![0u8; 64 * 1024];
        let m = &mut img[1024..1024 + 162];
        m[0..2].copy_from_slice(b"BD");
        m[0x12..0x14].copy_from_slice(&100u16.to_be_bytes());
        m[0x14..0x18].copy_from_slice(&512u32.to_be_bytes());
        m[0x1C..0x1E].copy_from_slice(&4u16.to_be_bytes());
        f(m);
        Arc::new(MemDevice(img))
    }

    fn probe_dev(dev: &Arc<dyn BlockDevice>) -> Result<Option<Box<dyn FileSystem>>> {
        let mut head = vec![0u8; 64 * 1024];
        dev.read_exact_at(0, &mut head).unwrap();
        probe(dev, &head)
    }

    #[test]
    fn wrapper_and_weak_signature_are_not_hfs() {
        let dev = mdb_image(|m| m[0x7C..0x7E].copy_from_slice(b"H+"));
        assert!(probe_dev(&dev).unwrap().is_none());
        let dev = mdb_image(|m| m[0x14..0x18].copy_from_slice(&100u32.to_be_bytes()));
        assert!(probe_dev(&dev).unwrap().is_none());
    }

    #[test]
    fn broken_trees_are_errors() {
        // Catalog extents missing, or pointing nowhere / huge.
        let dev = mdb_image(|_| {});
        assert!(probe_dev(&dev).is_err());
        let dev = mdb_image(|m| {
            m[0x82..0x86].copy_from_slice(&u32::MAX.to_be_bytes());
            m[0x86..0x8A].copy_from_slice(&[0, 0, 0xFF, 0xFF]);
        });
        assert!(probe_dev(&dev).is_err());
    }

    #[test]
    fn random_mdb_never_panics() {
        let mut seed = 0x2545_F491u32;
        for _ in 0..500 {
            let dev = mdb_image(|m| {
                for b in m[2..].iter_mut() {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    *b = (seed >> 16) as u8;
                }
                m[0x14..0x18].copy_from_slice(&512u32.to_be_bytes());
            });
            let _ = probe_dev(&dev);
        }
    }

    #[test]
    fn node_offsets_are_checked() {
        let mut node = vec![0u8; 512];
        node[10..12].copy_from_slice(&3u16.to_be_bytes());
        // Offsets descending → invalid
        node[510..512].copy_from_slice(&100u16.to_be_bytes());
        node[508..510].copy_from_slice(&50u16.to_be_bytes());
        assert!(BTree::offsets(&node).is_none());
        node[10..12].copy_from_slice(&0xFFFFu16.to_be_bytes());
        assert!(BTree::offsets(&node).is_none());
        assert!(BTree::records(&node).is_empty());
    }
}
