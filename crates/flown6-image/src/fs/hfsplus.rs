//! HFS+ and HFSX (read-only), following Apple Technical Note TN1150 "HFS Plus Volume Format".
//! Volume header, catalog B-tree (leaf nodes via the fLink chain), extents overflow tree
//! and data fork. Transparently compressed files (`com.apple.decmpfs` in the attributes B-tree,
//! data inline or in the resource fork) are decompressed; the resource fork of all other files
//! appears, if it is not empty, as `<path>:rsrc` (as with the HFS reader). Hard links
//! (`hlnk`) are resolved to their iNode; the private metadata folders do not appear.
//! An HFS wrapper with embedded HFS+ is recognised.
//!
//! Deleted files (ADR 0028): on deletion HFS+ only removes the record from the
//! catalog leaf; the bytes remain until subsequent records overwrite them.
//! Plausible file, folder and thread records are searched for
//! - in the slack of used leaf nodes (after the last valid record) and in nodes of the
//!   catalog tree that are free according to the map record → `[deleted]/catalog/<path>`,
//! - in the journal (`.journal`, location from the journal info block; at most
//!   [`MAX_JOURNAL_SCAN`] bytes) → `[deleted]/journal/<path>`.
//!
//! Journal (TN1150 "Journal", structures `journal_header`, `block_list_header`, `block_info`):
//! The buffer is a ring of transactions; each block list names the target sector for each block
//! copy. All block lists with a valid checksum in the whole buffer are evaluated
//! (including long-replayed ones), and from them only copies whose target is a node of the catalog,
//! extents overflow or attributes tree and that are structured like a leaf node.
//! The copies are read from newest to oldest (position in the ring relative to `end`);
//! records that were valid in a copy take precedence over remnants from slack. If the
//! journal header is invalid (magic, checksum, sizes), the buffer is searched raw for
//! records as before. Open transactions are not replayed: the tree is
//! read as it is on disk.
//!
//! A find only counts if its catalog ID is missing in the current tree. If several versions
//! of a record exist, the most recently modified one counts (see [`Found`]); the state in the path
//! names where it comes from. The parent path comes from
//! the current hierarchy, otherwise from deleted folders also found, otherwise
//! `[orphan]/<name>`. Content exists only if the extents cover the size and all are free
//! according to the allocation file; otherwise the file appears with name and times, but size 0.
//! If only the thread record remains (catalog ID → parent ID and name), the file appears
//! with name and catalog ID, without times and with size 0.
//!
//! More than eight fragments: the continuation was in the extents overflow tree and has been
//! removed there. Remnants of such records are searched, as with the catalog, in leaf slack, in free
//! nodes and in the journal copies of the overflow tree. They only count if the chain
//! of file ID, fork type and start block continues seamlessly from the eight extents in the catalog record,
//! yields exactly the block count of the fork, nothing overlaps and all blocks
//! are free.
//!
//! Compressed deleted files: remnants of the attribute `com.apple.decmpfs` (inline
//! attribute records only) are searched in the attributes tree and its journal copies. Types with
//! data in the attribute (1, 3, 7, 11 …) need nothing else; types with data in the resource fork
//! (4, 8, 12 …) only if its extents are in the deleted catalog record and are free.
//! Types the reader can decompress are opened on a trial basis. The
//! resource fork of a non-compressed deleted file appears as `<path>:rsrc` if
//! it can be recovered by the same rules.

use super::decmpfs;
use super::hfs::common::{Child, add_map_bits, hfs_time, posix_name};
use super::util::{
    Index, MAX_DEPTH, Run, RunList, RunReader, allocated_bytes, be16, be32, be64, check_count,
    component, gaps, join, le32, le64, path_name, read_vec, sub, utf16be, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result, SliceDevice};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

const FMT: &str = "hfsplus";
const ROOT_FOLDER_ID: u32 = 2;
const EXTENTS_FILE_ID: u32 = 3;
const CATALOG_FILE_ID: u32 = 4;
const ATTRIBUTES_FILE_ID: u32 = 8;
const FOLDER_RECORD: u16 = 1;
const FILE_RECORD: u16 = 2;
const ATTR_INLINE_DATA: u32 = 0x10;
const ATTR_FORK_DATA: u32 = 0x20;
const DATA_FORK: u8 = 0x00;
const RSRC_FORK: u8 = 0xFF;
const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const CATALOG_FILE_LEN: usize = 248;
const CATALOG_FOLDER_LEN: usize = 88;
const ALLOCATION_FILE_ID: u32 = 6;
/// First catalog ID for user files (TN1150, `kHFSFirstUserCatalogNodeID`).
const FIRST_USER_ID: u32 = 16;
/// States of deleted files (`[deleted]/<state>/…`).
const STATE_CATALOG: &str = "catalog";
const STATE_JOURNAL: &str = "journal";
/// Collection folder for finds without a resolvable parent path.
const ORPHAN_DIR: &str = "[orphan]";
/// Upper limit for deleted finds (protection against garbage in huge catalogs).
const MAX_DELETED: usize = 100_000;
/// At most this many bytes of the journal are searched for records.
const MAX_JOURNAL_SCAN: u64 = 256 << 20;
/// Upper limit for the number of unallocated ranges (heavily fragmented huge volumes).
const MAX_FREE_RANGES: usize = 8 << 20;
/// Upper limit for remnants of overflow and attribute records.
const MAX_SIDE_RECORDS: usize = 4 * MAX_DELETED;
/// This many differing versions of the same overflow or attribute record are kept.
const MAX_CANDIDATES: usize = 8;
/// Journal header (`journal_header`): magic "JNLx" and byte order marker.
const JNL_MAGIC: u32 = 0x4A4E_4C78;
const JNL_ENDIAN: u32 = 0x1234_5678;

/// Recognises HFS+ (`H+`), HFSX (`HX`) or an HFS wrapper with embedded HFS+.
pub(crate) fn detect(b: &[u8]) -> bool {
    let sig = be16(b, 1024);
    sig == 0x482B || sig == 0x4858 || (sig == 0x4244 && be16(b, 1024 + 0x7C) == 0x482B)
}

/// Fork data: logical size and extents (start block, block count).
struct Fork {
    size: u64,
    total_blocks: u32,
    extents: Vec<(u32, u32)>,
}

fn fork(b: &[u8]) -> Fork {
    let extents = (0..8)
        .map(|i| (be32(b, 16 + i * 8), be32(b, 20 + i * 8)))
        .filter(|e| e.1 != 0)
        .collect();
    Fork {
        size: be64(b, 0),
        total_blocks: be32(b, 12),
        extents,
    }
}

/// (file ID, fork type) → [(first logical block, extents)] from the extents overflow tree.
type Overflow = HashMap<(u32, u8), Vec<(u32, Vec<(u32, u32)>)>>;

/// Location of a file: catalog ID, the fork to read (data fork; for `<path>:rsrc` the
/// resource fork), for compressed files the resource fork.
struct Loc {
    id: u32,
    data: Fork,
    fork_type: u8,
    rsrc: Option<Fork>,
    /// Deleted compressed file: the decmpfs attribute from the remnant of the attribute record.
    decmpfs: Option<Box<[u8]>>,
}

fn empty_fork() -> Fork {
    Fork {
        size: 0,
        total_blocks: 0,
        extents: Vec::new(),
    }
}

/// Which B-tree: determines which records are searched in a node.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tree {
    Catalog,
    Extents,
    Attributes,
}

/// Location of a B-tree on the device, for mapping the journal copies.
struct TreeMap {
    tree: Tree,
    node_size: u64,
    total_nodes: u32,
    runs: Vec<Run>,
}

impl TreeMap {
    /// File offset in the tree if `off..off+len` (device) lies entirely within one extent of the tree.
    fn locate(&self, off: u64, len: u64) -> Option<u64> {
        self.runs.iter().find_map(|r| {
            let p = r.phys?;
            (p <= off && off.checked_add(len)? <= p.checked_add(r.len)?)
                .then(|| r.logical + (off - p))
        })
    }
}

pub(crate) struct HfsPlus {
    dev: Arc<dyn BlockDevice>,
    /// Byte offset of the volume on the file system's device (HFS wrapper), otherwise 0.
    base: u64,
    /// Fork of the allocation file (allocation bitmap, 1 bit per block, MSB first).
    alloc: Fork,
    free: OnceLock<Option<FreeSpace>>,
    block_size: u64,
    total_blocks: u64,
    hfsx: bool,
    overflow: Overflow,
    attributes: Option<BTree>,
    index: Index<Loc>,
    /// Notes on skipped damaged areas (at most 100).
    warnings: std::sync::Mutex<Vec<String>>,
}

/// A B-tree file (catalog, extents, attributes) with node size from the header node.
struct BTree {
    file: RunReader,
    /// Extents of the tree file on the device.
    runs: Vec<Run>,
    node_size: u64,
    root: u32,
    first_leaf: u32,
    total_nodes: u32,
}

impl BTree {
    fn node(&self, n: u32) -> Result<Vec<u8>> {
        if n >= self.total_nodes {
            return Err(ImageError::corrupt(FMT, "B-tree node out of range"));
        }
        let mut buf = vec![0u8; self.node_size as usize];
        self.file
            .read_exact_at(n as u64 * self.node_size, &mut buf)?;
        Ok(buf)
    }

    /// Records of a node (without panic on broken offsets).
    fn records(node: &[u8]) -> Result<Vec<&[u8]>> {
        let nrec = be16(node, 10) as usize;
        let ns = node.len();
        if 14 + nrec * 2 > ns {
            return Err(ImageError::corrupt(FMT, "too many records in node"));
        }
        let mut out = Vec::with_capacity(nrec);
        for i in 0..nrec {
            let start = be16(node, ns - 2 * (i + 1)) as usize;
            let end = be16(node, ns - 2 * (i + 2)) as usize;
            if start < 14 || end > ns - 2 * (nrec + 1) || start >= end {
                continue;
            }
            out.push(&node[start..end]);
        }
        Ok(out)
    }

    /// Location of the tree on the device (for mapping journal block copies).
    fn map(&self, tree: Tree) -> TreeMap {
        TreeMap {
            tree,
            node_size: self.node_size,
            total_nodes: self.total_nodes,
            runs: self.runs.clone(),
        }
    }

    /// Calls `f` for every record of every leaf node (fLink chain, cycle-safe); `slack`
    /// additionally receives, per leaf, the unused area between the last record and the
    /// offset table.
    ///
    /// If the chain breaks (unreadable node, non-leaf, cycle), the remaining leaf nodes marked
    /// used in the map record are read in node order, so that one broken
    /// link does not cost all following leaves. Then returns a damage note; `Err`
    /// only from `f`.
    fn leaves_slack(
        &self,
        mut f: impl FnMut(&[u8]) -> Result<()>,
        mut slack: impl FnMut(&[u8]),
    ) -> Result<Option<String>> {
        let mut leaf = |node: &[u8]| -> Result<bool> {
            let Ok(recs) = Self::records(node) else {
                return Ok(false);
            };
            for r in recs {
                f(r)?;
            }
            let ns = node.len();
            let table = ns - 2 * (be16(node, 10) as usize + 1);
            let free = be16(node, table) as usize;
            if (14..table).contains(&free) {
                slack(&node[free..table]);
            }
            Ok(true)
        };
        let mut n = self.first_leaf;
        let mut seen = HashSet::new();
        let mut broken = None;
        let mut bad_nodes = 0usize;
        while n != 0 {
            if !seen.insert(n) {
                broken = Some(format!("cycle in the leaf chain at node {n}"));
                break;
            }
            let node = match self.node(n) {
                Ok(node) => node,
                Err(e) => {
                    broken = Some(format!("leaf node {n}: {e}"));
                    break;
                }
            };
            if node[8] as i8 != -1 {
                broken = Some(format!("leaf chain contains non-leaf (node {n})"));
                break;
            }
            if !leaf(&node)? {
                bad_nodes += 1;
            }
            n = be32(&node, 0);
        }
        if broken.is_some()
            && let Some(map) = self.node_map()
        {
            for (i, used) in map.iter().enumerate().skip(1) {
                let i = i as u32;
                if !used || seen.contains(&i) {
                    continue;
                }
                let Ok(node) = self.node(i) else { continue };
                if node[8] as i8 == -1 && node[9] == 1 && !leaf(&node)? {
                    bad_nodes += 1;
                }
            }
        }
        if bad_nodes > 0 {
            let note = format!("{bad_nodes} leaf nodes with broken record table");
            broken = Some(match broken {
                Some(b) => format!("{b}; {note}"),
                None => note,
            });
        }
        Ok(broken)
    }

    /// Allocation of the nodes from the map record of the header node and the map nodes
    /// (MSB first, 1 = used); `None` if it is not readable.
    fn node_map(&self) -> Option<Vec<bool>> {
        let total = self.total_nodes as usize;
        let mut used = vec![false; total];
        let mut bit = 0usize;
        let mut add = |bytes: &[u8], bit: &mut usize| add_map_bits(&mut used, bit, bytes);
        let header = self.node(0).ok()?;
        add(Self::records(&header).ok()?.get(2)?, &mut bit);
        let mut n = be32(&header, 0);
        let mut seen = HashSet::new();
        while n != 0 && bit < total && seen.insert(n) {
            let node = self.node(n).ok()?;
            if node[8] != 2 {
                return None;
            }
            add(Self::records(&node).ok()?.first()?, &mut bit);
            n = be32(&node, 0);
        }
        Some(used)
    }

    /// Descends to the first leaf that can contain keys with `id` (file ID at offset 4)
    /// and returns matching records along the fLink chain.
    fn find_by_id(&self, id: u32, mut f: impl FnMut(&[u8]) -> bool) -> Result<()> {
        let mut n = self.root;
        for _ in 0..16 {
            let node = self.node(n)?;
            match node[8] as i8 {
                -1 => {
                    let mut seen = HashSet::new();
                    let mut node = node;
                    while seen.insert(n) && seen.len() < 1024 {
                        for r in Self::records(&node)? {
                            let rid = be32(r, 4);
                            if rid > id {
                                return Ok(());
                            }
                            if rid == id && f(r) {
                                return Ok(());
                            }
                        }
                        n = be32(&node, 0);
                        if n == 0 {
                            return Ok(());
                        }
                        node = self.node(n)?;
                    }
                    return Ok(());
                }
                0 => {
                    let recs = Self::records(&node)?;
                    let pick = recs.iter().rev().find(|r| be32(r, 4) < id).or(recs.first());
                    let Some(r) = pick else { return Ok(()) };
                    let child = be32(r, 2 + be16(r, 0) as usize);
                    if child == n {
                        return Err(ImageError::corrupt(FMT, "B-tree cycle"));
                    }
                    n = child;
                }
                _ => return Err(ImageError::corrupt(FMT, "unexpected node type")),
            }
        }
        Err(ImageError::corrupt(FMT, "B-tree too deep"))
    }
}

impl HfsPlus {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<HfsPlus> {
        HfsPlus::open_at(dev, true, 0)
    }

    /// `wrapper`: an HFS wrapper is still allowed here (only at the outermost level – a
    /// wrapper whose embedded volume points back to itself would otherwise loop forever).
    fn open_at(dev: Arc<dyn BlockDevice>, wrapper: bool, base: u64) -> Result<HfsPlus> {
        let vh = read_vec(dev.as_ref(), 1024, 512, FMT)?;
        if be16(&vh, 0) == 0x4244 {
            if !wrapper {
                return Err(ImageError::corrupt(FMT, "nested HFS wrapper"));
            }
            // HFS wrapper (master directory block) with embedded HFS+ volume
            let al_blk_size = be32(&vh, 0x14) as u64;
            let al_bl_st = be16(&vh, 0x1C) as u64;
            let start = be16(&vh, 0x7E) as u64;
            let count = be16(&vh, 0x80) as u64;
            if be16(&vh, 0x7C) != 0x482B || al_blk_size == 0 || !al_blk_size.is_multiple_of(512) {
                return Err(ImageError::corrupt(FMT, "HFS wrapper without HFS+"));
            }
            let off = al_bl_st * 512 + start * al_blk_size;
            let inner: Arc<dyn BlockDevice> =
                Arc::new(SliceDevice::new(dev, off, count * al_blk_size));
            return HfsPlus::open_at(inner, false, off);
        }
        let sig = be16(&vh, 0);
        if sig != 0x482B && sig != 0x4858 {
            return Err(ImageError::corrupt(FMT, "no HFS+ volume header"));
        }
        let block_size = be32(&vh, 40) as u64;
        if !(512..=1 << 20).contains(&block_size) || !block_size.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, "invalid block size"));
        }
        let mut fs = HfsPlus {
            dev,
            base,
            alloc: fork(sub(&vh, 112, 80)),
            free: OnceLock::new(),
            block_size,
            total_blocks: be32(&vh, 44) as u64,
            hfsx: sig == 0x4858,
            overflow: HashMap::new(),
            attributes: None,
            index: Index::new(Vec::new()),
            warnings: std::sync::Mutex::new(Vec::new()),
        };
        // Remnants of deleted records from all three trees (slack, free nodes, journal).
        let mut found = Found {
            total_blocks: fs.total_blocks,
            ..Found::default()
        };
        let mut maps = Vec::new();
        let mut overflow: Overflow = HashMap::new();
        // A broken extents overflow tree only costs the continuation extents of heavily
        // fragmented files, not the volume.
        let ext_tree = match fs.btree(&fork(sub(&vh, 192, 80)), EXTENTS_FILE_ID) {
            Ok(t) => Some(t),
            Err(e) => {
                fs.warn(format!("Extents overflow tree: {e}"));
                None
            }
        };
        if let Some(ext_tree) = &ext_tree
            && let Some(why) = ext_tree.leaves_slack(
                |r| {
                    // Key: keyLength(2) forkType(1) pad(1) fileID(4) startBlock(4)
                    if be16(r, 0) < 10 || r.len() < 12 + 64 {
                        return Ok(());
                    }
                    let fork_type = r[2];
                    let id = be32(r, 4);
                    let start = be32(r, 8);
                    let data = r.get(2 + be16(r, 0) as usize..).unwrap_or(&[]);
                    let ext = (0..8)
                        .map(|i| (be32(data, i * 8), be32(data, 4 + i * 8)))
                        .filter(|e| e.1 != 0)
                        .collect();
                    let v = overflow.entry((id, fork_type)).or_default();
                    if v.len() < 1 << 16 {
                        v.push((start, ext));
                    }
                    Ok(())
                },
                |slack| found.scan(slack, STATE_CATALOG, Some(Tree::Extents), false),
            )?
        {
            fs.warn(format!("Extents overflow tree: {why}"));
        }
        fs.overflow = overflow;
        if let Some(ext_tree) = &ext_tree {
            fs.scan_free_nodes(ext_tree, &mut found, Tree::Extents);
            maps.push(ext_tree.map(Tree::Extents));
        }
        let attr_fork = fork(sub(&vh, 352, 80));
        let mut decmp_sizes = HashMap::new();
        if attr_fork.size > 0 {
            // The attributes B-tree is optional; if it is broken, only the compression data is missing.
            let tree = fs.btree(&attr_fork, ATTRIBUTES_FILE_ID).map_err(|e| {
                fs.warn(format!(
                    "Attributes tree: {e} – compressed files are not readable"
                ));
            });
            if let Ok(t) = tree {
                let r = t.leaves_slack(
                    |r| {
                        if let Some(d) = inline_decmpfs(r)
                            && let Some((_, size)) = decmpfs::header(d)
                        {
                            decmp_sizes.insert(be32(r, 4), size);
                        }
                        Ok(())
                    },
                    |slack| found.scan(slack, STATE_CATALOG, Some(Tree::Attributes), false),
                );
                if let Some(why) = r.unwrap_or_else(|e| Some(e.to_string())) {
                    fs.warn(format!(
                        "Attributes tree: {why} – compressed files may have a wrong size or be unreadable"
                    ));
                }
                fs.scan_free_nodes(&t, &mut found, Tree::Attributes);
                maps.push(t.map(Tree::Attributes));
                fs.attributes = Some(t);
            }
        }
        let cat = fs.btree(&fork(sub(&vh, 272, 80)), CATALOG_FILE_ID)?;
        maps.push(cat.map(Tree::Catalog));
        let items = fs.walk(&cat, &decmp_sizes, &vh, found, &maps)?;
        fs.index = Index::new(items);
        Ok(fs)
    }

    fn warn(&self, msg: String) {
        if let Ok(mut w) = self.warnings.lock()
            && w.len() < 100
        {
            w.push(msg);
        }
    }

    /// Reader over a fork.
    fn runs(&self, f: &Fork, id: u32, fork_type: u8) -> Result<RunReader> {
        let runs = self.fork_runs(f, id, fork_type)?;
        Ok(RunReader::new(self.dev.clone(), runs, f.size))
    }

    /// Runs of a fork, supplemented by extents from the overflow tree.
    fn fork_runs(&self, f: &Fork, id: u32, fork_type: u8) -> Result<Vec<Run>> {
        // HFS+ has no sparse files: a fork cannot be larger than the volume
        // (an invented size would otherwise read up to 2^64 zeros).
        if f.size > self.total_blocks * self.block_size {
            return Err(ImageError::corrupt(
                FMT,
                format!("fork larger than the volume ({} bytes)", f.size),
            ));
        }
        let mut rl = RunList::new();
        let mut lblk = 0u64;
        let mut add = |exts: &[(u32, u32)], lblk: &mut u64| {
            for &(start, count) in exts {
                if *lblk > u32::MAX as u64 {
                    return; // HFS+ forks have at most 2^32 blocks
                }
                if start as u64 + count as u64 <= self.total_blocks {
                    rl.push(
                        *lblk * self.block_size,
                        count as u64 * self.block_size,
                        Some(start as u64 * self.block_size),
                    );
                }
                *lblk += count as u64;
            }
        };
        add(&f.extents, &mut lblk);
        if lblk < u64::from(f.total_blocks)
            && let Some(more) = self.overflow.get(&(id, fork_type))
        {
            let mut more: Vec<&(u32, Vec<(u32, u32)>)> = more.iter().collect();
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

    fn btree(&self, f: &Fork, id: u32) -> Result<BTree> {
        let runs = self.fork_runs(f, id, DATA_FORK)?;
        let file = RunReader::new(self.dev.clone(), runs.clone(), f.size);
        let mut hdr = vec![0u8; 14 + 106];
        file.read_exact_at(0, &mut hdr)?;
        if hdr[8] != 1 {
            return Err(ImageError::corrupt(FMT, "B-tree without header node"));
        }
        let h = &hdr[14..];
        let node_size = be16(h, 18) as u64;
        if !(512..=32768).contains(&node_size) || !node_size.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, "invalid node size"));
        }
        // Nodes beyond the allocated extents or the device only read zeros; capping here keeps a
        // forged node count from sizing the node map (one entry per node) at gigabytes.
        let stored = allocated_bytes(&runs).min(self.dev.size());
        let total_nodes = u64::from(be32(h, 22)).min(stored / node_size) as u32;
        Ok(BTree {
            file,
            runs,
            node_size,
            root: be32(h, 2),
            first_leaf: be32(h, 10),
            total_nodes,
        })
    }

    fn walk(
        &self,
        cat: &BTree,
        decmp_sizes: &HashMap<u32, u64>,
        vh: &[u8],
        mut found: Found,
        maps: &[TreeMap],
    ) -> Result<Vec<(Entry, Loc)>> {
        // parentID → [(name, kind)]; file records once per CNID
        let mut children: HashMap<u32, Vec<(String, Child)>> = HashMap::new();
        let mut files = FileRecords::default();
        let mut count = 0usize;
        let damage = cat.leaves_slack(
            |r| {
                let key_len = be16(r, 0) as usize;
                if key_len < 6 || 2 + key_len > r.len() {
                    return Ok(());
                }
                let parent = be32(r, 2);
                let name_len = be16(r, 6) as usize;
                let name = utf16be(sub(r, 8, name_len * 2));
                let data = r.get(2 + key_len + (key_len % 2)..).unwrap_or(&[]);
                match be16(data, 0) {
                    FOLDER_RECORD => children
                        .entry(parent)
                        .or_default()
                        .push((name, Child::Folder(be32(data, 8)))),
                    FILE_RECORD if data.len() >= CATALOG_FILE_LEN => {
                        let id = be32(data, 8);
                        files.insert(id, &data[..CATALOG_FILE_LEN]);
                        children
                            .entry(parent)
                            .or_default()
                            .push((name, Child::File(id)));
                    }
                    _ => return Ok(()),
                }
                count += 1;
                check_count(count, FMT)
            },
            |slack| found.scan(slack, STATE_CATALOG, Some(Tree::Catalog), false),
        )?;
        if let Some(why) = damage {
            self.warn(format!("Catalog: {why}"));
        }
        let links = link_targets(&children);
        // Room for all files at once and afterwards in small steps (resource forks
        // are added as separate entries): with the usual doubling the list would sit in
        // memory with double capacity.
        let mut out = Vec::with_capacity(files.len());
        let mut seen = HashSet::new();
        let mut folders: HashMap<u32, String> = HashMap::new();
        let mut stack = vec![(ROOT_FOLDER_ID, String::new(), 0usize)];
        // Private metadata folders: their contents are listed through the links only.
        let mut private: Vec<u32> = Vec::new();
        // 0: from the root; then allocated files without a path to the root ([`lost_folders`]).
        let mut round = 0;
        let mut orphans: (usize, String) = (0, String::new());
        let mut dead_links: (usize, String) = (0, String::new());
        loop {
            let Some((dir, path, depth)) = stack.pop() else {
                if round == 2 {
                    break;
                }
                round += 1;
                let lost = lost_folders(&children, &mut seen, &private, round == 1);
                stack.extend(
                    lost.into_iter()
                        .map(|id| (id, format!("{ORPHAN_DIR}/inode-{id}"), 1)),
                );
                continue;
            };
            if depth > MAX_DEPTH || !seen.insert(dir) {
                continue;
            }
            folders.insert(dir, path.clone());
            let Some(list) = children.get(&dir) else {
                continue;
            };
            for (name, child) in list {
                if out.capacity() - out.len() < 2 {
                    out.reserve_exact(out.len() / 8 + 1024);
                }
                let name = &posix_name(name);
                // Private folders for hard links ("\0\0\0\0HFS+ Private Data", ".HFS+ Private Directory Data\r")
                if name.contains(['\r', '\0']) {
                    if let Child::Folder(fid) = child {
                        private.push(*fid);
                    }
                    continue;
                }
                let Some(name) = path_name(name.clone()) else {
                    continue;
                };
                let p = join(&path, &name);
                let mut id = match child {
                    Child::Folder(fid) => {
                        stack.push((*fid, p, depth + 1));
                        continue;
                    }
                    Child::File(id) => *id,
                };
                let Some(mut rec) = files.get(id) else {
                    continue;
                };
                // hard link: fdType 'hlnk', fdCreator 'hfs+' → link reference in special;
                // the target is the file `iNode<reference>` in the private metadata folder
                if be32(&rec, 48) == 0x686C_6E6B && be32(&rec, 52) == 0x6866_732B {
                    match links
                        .get(&be32(&rec, 44))
                        .and_then(|t| Some((*t, files.get(*t)?)))
                    {
                        Some((t, r)) => (id, rec) = (t, r),
                        None => {
                            dead_links.0 += 1;
                            if dead_links.0 == 1 {
                                dead_links.1 = p;
                            }
                            continue;
                        }
                    }
                }
                let rec: &[u8] = &rec;
                let mode = be16(rec, 42);
                if mode & S_IFMT != S_IFREG && mode & S_IFMT != 0 {
                    continue; // symlink, device, FIFO …
                }
                // Symlink without BSD mode: fdType 'slnk', fdCreator 'rhap'
                if be32(rec, 48) == 0x736C_6E6B && be32(rec, 52) == 0x7268_6170 {
                    continue;
                }
                let data = fork(&rec[88..168]);
                // ownerFlags (BSD flags, low byte) with UF_COMPRESSED
                let compressed = rec[41] as u32 & decmpfs::UF_COMPRESSED != 0;
                let size = match (compressed, decmp_sizes.get(&id)) {
                    (true, Some(&s)) => s,
                    _ => data.size,
                };
                if round > 0 {
                    orphans.0 += 1;
                    if orphans.0 == 1 {
                        orphans.1 = p.clone();
                    }
                }
                let mut e = Entry::new(p, size);
                e.btime = hfs_time(be32(rec, 12));
                e.mtime = hfs_time(be32(rec, 16));
                e.ctime = hfs_time(be32(rec, 20));
                e.atime = hfs_time(be32(rec, 24));
                e.inode = Some(id.to_string());
                let rsrc = fork(&rec[168..248]);
                // Resource fork of a non-compressed file as a separate entry.
                if !compressed && rsrc.size > 0 {
                    let mut r = e.clone();
                    r.path = format!("{}:rsrc", e.path);
                    r.size = rsrc.size;
                    let loc = Loc {
                        id,
                        data: fork(&rec[168..248]),
                        fork_type: RSRC_FORK,
                        rsrc: None,
                        decmpfs: None,
                    };
                    out.push((r, loc));
                }
                let loc = Loc {
                    id,
                    data,
                    fork_type: DATA_FORK,
                    rsrc: compressed.then_some(rsrc),
                    decmpfs: None,
                };
                out.push((e, loc));
                check_count(out.len(), FMT)?;
            }
        }
        if orphans.0 > 0 {
            self.warn(format!(
                "Catalog: {} allocated file(s) whose folder is lost, listed under {ORPHAN_DIR}/ (e.g. {})",
                orphans.0, orphans.1
            ));
        }
        if dead_links.0 > 0 {
            self.warn(format!(
                "Catalog: {} hard link(s) not listed, the linked file is missing (e.g. {})",
                dead_links.0, dead_links.1
            ));
        }
        // Deleted records: a broken remnant must never prevent reading the allocated
        // files, so read errors do not count here.
        let live_folders: HashSet<u32> = children
            .values()
            .flatten()
            .filter_map(|(_, c)| match c {
                Child::Folder(id) => Some(*id),
                Child::File(_) => None,
            })
            .collect();
        self.scan_free_nodes(cat, &mut found, Tree::Catalog);
        self.scan_journal(vh, maps, &mut found);
        self.push_deleted(found, &files, &live_folders, &folders, &mut out)?;
        Ok(out)
    }

    /// Nodes of a tree that are free according to the map record.
    fn scan_free_nodes(&self, tree: &BTree, found: &mut Found, what: Tree) {
        let Some(map) = tree.node_map() else { return };
        for (n, used) in map.iter().enumerate() {
            if *used || found.full() {
                continue;
            }
            if let Ok(node) = tree.node(n as u32)
                && node.iter().any(|&b| b != 0)
            {
                found.scan(&node[14..], STATE_CATALOG, Some(what), false);
            }
        }
    }

    /// Journal (TN1150, "Journal"): the journal info block names location and size of the buffer.
    /// With a valid journal header the transactions are evaluated
    /// ([`HfsPlus::journal_transactions`]), otherwise the buffer is searched raw.
    fn scan_journal(&self, vh: &[u8], trees: &[TreeMap], found: &mut Found) {
        const JOURNALED: u32 = 1 << 13;
        const IN_FS: u32 = 1;
        /// The buffer is allocated but has never been written.
        const NEED_INIT: u32 = 4;
        let jib_block = be32(vh, 12) as u64;
        if be32(vh, 4) & JOURNALED == 0 || jib_block == 0 || jib_block >= self.total_blocks {
            return;
        }
        let Ok(jib) = read_vec(self.dev.as_ref(), jib_block * self.block_size, 52, FMT) else {
            return;
        };
        let (flags, start, size) = (be32(&jib, 0), be64(&jib, 36), be64(&jib, 44));
        let volume = self.total_blocks * self.block_size;
        if flags & IN_FS == 0
            || flags & NEED_INIT != 0
            || size < 512
            || start >= volume
            || size > volume - start
        {
            return;
        }
        let head = read_vec(self.dev.as_ref(), start, 512, FMT).unwrap_or_default();
        match JournalHeader::parse(&head, size) {
            Some(j) => self.journal_transactions(start, &j, trees, found),
            None => self.journal_raw(start, size, found),
        }
    }

    /// Fallback without a valid journal header: the buffer is searched for records of all three
    /// trees regardless of the block lists (they lie at even offsets because nodes
    /// and journal blocks are sector-aligned). Which copy is the newest remains
    /// open; the finds count like remnants in slack.
    fn journal_raw(&self, start: u64, size: u64, found: &mut Found) {
        const CHUNK: usize = 1 << 20;
        /// Longest record: attribute key plus inline data up to one node.
        const OVERLAP: usize = 8192;
        let end = start + size.min(MAX_JOURNAL_SCAN);
        let mut buf = vec![0u8; CHUNK + OVERLAP];
        let mut pos = start;
        while pos < end && !found.full() {
            let len = ((end - pos) as usize).min(buf.len());
            if self.dev.read_exact_at(pos, &mut buf[..len]).is_err() {
                // Skip unreadable piece, the rest of the buffer counts.
                pos += CHUNK as u64;
                continue;
            }
            // Records that begin in the overlap belong to the next section.
            let last = len < buf.len();
            let limit = if last { len } else { CHUNK };
            found.scan_limit(&buf[..len], limit, STATE_JOURNAL, None, false);
            pos += CHUNK as u64;
        }
    }

    /// Evaluates the block lists of the journal. Each block list (`block_list_header`, size
    /// `blhdr_size`) carries `num_blocks - 1` entries `block_info` (target sector, length in bytes,
    /// checksum); behind them follow the block copies in the same order. The buffer is a
    /// ring: what extends past the end continues after the journal header.
    ///
    /// The search runs at every sector boundary (`jhdr_size`) in the whole buffer, not only between
    /// `start` and `end`: deleted records are found precisely in the long-replayed
    /// transactions. A copy only counts if its target lies in one of the three trees, its
    /// checksum matches (if the block list carries checksums) and the node is structured like a
    /// leaf – a block list from an earlier round of the ring may point to data that has since
    /// been overwritten.
    fn journal_transactions(
        &self,
        jstart: u64,
        j: &JournalHeader,
        trees: &[TreeMap],
        found: &mut Found,
    ) {
        const WINDOW: usize = 1 << 20;
        const MAX_COPIES: usize = 1 << 20;
        /// Largest block copy that is read (nodes are at most 32 KiB).
        const MAX_COPY: u64 = 1 << 20;
        /// The block list carries checksums of the block copies (`BLHDR_CHECK_CHECKSUMS`).
        const CHECK_CHECKSUMS: u32 = 1;
        struct Copy {
            /// Distance of the block list from `end` in the ring: the larger, the newer.
            rank: u64,
            index: usize,
            pos: u64,
            len: u64,
            cksum: Option<u32>,
            tree: usize,
            file_off: u64,
        }
        let ring = j.size - j.jhdr_size;
        // Reads `len` bytes from `pos` in the ring.
        let read = |pos: u64, len: usize| -> Option<Vec<u8>> {
            let mut out = vec![0u8; len];
            let mut pos = if pos >= j.size {
                j.jhdr_size + (pos - j.size) % ring
            } else {
                pos
            };
            let mut done = 0;
            while done < len {
                let n = ((j.size - pos) as usize).min(len - done);
                self.dev
                    .read_exact_at(jstart + pos, &mut out[done..done + n])
                    .ok()?;
                done += n;
                pos = j.jhdr_size;
            }
            Some(out)
        };
        // 1. Find block lists, remember copies of tree nodes.
        let limit = j.size.min(MAX_JOURNAL_SCAN);
        let mut copies: Vec<Copy> = Vec::new();
        let mut win: Vec<u8> = Vec::new();
        let mut win_pos = 0u64;
        let mut p = j.jhdr_size;
        while p + 32 <= limit && copies.len() < MAX_COPIES {
            if p + 32 > win_pos + win.len() as u64 {
                win.resize(((j.size - p) as usize).min(WINDOW), 0);
                if self.dev.read_exact_at(jstart + p, &mut win).is_err() {
                    break;
                }
                win_pos = p;
            }
            let head = sub(&win, (p - win_pos) as usize, 32);
            if j.block_list_ok(head)
                && let Some(hdr) = read(p, j.blhdr_size as usize)
            {
                let rank = if p >= j.end {
                    p - j.end
                } else {
                    p + ring - j.end
                };
                let check = j.u32(&hdr, 12) & CHECK_CHECKSUMS != 0;
                let used_end = p + u64::from(j.u32(&hdr, 4));
                let mut data = p + j.blhdr_size;
                // Entry 0 belongs to the block list itself (chaining, sequence number).
                for index in 1..j.u16(&hdr, 2) as usize {
                    let e = 16 + index * 16;
                    let (bnum, len) = (j.u64(&hdr, e), u64::from(j.u32(&hdr, e + 8)));
                    let pos = data;
                    data += len;
                    if data > used_end || copies.len() >= MAX_COPIES {
                        break;
                    }
                    // Target sector −1: the block was discarded in the same transaction.
                    if bnum == u64::MAX || len == 0 || len > MAX_COPY {
                        continue;
                    }
                    let Some(off) = bnum
                        .checked_mul(j.jhdr_size)
                        .and_then(|o| o.checked_sub(self.base))
                    else {
                        continue;
                    };
                    let hit = trees
                        .iter()
                        .enumerate()
                        .find_map(|(i, t)| Some((i, t.locate(off, len)?)));
                    if let Some((tree, file_off)) = hit {
                        copies.push(Copy {
                            rank,
                            index,
                            pos,
                            len,
                            cksum: check.then(|| j.u32(&hdr, e + 12)),
                            tree,
                            file_off,
                        });
                    }
                }
            }
            p += j.jhdr_size;
        }
        // 2. From the newest to the oldest copy: at equal rank the first find counts.
        copies.sort_by_key(|c| std::cmp::Reverse((c.rank, c.index)));
        let mut seen: HashSet<(usize, u64, u64)> = HashSet::new();
        for c in copies {
            if found.full() {
                break;
            }
            let Some(block) = read(c.pos, c.len as usize) else {
                continue;
            };
            if c.cksum.is_some_and(|k| k != journal_checksum(&block)) {
                continue;
            }
            let t = &trees[c.tree];
            let ns = t.node_size;
            let mut n = c.file_off.div_ceil(ns);
            while let Some(node) = (n * ns)
                .checked_sub(c.file_off)
                .and_then(|s| block.get(s as usize..(s + ns) as usize))
            {
                if n < u64::from(t.total_nodes) && leaf_node_ok(node) {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    node.hash(&mut h);
                    // The same version of a node often appears in many transactions.
                    if seen.insert((c.tree, n, h.finish())) {
                        // Records that were valid in this copy, then its slack.
                        for r in BTree::records(node).unwrap_or_default() {
                            found.at(r, STATE_JOURNAL, Some(t.tree), true);
                        }
                        let table = ns as usize - 2 * (be16(node, 10) as usize + 1);
                        let slack = node.get(be16(node, table) as usize..table);
                        found.scan(
                            slack.unwrap_or_default(),
                            STATE_JOURNAL,
                            Some(t.tree),
                            false,
                        );
                    }
                }
                n += 1;
            }
        }
    }

    /// Turns the finds into entries under `[deleted]/<state>/…`.
    fn push_deleted(
        &self,
        found: Found,
        live_files: &FileRecords,
        live_folders: &HashSet<u32>,
        folders: &HashMap<u32, String>,
        out: &mut Vec<(Entry, Loc)>,
    ) -> Result<()> {
        if found.files.is_empty() && found.threads.is_empty() {
            return Ok(());
        }
        // Deleted folders: only those whose ID is missing today.
        let gone: HashMap<u32, &(u32, String)> = found
            .folders
            .iter()
            .filter(|(id, _)| !live_folders.contains(id))
            .map(|(id, v)| (*id, v))
            .collect();
        let dir_of = |mut parent: u32| -> Option<String> {
            let mut tail: Vec<&str> = Vec::new();
            for _ in 0..64 {
                if let Some(p) = folders.get(&parent) {
                    let mut path = p.clone();
                    for name in tail.iter().rev() {
                        path = join(&path, name);
                    }
                    return Some(path);
                }
                let (up, name) = gone.get(&parent)?;
                tail.push(name);
                parent = *up;
            }
            None
        };
        let mut ids: HashSet<u32> = HashSet::new();
        let mut paths: HashSet<String> = HashSet::new();
        // Complete records first; a thread only counts if nothing else is there.
        for f in found.files.iter().chain(&found.threads) {
            if live_files.contains(f.id) || !ids.insert(f.id) {
                continue;
            }
            let dir = dir_of(f.parent).unwrap_or_else(|| ORPHAN_DIR.to_string());
            let path = join(&dir, &f.name);
            // Same path more than once: the catalog ID goes into the state, the path stays.
            let mut disc = None;
            if !paths.insert(format!("{}/{path}", f.state)) {
                let d = f.id.to_string();
                paths.insert(format!("{}{}{d}/{path}", f.state, crate::STATE_DISC));
                disc = Some(d);
            }
            let mut loc = Loc {
                id: f.id,
                data: empty_fork(),
                fork_type: DATA_FORK,
                rsrc: None,
                decmpfs: None,
            };
            let mut size = 0;
            let mut rsrc = None;
            let packed = if f.compressed {
                self.deleted_decmpfs(&found, f)
            } else {
                None
            };
            if let Some((attr, fork, unpacked)) = packed {
                size = unpacked;
                loc.decmpfs = Some(attr);
                loc.rsrc = fork;
            } else {
                if let Some(d) = f
                    .data
                    .as_ref()
                    .and_then(|d| self.recoverable(&found, f.id, DATA_FORK, d))
                {
                    size = d.size;
                    loc.data = d;
                }
                // For compressed files the resource fork belongs to the content.
                if !f.compressed {
                    rsrc = f
                        .rsrc
                        .as_ref()
                        .and_then(|r| self.recoverable(&found, f.id, RSRC_FORK, r));
                }
            }
            let mut e = Entry::deleted_in(f.state, disc.as_deref(), &path, size);
            e.btime = hfs_time(f.times[0]);
            e.mtime = hfs_time(f.times[1]);
            e.ctime = hfs_time(f.times[2]);
            e.atime = hfs_time(f.times[3]);
            e.inode = Some(f.id.to_string());
            if let Some(r) = rsrc {
                let mut re =
                    Entry::deleted_in(f.state, disc.as_deref(), &format!("{path}:rsrc"), r.size);
                (re.btime, re.mtime, re.ctime, re.atime) = (e.btime, e.mtime, e.ctime, e.atime);
                re.inode = e.inode.clone();
                let loc = Loc {
                    id: f.id,
                    data: r,
                    fork_type: RSRC_FORK,
                    rsrc: None,
                    decmpfs: None,
                };
                out.push((re, loc));
            }
            out.push((e, loc));
            check_count(out.len(), FMT)?;
        }
        Ok(())
    }

    /// Fork of a deleted file if the content is still recoverable: the extents cover
    /// the size, lie within the volume and are free according to the allocation file. If the eight
    /// extents of the catalog record do not reach the block count of the fork, the chain is
    /// continued from the remnants of the overflow tree: the next record must start exactly at the
    /// block reached so far and either be full (eight extents) or reach the block count exactly.
    fn recoverable(&self, found: &Found, id: u32, fork_type: u8, f: &Fork) -> Option<Fork> {
        let need = f.size.div_ceil(self.block_size);
        let total = u64::from(f.total_blocks);
        let mut extents = f.extents.clone();
        let mut have: u64 = extents.iter().map(|e| e.1 as u64).sum();
        if f.size == 0 {
            return None;
        }
        let chained = have < total && extents.len() == 8;
        while chained && have < total {
            let start = u32::try_from(have).ok()?;
            let cands = found.extents.get(&(id, fork_type, start))?;
            let more = by_rank(cands).find(|c| {
                let n: u64 = c.iter().map(|e| e.1 as u64).sum();
                have + n == total || (c.len() == 8 && have + n < total)
            })?;
            have += more.iter().map(|e| e.1 as u64).sum::<u64>();
            extents.extend_from_slice(more);
            if extents.len() > 1 << 20 {
                return None;
            }
        }
        if have < need {
            return None;
        }
        let free = self.free_space()?;
        let all_free = extents.iter().all(|&(start, count)| {
            start as u64 + count as u64 <= self.total_blocks
                && free.contains(
                    self.base + start as u64 * self.block_size,
                    count as u64 * self.block_size,
                )
        });
        if !all_free {
            return None;
        }
        if chained {
            // A chain of remnants must not use any block twice.
            let mut sorted = extents.clone();
            sorted.sort_unstable();
            if sorted
                .windows(2)
                .any(|w| w[0].0 as u64 + w[0].1 as u64 > w[1].0 as u64)
            {
                return None;
            }
        }
        Some(Fork {
            size: f.size,
            // No lookup in the overflow tree (see `fork_runs`): all extents are here.
            total_blocks: 0,
            extents,
        })
    }

    /// decmpfs attribute of a deleted compressed file from the remnants of the
    /// attributes tree: (attribute, resource fork if needed, decompressed size). Types with
    /// data in the resource fork need its extents from the catalog record, free and
    /// complete. What the reader can decompress must be openable; unsupported
    /// types appear with their size, as with allocated files.
    fn deleted_decmpfs(
        &self,
        found: &Found,
        f: &DeletedFile,
    ) -> Option<(Box<[u8]>, Option<Fork>, u64)> {
        /// None of the compressions gets more than this out of one byte.
        const MAX_RATIO: u64 = 1100;
        for attr in by_rank(found.decmpfs.get(&f.id)?) {
            let Some((_, size)) = decmpfs::header(attr) else {
                continue;
            };
            let rsrc = if decmpfs::needs_rsrc(attr) {
                let Some(r) = f
                    .rsrc
                    .as_ref()
                    .and_then(|r| self.recoverable(found, f.id, RSRC_FORK, r))
                else {
                    continue;
                };
                Some(r)
            } else {
                None
            };
            let packed = rsrc.as_ref().map_or(attr.len() as u64, |r| r.size);
            if size > packed.saturating_mul(MAX_RATIO) {
                continue;
            }
            let reader = match &rsrc {
                Some(r) => match self.runs(r, f.id, RSRC_FORK) {
                    Ok(r) => Some(r),
                    Err(_) => continue,
                },
                None => None,
            };
            match decmpfs::open(attr, reader, FMT) {
                Ok(_) | Err(ImageError::Unsupported(_)) => return Some((attr.clone(), rsrc, size)),
                Err(_) => continue,
            }
        }
        None
    }

    /// Unallocated blocks according to the allocation file; read once, in sections of 64 KiB.
    fn free_space(&self) -> Option<&FreeSpace> {
        self.free.get_or_init(|| self.read_free()).as_ref()
    }

    fn read_free(&self) -> Option<FreeSpace> {
        const CHUNK: usize = 64 << 10;
        let file = self.runs(&self.alloc, ALLOCATION_FILE_ID, DATA_FORK).ok()?;
        let total = self.total_blocks;
        // Blocks past the end of the bitmap count as allocated.
        let bits = total.min(file.size().saturating_mul(8));
        let bs = self.block_size;
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut start: Option<u64> = None;
        let mut buf = vec![0u8; CHUNK];
        let mut block = 0u64;
        while block < bits {
            let len = ((bits - block).div_ceil(8) as usize).min(CHUNK);
            file.read_exact_at(block / 8, &mut buf[..len]).ok()?;
            for &b in &buf[..len] {
                let n = (bits - block).min(8);
                // Skip whole bytes without a state change.
                if n == 8 && ((b == 0 && start.is_some()) || (b == 0xFF && start.is_none())) {
                    block += 8;
                    continue;
                }
                for k in 0..n {
                    let used = b & (0x80 >> k) != 0;
                    match (used, start) {
                        (false, None) => start = Some(block + k),
                        (true, Some(s)) => {
                            ranges.push((self.base + s * bs, (block + k - s) * bs));
                            start = None;
                        }
                        _ => {}
                    }
                }
                block += n;
            }
            if ranges.len() > MAX_FREE_RANGES {
                start = None;
                break;
            }
        }
        if let Some(s) = start {
            ranges.push((self.base + s * bs, (bits - s) * bs));
        }
        let block = u32::try_from(bs).ok()?;
        Some(FreeSpace::new(block, ranges, self.base + total * bs))
    }

    /// Reads the decmpfs attribute of a file (inline or as attribute fork).
    fn decmpfs_attr(&self, id: u32) -> Result<Option<Vec<u8>>> {
        let Some(t) = &self.attributes else {
            return Ok(None);
        };
        let mut found: Option<Vec<u8>> = None;
        let mut fork_rec: Option<Fork> = None;
        t.find_by_id(id, |r| {
            if attr_name(r) != decmpfs::XATTR_NAME {
                return false;
            }
            if let Some(d) = inline_decmpfs(r) {
                found = Some(d.to_vec());
            } else {
                let data = r.get(2 + be16(r, 0) as usize..).unwrap_or(&[]);
                if be32(data, 0) == ATTR_FORK_DATA {
                    fork_rec = Some(fork(sub(data, 8, 80)));
                }
            }
            true
        })?;
        if let Some(f) = fork_rec {
            if f.size > 16 << 20 {
                return Err(ImageError::corrupt(FMT, "decmpfs attribute too large"));
            }
            let r = self.runs(&f, 0, 0xFE)?;
            let mut d = vec![0u8; f.size as usize];
            r.read_exact_at(0, &mut d)?;
            found = Some(d);
        }
        Ok(found)
    }
}

/// Name of an attribute key (keyLength, pad, fileID, startBlock, nameLen, name).
fn attr_name(r: &[u8]) -> String {
    let n = be16(r, 12) as usize;
    utf16be(sub(r, 14, n * 2))
}

/// Inline data of a `com.apple.decmpfs` attribute record.
fn inline_decmpfs(r: &[u8]) -> Option<&[u8]> {
    if be16(r, 0) < 12 || attr_name(r) != decmpfs::XATTR_NAME {
        return None;
    }
    let data = r.get(2 + be16(r, 0) as usize..)?;
    if be32(data, 0) != ATTR_INLINE_DATA {
        return None;
    }
    let size = be32(data, 12) as usize;
    let d = sub(data, 16, size);
    (d.len() == size).then_some(d)
}

/// Journal header (`journal_header`). All fields are in the byte order of the machine
/// that wrote the journal; `endian` reveals it.
struct JournalHeader {
    little_endian: bool,
    /// End of the newest transaction (offset in the buffer).
    end: u64,
    /// Size of the buffer including header.
    size: u64,
    /// Size of a block list in bytes.
    blhdr_size: u64,
    /// Sector size: size of the header, unit of the target block numbers, grid of the block lists.
    jhdr_size: u64,
}

impl JournalHeader {
    /// Layout: magic(4) endian(4) start(8) end(8) size(8) blhdr_size(4) checksum(4)
    /// jhdr_size(4); the checksum covers these 44 bytes (field `checksum` as 0).
    fn parse(b: &[u8], buffer: u64) -> Option<JournalHeader> {
        let little_endian = if le32(b, 0) == JNL_MAGIC && le32(b, 4) == JNL_ENDIAN {
            true
        } else if be32(b, 0) == JNL_MAGIC && be32(b, 4) == JNL_ENDIAN {
            false
        } else {
            return None;
        };
        let mut j = JournalHeader {
            little_endian,
            end: 0,
            size: 0,
            blhdr_size: 0,
            jhdr_size: 0,
        };
        let mut head = b.get(..44)?.to_vec();
        head[36..40].fill(0);
        if journal_checksum(&head) != j.u32(b, 36) {
            return None;
        }
        j.end = j.u64(b, 16);
        j.size = j.u64(b, 24);
        j.blhdr_size = u64::from(j.u32(b, 32));
        j.jhdr_size = u64::from(j.u32(b, 40));
        let start = j.u64(b, 8);
        let ok = (512..=32768).contains(&j.jhdr_size)
            && j.jhdr_size.is_power_of_two()
            && (48..=16 << 20).contains(&j.blhdr_size)
            && j.size <= buffer
            && j.size.is_multiple_of(j.jhdr_size)
            && j.size >= j.jhdr_size + j.blhdr_size
            && (j.jhdr_size..=j.size).contains(&start)
            && (j.jhdr_size..=j.size).contains(&j.end);
        ok.then_some(j)
    }

    fn u16(&self, b: &[u8], off: usize) -> u16 {
        let v = be16(b, off);
        if self.little_endian {
            v.swap_bytes()
        } else {
            v
        }
    }

    fn u32(&self, b: &[u8], off: usize) -> u32 {
        if self.little_endian {
            le32(b, off)
        } else {
            be32(b, off)
        }
    }

    fn u64(&self, b: &[u8], off: usize) -> u64 {
        if self.little_endian {
            le64(b, off)
        } else {
            be64(b, off)
        }
    }

    /// Does `b` (32 bytes) start with a valid block list? Layout: max_blocks(2)
    /// num_blocks(2) bytes_used(4) checksum(4) flags(4), then the entries `block_info` of
    /// 16 bytes; the checksum covers the first 32 bytes (field `checksum` as 0).
    fn block_list_ok(&self, b: &[u8]) -> bool {
        let (max, num) = (u64::from(self.u16(b, 0)), u64::from(self.u16(b, 2)));
        let used = u64::from(self.u32(b, 4));
        if b.len() < 32
            || num == 0
            || num > max
            || (max + 1) * 16 > self.blhdr_size
            || used < self.blhdr_size
            || used > self.size
        {
            return false;
        }
        let mut head = [0u8; 32];
        head.copy_from_slice(&b[..32]);
        head[8..12].fill(0);
        journal_checksum(&head) == self.u32(b, 8)
    }
}

/// Checksum of the journal structures (`calc_checksum` of the public journal sources).
fn journal_checksum(b: &[u8]) -> u32 {
    let mut c = 0u32;
    for &x in b {
        c = (c << 8) ^ c.wrapping_add(u32::from(x));
    }
    !c
}

/// Is `node` structured like a leaf node (kind −1, height 1, record offsets
/// ascending from 14 and before the offset table)?
fn leaf_node_ok(node: &[u8]) -> bool {
    let ns = node.len();
    let nrec = be16(node, 10) as usize;
    if ns < 512 || node[8] != 0xFF || node[9] != 1 || 14 + 2 * (nrec + 1) > ns {
        return false;
    }
    let table = ns - 2 * (nrec + 1);
    let mut prev = 0usize;
    for i in 0..=nrec {
        let off = be16(node, ns - 2 * (i + 1)) as usize;
        if (i == 0 && off != 14) || off <= prev || off > table {
            return false;
        }
        prev = off;
    }
    true
}

/// A deleted file record; from a thread record without times and fork.
struct DeletedFile {
    id: u32,
    parent: u32,
    name: String,
    /// createDate, contentModDate, attributeModDate, accessDate.
    times: [u32; 4],
    data: Option<Fork>,
    rsrc: Option<Fork>,
    /// BSD flag UF_COMPRESSED: the content is in the decmpfs attribute or resource fork.
    compressed: bool,
    /// Valid record of a journal copy (not from slack).
    valid: bool,
    state: &'static str,
}

/// Extents (start block, block count) of an overflow record.
type Extents = Vec<(u32, u32)>;

/// Versions of an overflow or attribute record; `true`: valid record of a
/// journal copy.
type Versions<T> = Vec<(bool, T)>;

/// Versions in ranking order: first the valid records of the journal copies (newest
/// first), then the remnants from slack in order of discovery.
fn by_rank<T>(v: &Versions<T>) -> impl Iterator<Item = &T> {
    let valid = v.iter().filter(|c| c.0);
    valid.chain(v.iter().filter(|c| !c.0)).map(|c| &c.1)
}

/// Records a version if it is new; `true` if it was added.
fn add_version<T: PartialEq>(v: &mut Versions<T>, valid: bool, item: T) -> bool {
    if let Some(old) = v.iter_mut().find(|c| c.1 == item) {
        old.0 |= valid;
        return false;
    }
    if v.len() >= MAX_CANDIDATES {
        return false;
    }
    v.push((valid, item));
    true
}

/// Finds of the search for deleted records. The search runs first in the trees themselves
/// (slack, free nodes), then in the journal from the newest to the oldest copy.
///
/// If several versions of a file exist (a node was split, the file was changed
/// later), the one with the newest `attributeModDate` counts – only the system sets that date,
/// on every change. On a tie a valid record of a journal copy takes precedence over
/// a remnant from slack (the newest copy that still contained the file is its
/// last state), otherwise the first find counts.
#[derive(Default)]
struct Found {
    /// One file record per catalog ID.
    files: Vec<DeletedFile>,
    /// Files of which only the thread record was found.
    threads: Vec<DeletedFile>,
    /// Catalog ID → index in `files`.
    file_ids: HashMap<u32, usize>,
    thread_ids: HashSet<u32>,
    /// Folder ID → (parent ID, name).
    folders: HashMap<u32, (u32, String)>,
    /// Remnants of the extents overflow tree: (file ID, fork type, first block) → versions.
    extents: HashMap<(u32, u8, u32), Versions<Extents>>,
    /// Remnants of `com.apple.decmpfs` attributes: file ID → versions.
    decmpfs: HashMap<u32, Versions<Box<[u8]>>>,
    /// Number of overflow and attribute remnants.
    side: usize,
    /// Block count of the volume (plausibility of the extents).
    total_blocks: u64,
}

impl Found {
    fn full(&self) -> bool {
        self.files.len() + self.threads.len() >= MAX_DELETED
    }

    /// Searches `b` for records of the tree `tree` (`None`: all three trees).
    fn scan(&mut self, b: &[u8], state: &'static str, tree: Option<Tree>, valid: bool) {
        self.scan_limit(b, b.len(), state, tree, valid);
    }

    /// Does `r` start with a record of the tree `tree`? Returns its length.
    fn at(
        &mut self,
        r: &[u8],
        state: &'static str,
        tree: Option<Tree>,
        valid: bool,
    ) -> Option<usize> {
        let mut len = None;
        if tree.is_none_or(|t| t == Tree::Catalog) {
            len = self
                .record(r, state, valid)
                .or_else(|| self.thread(r, state));
        }
        if len.is_none() && tree.is_none_or(|t| t == Tree::Extents) {
            len = self.extent_record(r, valid);
        }
        if len.is_none() && tree.is_none_or(|t| t == Tree::Attributes) {
            len = self.attr_record(r, valid);
        }
        len
    }

    /// Searches `b` at even offsets below `limit` for records: catalog (key
    /// plus file or folder data, thread records), extents overflow, decmpfs attributes.
    /// Fragments fail the check.
    fn scan_limit(
        &mut self,
        b: &[u8],
        limit: usize,
        state: &'static str,
        tree: Option<Tree>,
        valid: bool,
    ) {
        let mut pos = 0usize;
        while pos + 20 <= b.len() && pos < limit && !self.full() {
            pos += self.at(&b[pos..], state, tree, valid).unwrap_or(2);
        }
    }

    /// Record of the extents overflow tree: key keyLength(2)=10 forkType(1) pad(1)
    /// fileID(4) startBlock(4), then eight extents (start block, block count). Used extents
    /// are contiguous at the front and lie within the volume. Returns the length.
    fn extent_record(&mut self, r: &[u8], valid: bool) -> Option<usize> {
        const LEN: usize = 12 + 64;
        let r = r.get(..LEN)?;
        let (fork_type, id, start) = (r[2], be32(r, 4), be32(r, 8));
        if be16(r, 0) != 10
            || !matches!(fork_type, DATA_FORK | RSRC_FORK)
            || r[3] != 0
            || id < FIRST_USER_ID
            || start == 0
        {
            return None;
        }
        let mut ext = Vec::with_capacity(8);
        let mut gap = false;
        for i in 0..8 {
            let (s, c) = (be32(r, 12 + i * 8), be32(r, 16 + i * 8));
            if c == 0 {
                gap = true;
                if s != 0 {
                    return None;
                }
            } else if gap || s == 0 || s as u64 + c as u64 > self.total_blocks {
                return None;
            } else {
                ext.push((s, c));
            }
        }
        if ext.is_empty() {
            return None;
        }
        if self.side < MAX_SIDE_RECORDS {
            let v = self.extents.entry((id, fork_type, start)).or_default();
            self.side += usize::from(add_version(v, valid, ext));
        }
        Some(LEN)
    }

    /// Inline attribute record `com.apple.decmpfs`: key keyLength(2)=46 pad(2) fileID(4)
    /// startBlock(4)=0 nameLength(2)=17 name (UTF-16BE), then recordType(4)=0x10 reserved(8)
    /// attrSize(4) and the data with decmpfs header. Returns the length.
    fn attr_record(&mut self, r: &[u8], valid: bool) -> Option<usize> {
        const NAME: &[u8] = decmpfs::XATTR_NAME.as_bytes();
        const KEY: usize = 14 + 2 * NAME.len();
        let id = be32(r, 4);
        if be16(r, 0) as usize != KEY - 2
            || be16(r, 2) != 0
            || be32(r, 8) != 0
            || be16(r, 12) as usize != NAME.len()
            || id < FIRST_USER_ID
        {
            return None;
        }
        let name = r.get(14..KEY)?.as_chunks::<2>().0;
        if !name.iter().zip(NAME).all(|(c, n)| c[0] == 0 && c[1] == *n) {
            return None;
        }
        let d = &r[KEY..];
        let size = be32(d, 12) as usize;
        if be32(d, 0) != ATTR_INLINE_DATA || !(16..=32768).contains(&size) {
            return None;
        }
        let data = d.get(16..16 + size)?;
        decmpfs::header(data)?;
        if self.side < MAX_SIDE_RECORDS {
            let v = self.decmpfs.entry(id).or_default();
            self.side += usize::from(add_version(v, valid, data.into()));
        }
        Some(KEY + 16 + size + (size & 1))
    }

    /// Thread record: key (length 6, catalog ID, empty name), data recordType(2)
    /// reserved(2) parentID(4) name. Returns the length.
    fn thread(&mut self, r: &[u8], state: &'static str) -> Option<usize> {
        const FOLDER_THREAD: u16 = 3;
        const FILE_THREAD: u16 = 4;
        let (id, kind, parent) = (be32(r, 2), be16(r, 8), be32(r, 12));
        let name_len = be16(r, 16) as usize;
        if be16(r, 0) != 6
            || be16(r, 6) != 0
            || !matches!(kind, FOLDER_THREAD | FILE_THREAD)
            || be16(r, 10) != 0
            || id < FIRST_USER_ID
            || parent < ROOT_FOLDER_ID
            || parent == id
        {
            return None;
        }
        let name = record_name(r.get(18..18 + name_len * 2)?)?;
        if kind == FOLDER_THREAD {
            self.folders.entry(id).or_insert((parent, name));
        } else if self.thread_ids.insert(id) {
            self.threads.push(DeletedFile {
                id,
                parent,
                name,
                times: [0; 4],
                data: None,
                rsrc: None,
                compressed: false,
                valid: false,
                state,
            });
        }
        Some(18 + name_len * 2)
    }

    /// Checks whether `r` starts with a plausible record; returns its length.
    fn record(&mut self, r: &[u8], state: &'static str, valid: bool) -> Option<usize> {
        // Key: keyLength(2) parentID(4) nameLength(2) name (UTF-16BE)
        let key_len = be16(r, 0) as usize;
        let name_len = be16(r, 6) as usize;
        if !(1..=255).contains(&name_len) || key_len != 6 + 2 * name_len {
            return None;
        }
        let parent = be32(r, 2);
        let d = r.get(2 + key_len..)?;
        let kind = be16(d, 0);
        let len = match kind {
            FOLDER_RECORD => CATALOG_FOLDER_LEN,
            FILE_RECORD => CATALOG_FILE_LEN,
            _ => return None,
        };
        let d = d.get(..len)?;
        let id = be32(d, 8);
        // Flags: only the low bits are assigned; without a creation date no real record.
        if parent < ROOT_FOLDER_ID
            || id < FIRST_USER_ID
            || id == parent
            || be16(d, 2) & 0xFE00 != 0
            || be32(d, 12) == 0
        {
            return None;
        }
        let name = record_name(sub(r, 8, name_len * 2))?;
        let total = 2 + key_len + len;
        if kind == FOLDER_RECORD {
            self.folders.entry(id).or_insert((parent, name));
            return Some(total);
        }
        let mode = be16(d, 42);
        let special = mode & S_IFMT != S_IFREG && mode & S_IFMT != 0;
        let link = matches!(
            (be32(d, 48), be32(d, 52)),
            (0x686C_6E6B, 0x6866_732B) | (0x736C_6E6B, 0x7268_6170)
        );
        if !plausible_fork(&d[88..168]) || !plausible_fork(&d[168..248]) {
            return None;
        }
        // Symlinks, devices and link stand-ins are not files with their own content.
        if !special && !link {
            let f = DeletedFile {
                id,
                parent,
                name,
                times: [be32(d, 12), be32(d, 16), be32(d, 20), be32(d, 24)],
                data: Some(fork(&d[88..168])),
                rsrc: Some(fork(&d[168..248])),
                compressed: d[41] as u32 & decmpfs::UF_COMPRESSED != 0,
                valid,
                state,
            };
            match self.file_ids.get(&id).and_then(|&i| self.files.get_mut(i)) {
                // Newest change first (attributeModDate), then valid before remnant.
                Some(old) => {
                    if (f.times[2], f.valid) > (old.times[2], old.valid) {
                        *old = f;
                    }
                }
                None => {
                    self.file_ids.insert(id, self.files.len());
                    self.files.push(f);
                }
            }
        }
        Some(total)
    }
}

/// Name from a deleted record (UTF-16BE, 1–255 characters): without control characters and
/// invalid surrogates.
fn record_name(raw: &[u8]) -> Option<String> {
    if raw.is_empty()
        || raw.len() > 510
        || raw
            .as_chunks::<2>()
            .0
            .iter()
            .any(|c| c[0] == 0 && c[1] < 0x20)
    {
        return None;
    }
    let name = posix_name(&utf16be(raw));
    component(name).filter(|n| !n.contains('\u{FFFD}'))
}

/// Fork data of a deleted record: block count and size match each other, used
/// extents are contiguous at the front and do not exceed the block count.
fn plausible_fork(b: &[u8]) -> bool {
    let size = be64(b, 0);
    let total = be32(b, 12) as u64;
    // Blocks are at most 1 MiB; data without blocks does not exist.
    if size > total << 20 {
        return false;
    }
    let mut blocks = 0u64;
    let mut gap = false;
    for i in 0..8 {
        let (start, count) = (be32(b, 16 + i * 8), be32(b, 20 + i * 8));
        if count == 0 {
            gap = true;
            if start != 0 {
                return false;
            }
        } else if gap {
            return false;
        } else {
            blocks += count as u64;
        }
    }
    blocks <= total && (blocks == total || be32(b, 76) != 0)
}

/// File records of the catalog by catalog ID, during the pass through the catalog.
/// Densely packed in chunks of 1 MiB and without the trailing zeros (empty resource fork,
/// unused extents): around 120 instead of 250 bytes per file and no individual allocation – with
/// millions of files the largest item of the pass.
#[derive(Default)]
struct FileRecords {
    /// Catalog ID → (chunk, offset within it).
    at: HashMap<u32, (u32, u32)>,
    chunks: Vec<Vec<u8>>,
}

impl FileRecords {
    const CHUNK: usize = 1 << 20;

    /// Records the record `rec` (at most [`CATALOG_FILE_LEN`] bytes); an earlier one with
    /// the same ID is replaced.
    fn insert(&mut self, id: u32, rec: &[u8]) {
        let rec = &rec[..rec.len().min(CATALOG_FILE_LEN)];
        let used = rec.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        if self
            .chunks
            .last()
            .is_none_or(|c| c.capacity() - c.len() < used + 1)
        {
            self.chunks.push(Vec::with_capacity(Self::CHUNK));
        }
        let chunk = self.chunks.len() - 1;
        let Some(c) = self.chunks.last_mut() else {
            return;
        };
        self.at.insert(id, (chunk as u32, c.len() as u32));
        c.push(used as u8);
        c.extend_from_slice(&rec[..used]);
    }

    fn contains(&self, id: u32) -> bool {
        self.at.contains_key(&id)
    }

    fn len(&self) -> usize {
        self.at.len()
    }

    /// The record in full length.
    fn get(&self, id: u32) -> Option<[u8; CATALOG_FILE_LEN]> {
        let &(chunk, off) = self.at.get(&id)?;
        let c = self.chunks.get(chunk as usize)?;
        let used = usize::from(*c.get(off as usize)?);
        let mut rec = [0u8; CATALOG_FILE_LEN];
        rec[..used].copy_from_slice(c.get(off as usize + 1..off as usize + 1 + used)?);
        Some(rec)
    }
}

/// Private metadata folder for hard links (TN1150, "Hard Links") in the root directory.
const PRIVATE_DATA_DIR: &str = "\0\0\0\0HFS+ Private Data";

/// Link reference → catalog ID of the indirect node file. The file is named `iNode<reference>`
/// and lies in the private metadata folder; its catalog ID is **not** the reference (Linux
/// and older Mac OS X versions assign the reference randomly).
fn link_targets(children: &HashMap<u32, Vec<(String, Child)>>) -> HashMap<u32, u32> {
    let private = children.get(&ROOT_FOLDER_ID).and_then(|l| {
        l.iter().find_map(|(n, c)| match c {
            Child::Folder(id) if n == PRIVATE_DATA_DIR => Some(*id),
            _ => None,
        })
    });
    let mut out = HashMap::new();
    for (name, child) in private.and_then(|p| children.get(&p)).into_iter().flatten() {
        if let Child::File(id) = child
            && let Some(Ok(n)) = name.strip_prefix("iNode").map(str::parse::<u32>)
        {
            out.entry(n).or_insert(*id);
        }
    }
    out
}

/// Folders with children that were not reached (not in `seen`), ascending from the end of the
/// list, except those below the `private` metadata folders. With `roots` only those without a
/// folder record of their own, i.e. the upper end of a detached subtree; otherwise all that are
/// left (cycles, too deep).
fn lost_folders(
    children: &HashMap<u32, Vec<(String, Child)>>,
    seen: &mut HashSet<u32>,
    private: &[u32],
    roots: bool,
) -> Vec<u32> {
    /// Parent of the root folder, holds only the volume name.
    const ROOT_PARENT_ID: u32 = 1;
    let sub = |id: &u32| {
        children.get(id).into_iter().flatten().filter_map(|c| {
            if let Child::Folder(f) = c.1 {
                Some(f)
            } else {
                None
            }
        })
    };
    let mut todo = private.to_vec();
    while let Some(id) = todo.pop() {
        if seen.insert(id) {
            todo.extend(sub(&id));
        }
    }
    let mut lost: Vec<u32> = children
        .keys()
        .copied()
        .filter(|id| *id != ROOT_PARENT_ID && !seen.contains(id))
        .collect();
    if roots {
        let known: HashSet<u32> = children.keys().flat_map(sub).collect();
        lost.retain(|id| !known.contains(id));
    }
    lost.sort_unstable_by_key(|id| std::cmp::Reverse(*id));
    lost
}

impl FileSystem for HfsPlus {
    fn warnings(&self) -> Vec<String> {
        self.warnings.lock().map(|w| w.clone()).unwrap_or_default()
    }

    fn kind(&self) -> &'static str {
        if self.hfsx { "hfsx" } else { "hfsplus" }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = self.index.get(path)?;
        // Deleted compressed file: attribute and extents come from the remnants.
        if let Some(d) = &loc.decmpfs {
            let fork = match &loc.rsrc {
                Some(rsrc) if decmpfs::needs_rsrc(d) => Some(self.runs(rsrc, loc.id, RSRC_FORK)?),
                _ => None,
            };
            return decmpfs::open(d, fork, FMT);
        }
        if let Some(rsrc) = &loc.rsrc
            && let Some(d) = self.decmpfs_attr(loc.id)?
        {
            let fork = if decmpfs::needs_rsrc(&d) {
                Some(self.runs(rsrc, loc.id, RSRC_FORK)?)
            } else {
                None
            };
            return decmpfs::open(&d, fork, FMT);
        }
        // Without the attribute the content of a compressed file is not known: its data fork is
        // empty.
        if loc.rsrc.is_some() && loc.data.size == 0 {
            return Err(ImageError::corrupt(
                FMT,
                "decmpfs attribute of the compressed file missing",
            ));
        }
        let r = self.runs(&loc.data, loc.id, loc.fork_type)?;
        // HFS+ has no sparse files: a gap means missing or invalid extents.
        let lost = gaps(r.runs(), loc.data.size);
        Ok(with_lost(Box::new(r), "hfsplus", lost))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        // Compressed files have no contiguous data area of their own.
        if loc.rsrc.is_some() || loc.decmpfs.is_some() || loc.data.size == 0 {
            return None;
        }
        let &(start, _) = loc.data.extents.first()?;
        Some(self.base + start as u64 * self.block_size)
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        self.free_space().cloned()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Journal header and block list in both byte orders (Intel/ARM and PowerPC); wrong
    /// checksums and sizes that do not match the buffer fail.
    #[test]
    fn journal_header_and_block_list() {
        for le in [true, false] {
            let w16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            let w32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            let w64 = |v: u64| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            let mut h = Vec::new();
            h.extend(w32(JNL_MAGIC));
            h.extend(w32(JNL_ENDIAN));
            h.extend(w64(4096)); // start
            h.extend(w64(8192)); // end
            h.extend(w64(1 << 20)); // size
            h.extend(w32(4096)); // blhdr_size
            h.extend(w32(0)); // checksum
            h.extend(w32(512)); // jhdr_size
            let c = journal_checksum(&h);
            h[36..40].copy_from_slice(&w32(c));
            let j = JournalHeader::parse(&h, 1 << 20).unwrap();
            assert_eq!(
                (j.little_endian, j.end, j.size, j.blhdr_size, j.jhdr_size),
                (le, 8192, 1 << 20, 4096, 512)
            );
            assert!(JournalHeader::parse(&h, (1 << 20) - 512).is_none());
            let mut bad = h.clone();
            bad[9] ^= 1;
            assert!(JournalHeader::parse(&bad, 1 << 20).is_none());
            assert!(JournalHeader::parse(&h[..40], 1 << 20).is_none());

            let mut b = Vec::new();
            b.extend(w16(255)); // max_blocks
            b.extend(w16(3)); // num_blocks
            b.extend(w32(4096 + 2 * 512)); // bytes_used
            b.extend(w32(0)); // checksum
            b.extend(w32(1)); // flags
            b.extend([0u8; 12]);
            b.extend(w32(7)); // binfo[0]: sequence number
            let c = journal_checksum(&b);
            b[8..12].copy_from_slice(&w32(c));
            assert!(j.block_list_ok(&b));
            assert!(!j.block_list_ok(&b[..31]));
            b[30] ^= 1;
            assert!(!j.block_list_ok(&b));
        }
        assert_eq!(journal_checksum(&[0; 32]), u32::MAX);
        assert!(JournalHeader::parse(&[0; 512], 1 << 20).is_none());
    }

    #[test]
    fn leaf_nodes_are_checked() {
        let mut n = vec![0u8; 512];
        (n[8], n[9]) = (0xFF, 1);
        n[10..12].copy_from_slice(&2u16.to_be_bytes());
        for (i, off) in [14u16, 100, 300].iter().enumerate() {
            n[510 - 2 * i..512 - 2 * i].copy_from_slice(&off.to_be_bytes());
        }
        assert!(leaf_node_ok(&n));
        n[508..510].copy_from_slice(&400u16.to_be_bytes()); // offsets not ascending
        assert!(!leaf_node_ok(&n));
        n[508..510].copy_from_slice(&100u16.to_be_bytes());
        n[8] = 0; // index node
        assert!(!leaf_node_ok(&n));
        assert!(!leaf_node_ok(&[0xFF; 512]));
    }

    /// Hard links point to `iNode<reference>` in the private folder, not to the catalog ID
    /// with the value of the reference (file 77 here would be the wrong target).
    #[test]
    fn hard_links_resolve_by_inode_name() {
        let mut children: HashMap<u32, Vec<(String, Child)>> = HashMap::new();
        children.insert(
            ROOT_FOLDER_ID,
            vec![
                (PRIVATE_DATA_DIR.to_string(), Child::Folder(18)),
                ("a".to_string(), Child::File(77)),
            ],
        );
        children.insert(
            18,
            vec![
                ("iNode77".to_string(), Child::File(30)),
                ("iNode1073741000".to_string(), Child::File(31)),
                ("iNodeX".to_string(), Child::File(32)),
                ("temp5".to_string(), Child::File(33)),
            ],
        );
        let l = link_targets(&children);
        assert_eq!(l.get(&77), Some(&30));
        assert_eq!(l.get(&1_073_741_000), Some(&31));
        assert_eq!(l.len(), 2);
        assert!(link_targets(&HashMap::new()).is_empty());
    }

    #[test]
    fn slash_in_names_becomes_colon() {
        assert_eq!(posix_name("Notizen 12/24.txt"), "Notizen 12:24.txt");
        assert!(component(posix_name("a/b")).is_some());
    }
}
