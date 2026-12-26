//! APFS (read-only, unencrypted volumes only), following Apple's "Apple File System
//! Reference". Container superblock (newest valid checkpoint from the
//! descriptor area), object maps, volume superblocks, file system B-tree (inodes,
//! directory entries, file extents) and – for sealed volumes – the fext tree.
//! Sealed volumes store their file system tree nodes without object header
//! (`BTNODE_NOHEADER`, no checksum) and index entries with relative child IDs (root ID + value).
//! All objects are checked via Fletcher-64. Multiple volumes get their name as a
//! path prefix. Encrypted volumes lead to [`ImageError::Encrypted`].
//!
//! Deleted files (`[deleted]/xid-<n>/…`, ADR 0028): APFS writes copy-on-write, earlier
//! states remain until their blocks are reallocated. Read are (a) entries of the
//! current volume object map that are not the newest mapping of their object (held by
//! snapshots), and (b) the object maps of the older container superblocks in the
//! checkpoint descriptor area. From every leaf of the file system tree that is no longer
//! valid today, inodes, file extents and directory entries are taken; every node must pass
//! checksum, type, object ID and transaction ID (≤ state). A file counts as
//! deleted if its inode is missing today; if the inode still exists but under a different name,
//! the earlier path appears with size 0. `<n>` is for (a) the transaction of the leaf, for (b) that of the
//! checkpoint; per file the first find counts (snapshots before checkpoints, newer before older).
//! The path comes from name and parent ID in the inode; if an ancestor is missing, the file is under
//! `[orphan]/`. Content exists only if all extents are free according to the space manager (chunk bitmaps and
//! free queue of the current state) or a snapshot holds them; otherwise size 0.
//! Transparently compressed deleted files are read like allocated ones, from the records
//! of the earlier state: the attribute `com.apple.decmpfs` (embedded or as a data stream) and,
//! if the type requires it, `com.apple.ResourceFork`; their data streams are subject to the same
//! check as file extents (complete, free or held by a snapshot). Types
//! that the reader can decompress are opened on a trial basis.
//! [`FileSystem::unallocated`] returns the free ranges of the space manager.
//!
//! Deliberate limits for deleted files:
//! - Sealed volumes (Signed System Volume) and volumes with a physical file system tree:
//!   no entries. Earlier leaves are found via the volume object map; a
//!   physical tree has none, one would have to walk the earlier roots completely. For sealed
//!   volumes the extents also lie in the fext tree, whose records carry no state.
//!   A sealed system volume only changes through system updates (new snapshot, new
//!   seal), user data lies on the data volume; and there is no tool with which
//!   such a volume including a deletion could be produced for testing.
//! - Fusion Drive: the reader opens a single device. Addresses of the second tier (tier 2,
//!   hard disk) lie outside and are never read; `unallocated()` therefore reports
//!   only the free ranges of the main device.

use super::decmpfs;
use super::util::{
    Index, MAX_DEPTH, Run, RunList, RunReader, allocated_bytes, check_count, component, gaps, join,
    le16, le32, le64, mapping_losses, mapping_lost, path_name, read_vec, sub, valid_name,
    with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

const FMT: &str = "apfs";
const NX_MAGIC: u32 = 0x4253_584E; // "NXSB"
const APSB_MAGIC: u32 = 0x4253_5041; // "APSB"
const OBJECT_TYPE_NX_SUPERBLOCK: u32 = 0x1;
const OBJECT_TYPE_BTREE: u32 = 0x2;
const OBJECT_TYPE_BTREE_NODE: u32 = 0x3;
const OBJECT_TYPE_SPACEMAN: u32 = 0x5;
const OBJECT_TYPE_SPACEMAN_CAB: u32 = 0x6;
const OBJECT_TYPE_SPACEMAN_CIB: u32 = 0x7;
const OBJECT_TYPE_OMAP: u32 = 0xB;
const OBJECT_TYPE_CHECKPOINT_MAP: u32 = 0xC;
const OBJECT_TYPE_FSTREE: u32 = 0xE;
const INO_EXT_TYPE_NAME: u8 = 4;
const INODE_IS_SPARSE: u64 = 0x200;
/// Upper limit for object map nodes when searching for deleted files.
const MAX_OMAP_NODES: usize = 1 << 20;
/// This many object map nodes (one block each) stay in memory for the search.
const MAX_OMAP_NODE_CACHE: usize = 2048;
/// Index (non-leaf) nodes of the file system trees kept in memory (4 KiB each): every
/// lookup of a file's extents or attributes runs from the root.
const MAX_FS_NODE_CACHE: usize = 4096;
/// Upper limit for earlier leaves of the file system tree (one block each); beyond it the
/// search ends, what has been found so far is kept.
const MAX_OLD_NODES: usize = 1 << 18;
/// Upper limit for the size of an ephemeral object (space manager).
const MAX_EPHEMERAL: usize = 64 << 20;
const OBJECT_TYPE_FS: u32 = 0xD;
const OBJ_PHYSICAL: u32 = 0x4000_0000;
const BTNODE_ROOT: u16 = 0x1;
const BTNODE_LEAF: u16 = 0x2;
const BTNODE_FIXED_KV_SIZE: u16 = 0x4;
/// Index entries carry a hash of the child (sealed volumes). In the virtual file system tree of
/// a sealed volume the child ID is stored relative to the object ID of the tree's root.
const BTNODE_HASHED: u16 = 0x8;
/// Node stored without an object header (file system and fext trees of sealed volumes):
/// no checksum; integrity comes from the hash in the parent's index entry.
const BTNODE_NOHEADER: u16 = 0x10;
const OMAP_VAL_DELETED: u32 = 0x1;
const APFS_FS_UNENCRYPTED: u64 = 0x1;
const INCOMPAT_CASE_INSENSITIVE: u64 = 0x1;
const INCOMPAT_NORMALIZATION_INSENSITIVE: u64 = 0x8;
const INCOMPAT_SEALED_VOLUME: u64 = 0x20;
/// Directory entry keys carry a name hash (`j_drec_hashed_key_t`) on these volumes.
const INCOMPAT_HASHED_NAMES: u64 = INCOMPAT_CASE_INSENSITIVE | INCOMPAT_NORMALIZATION_INSENSITIVE;
const TYPE_INODE: u8 = 3;
const TYPE_FILE_EXTENT: u8 = 8;
const TYPE_DIR_REC: u8 = 9;
const TYPE_XATTR: u8 = 4;
const XATTR_DATA_STREAM: u16 = 0x1;
const XATTR_DATA_EMBEDDED: u16 = 0x2;
const INO_EXT_TYPE_DSTREAM: u8 = 8;
const ROOT_DIR_INO: u64 = 2;
const OBJ_ID_MASK: u64 = 0x0FFF_FFFF_FFFF_FFFF;
const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;
const MAX_TREE_DEPTH: u16 = 16;

pub(crate) fn detect(b: &[u8]) -> bool {
    le32(b, 32) == NX_MAGIC
}

/// Fletcher-64 over an object without the first 8 bytes (checksum).
pub(crate) fn fletcher64(data: &[u8]) -> u64 {
    let modv: u64 = 0xFFFF_FFFF;
    let (mut s1, mut s2) = (0u64, 0u64);
    // Modulo only every 1024 words: s1 < 2^32 · 1025 and s2 < 2^32 · (1 + 1024 + 1024·1025/2)
    // stay far below 2^64, the result is the same (every node is checked this way).
    for part in data.as_chunks::<4>().0.chunks(1024) {
        for c in part {
            s1 += u32::from_le_bytes(*c) as u64;
            s2 += s1;
        }
        s1 %= modv;
        s2 %= modv;
    }
    let c1 = modv - ((s1 + s2) % modv);
    let c2 = modv - ((s1 + c1) % modv);
    (c2 << 32) | c1
}

fn checksum_ok(obj: &[u8]) -> bool {
    obj.len() > 8 && fletcher64(&obj[8..]) == le64(obj, 0)
}

/// B-tree node without object header (`BTNODE_NOHEADER`): the 32 header bytes are zero.
fn is_noheader_node(b: &[u8]) -> bool {
    b.len() >= 96 && b[..32].iter().all(|&x| x == 0) && le16(b, 32) & BTNODE_NOHEADER != 0
}

/// Callback for a record (key, value) of the file system tree.
type RecordFn<'a> = dyn FnMut(&[u8], &[u8]) -> Result<()> + 'a;

struct Volume {
    /// Object ID of the volume superblock (the same across all states).
    oid: u64,
    prefix: String,
    omap_root: u64,
    physical_tree: bool,
    root_tree: u64,
    fext_tree: Option<u64>,
    hashed_names: bool,
}

impl Volume {
    /// Object ID of a child from an index entry of the file system tree. Sealed volumes
    /// (hashed nodes) store it relative to the object ID of the tree's root.
    fn child_oid(&self, node_flags: u16, raw: u64) -> u64 {
        if node_flags & BTNODE_HASHED != 0 && !self.physical_tree {
            self.root_tree.wrapping_add(raw)
        } else {
            raw
        }
    }
}

/// Copies inode times (creation, modification, change, access in Unix milliseconds; APFS keeps
/// nanoseconds) into an entry.
fn set_times(e: &mut Entry, [b, m, c, a]: [i64; 4]) {
    e.set_unix_ms(crate::T_B, Some(b));
    e.set_unix_ms(crate::T_M, Some(m));
    e.set_unix_ms(crate::T_C, Some(c));
    e.set_unix_ms(crate::T_A, Some(a));
}

#[derive(Clone)]
struct InodeInfo {
    private_id: u64,
    mode: u16,
    size: u64,
    /// Creation, modification, change, access in Unix milliseconds.
    times: [i64; 4],
    compressed: bool,
}

/// Location of a file: volume, data stream ID, size, inode, transparently compressed?
#[derive(Clone, Copy)]
struct Loc {
    vol: usize,
    private_id: u64,
    size: u64,
    inode: u64,
    compressed: bool,
    /// Deleted file: index in `Apfs::deleted`.
    del: Option<u32>,
}

/// What the current state of a volume provides for the search for deleted files.
struct Live {
    /// All inode IDs.
    ids: HashSet<u64>,
    /// Directory inode → path (with volume prefix).
    dirs: HashMap<u64, String>,
}

/// Inode from an earlier state.
struct OldInode {
    /// State (`xid-<n>`).
    state: u64,
    /// Held by a snapshot: the extents are allocated and valid.
    held: bool,
    parent: u64,
    private_id: u64,
    mode: u16,
    size: u64,
    /// Creation, modification, change, access in Unix milliseconds.
    times: [i64; 4],
    name: Option<String>,
    compressed: bool,
    sparse: bool,
}

/// Extents of a data stream: (file offset, length in bytes, block).
type OldExtents = Vec<(u64, u64, u64)>;

/// Compression attributes of an inode from an earlier state.
struct OldXattrs {
    state: u64,
    decmpfs: Option<Xattr>,
    rsrc: Option<Xattr>,
}

/// Content of a deleted file.
enum Deleted {
    /// Extents of the data stream.
    Runs(Vec<Run>),
    /// Transparently compressed: decmpfs attribute and, depending on type, the resource fork.
    Packed {
        attr: Vec<u8>,
        rsrc: Option<OldFork>,
    },
}

/// Resource fork of a deleted compressed file: embedded or as a data stream
/// (runs, size).
enum OldFork {
    Mem(Vec<u8>),
    Runs(Vec<Run>, u64),
}

/// Reader over data in memory (embedded attribute).
fn mem_reader(d: Vec<u8>) -> RunReader {
    let len = d.len() as u64;
    let dev: Arc<dyn BlockDevice> = Arc::new(crate::MemDevice(d));
    let run = Run {
        logical: 0,
        len,
        phys: Some(0),
    };
    RunReader::new(dev, vec![run], len)
}

/// Records from earlier leaves of the file system tree; keys start with the
/// object ID of the volume. Per key the first find counts.
#[derive(Default)]
struct Harvest {
    inodes: BTreeMap<(u64, u64), OldInode>,
    /// (volume, data stream) → (state, extents).
    extents: HashMap<(u64, u64), (u64, OldExtents)>,
    /// (volume, child) → (parent ID, name) as fallback for inodes without a name field.
    drecs: HashMap<(u64, u64), (u64, String)>,
    /// (volume, inode) → `com.apple.decmpfs` and `com.apple.ResourceFork`.
    xattrs: HashMap<(u64, u64), OldXattrs>,
    /// Names of the volumes of earlier states.
    names: HashMap<u64, String>,
    nodes: usize,
}

/// A volume in an earlier checkpoint.
struct OldVolume {
    oid: u64,
    omap_root: u64,
    hashed_names: bool,
    name: String,
}

/// Value of an extended attribute: embedded or as a separate data stream.
#[derive(Clone)]
enum Xattr {
    Embedded(Vec<u8>),
    Stream { oid: u64, size: u64 },
}

pub(crate) struct Apfs {
    dev: Arc<dyn BlockDevice>,
    bs: u64,
    blocks: u64,
    xid: u64,
    volumes: Vec<Volume>,
    omap_cache: Mutex<HashMap<(u64, u64), u64>>,
    /// Checked nodes of the object maps by block address (at most [`MAX_OMAP_NODE_CACHE`]):
    /// every lookup runs from the root; without a cache the same nodes would be read and
    /// checked again for every node of the file system tree.
    omap_nodes: Mutex<HashMap<u64, Arc<Node>>>,
    /// Index nodes of the file system trees by block address (at most [`MAX_FS_NODE_CACHE`]).
    fs_nodes: Mutex<HashMap<u64, Arc<Node>>>,
    index: Index<Loc>,
    /// Newest container superblock (for the space manager).
    nx: Vec<u8>,
    /// Content of the deleted files ([`Loc::del`]).
    deleted: Vec<Deleted>,
    free: OnceLock<Option<FreeSpace>>,
    /// Subtrees that were skipped because of a damaged node (node address, reason).
    damaged: Mutex<Vec<String>>,
}

/// A parsed B-tree node.
struct Node {
    data: Vec<u8>,
    flags: u16,
    level: u16,
    nkeys: usize,
    toc: usize,
    keys: usize,
    vals_end: usize,
}

impl Node {
    fn leaf(&self) -> bool {
        self.flags & BTNODE_LEAF != 0
    }

    /// Key and value of the i-th entry; `fixed` = (key size, value size).
    fn entry(&self, i: usize, fixed: (usize, usize)) -> Option<(&[u8], &[u8])> {
        let (k_off, k_len, v_off, v_len) = if self.flags & BTNODE_FIXED_KV_SIZE != 0 {
            let t = self.toc + i * 4;
            let vl = if self.leaf() { fixed.1 } else { 8 };
            (
                le16(&self.data, t) as usize,
                fixed.0,
                le16(&self.data, t + 2) as usize,
                vl,
            )
        } else {
            let t = self.toc + i * 8;
            (
                le16(&self.data, t) as usize,
                le16(&self.data, t + 2) as usize,
                le16(&self.data, t + 4) as usize,
                le16(&self.data, t + 6) as usize,
            )
        };
        let key = self
            .data
            .get(self.keys + k_off..self.keys + k_off + k_len)?;
        if v_off == 0xFFFF {
            return Some((key, &[]));
        }
        let vstart = self.vals_end.checked_sub(v_off)?;
        let val = self.data.get(vstart..vstart + v_len)?;
        Some((key, val))
    }
}

impl Apfs {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<Apfs> {
        let b0 = read_vec(dev.as_ref(), 0, 4096.min(dev.size() as usize), FMT)?;
        if !detect(&b0) {
            return Err(ImageError::corrupt(FMT, "no container superblock"));
        }
        let bs = le32(&b0, 36) as u64;
        if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, "invalid block size"));
        }
        let blocks = le64(&b0, 40).min(dev.size() / bs);
        let mut fs = Apfs {
            dev,
            bs,
            blocks,
            xid: 0,
            volumes: Vec::new(),
            omap_cache: Mutex::new(HashMap::new()),
            omap_nodes: Mutex::new(HashMap::new()),
            fs_nodes: Mutex::new(HashMap::new()),
            index: Index::new(Vec::new()),
            nx: Vec::new(),
            deleted: Vec::new(),
            free: OnceLock::new(),
            damaged: Mutex::new(Vec::new()),
        };
        let b0 = fs.block(0)?;
        // newest valid superblock in the checkpoint descriptor area, otherwise block 0
        let mut nx = if checksum_ok(&b0) {
            Some(b0.clone())
        } else {
            None
        };
        // all valid superblocks of the descriptor area (earlier states, ADR 0028)
        let mut all_nx: Vec<Vec<u8>> = Vec::new();
        let desc_blocks = le32(&b0, 104);
        let desc_base = le64(&b0, 112);
        if desc_blocks & 0x8000_0000 == 0 {
            for i in 0..(desc_blocks as u64).min(1 << 16) {
                let Ok(b) = fs.block(desc_base.saturating_add(i)) else {
                    continue;
                };
                if le32(&b, 24) & 0xFFFF == OBJECT_TYPE_NX_SUPERBLOCK
                    && le32(&b, 32) == NX_MAGIC
                    && checksum_ok(&b)
                {
                    if nx.as_ref().is_none_or(|n| le64(&b, 16) > le64(n, 16)) {
                        nx = Some(b.clone());
                    }
                    all_nx.push(b);
                }
            }
        }
        let nx = nx.ok_or_else(|| ImageError::corrupt(FMT, "no valid container superblock"))?;
        // Newest checkpoint first; if it is damaged (object map, all volumes), the next older one.
        let mut candidates = vec![nx.clone()];
        let mut older: Vec<Vec<u8>> = all_nx
            .iter()
            .filter(|b| le64(b, 16) < le64(&nx, 16))
            .cloned()
            .collect();
        older.sort_by_key(|b| std::cmp::Reverse(le64(b, 16)));
        older.dedup_by_key(|b| le64(b, 16));
        candidates.extend(older.into_iter().take(8));
        let mut last_err = None;
        let mut chosen = None;
        for cand in candidates {
            match fs.mount_volumes(&cand) {
                Ok(v) if !v.is_empty() => {
                    chosen = Some((cand, v));
                    break;
                }
                Ok(_) => last_err = Some(ImageError::corrupt(FMT, "no volumes")),
                Err(e @ ImageError::Encrypted(_)) => return Err(e),
                Err(e) => {
                    fs.note_damage(le64(&cand, 16), &format!("Checkpoint: {e}"));
                    last_err = Some(e);
                }
            }
        }
        let Some((nx, vols)) = chosen else {
            return Err(last_err.unwrap_or_else(|| ImageError::corrupt(FMT, "no volumes")));
        };
        fs.xid = le64(&nx, 16);
        fs.volumes = vols;
        let mut items = Vec::new();
        let mut live = Vec::new();
        for v in 0..fs.volumes.len() {
            match fs.walk_volume(v, &mut items) {
                Ok(l) => live.push(l),
                Err(e) => {
                    // An unreadable volume only costs its own files.
                    let name = fs.volumes[v].prefix.clone();
                    fs.note_damage(fs.volumes[v].oid, &format!("Volume {name}: {e}"));
                    live.push(Live {
                        ids: HashSet::new(),
                        dirs: HashMap::new(),
                    });
                }
            }
        }
        // Earlier states: best effort, errors there never prevent opening.
        fs.nx = nx;
        all_nx.retain(|b| le64(b, 16) < fs.xid);
        all_nx.sort_by_key(|b| std::cmp::Reverse(le64(b, 16)));
        all_nx.dedup_by_key(|b| le64(b, 16));
        fs.deleted = fs.recover(&all_nx, &live, &mut items);
        fs.index = Index::new(items);
        Ok(fs)
    }

    fn block(&self, n: u64) -> Result<Vec<u8>> {
        if n >= self.blocks {
            return Err(ImageError::corrupt(FMT, format!("block {n} out of range")));
        }
        read_vec(self.dev.as_ref(), n * self.bs, self.bs as usize, FMT)
    }

    /// Reads a physical object and checks checksum and type.
    fn object(&self, paddr: u64, ty: u32) -> Result<Vec<u8>> {
        let b = self.block(paddr)?;
        if !checksum_ok(&b) {
            return Err(ImageError::corrupt(
                FMT,
                format!("wrong checksum (block {paddr})"),
            ));
        }
        if le32(&b, 24) & 0xFFFF != ty {
            return Err(ImageError::corrupt(
                FMT,
                format!("unexpected object type in block {paddr}"),
            ));
        }
        Ok(b)
    }

    fn node(&self, paddr: u64) -> Result<Node> {
        let data = self.block(paddr)?;
        if !checksum_ok(&data) {
            return Err(ImageError::corrupt(
                FMT,
                format!("wrong checksum (node {paddr})"),
            ));
        }
        Self::parse_node(data)
    }

    /// Node of a file system or fext tree: like [`Apfs::node`], but sealed volumes store these
    /// nodes without an object header (`BTNODE_NOHEADER`, header all zero, no checksum).
    fn tree_node(&self, paddr: u64) -> Result<Node> {
        let data = self.block(paddr)?;
        if !checksum_ok(&data) && !is_noheader_node(&data) {
            return Err(ImageError::corrupt(
                FMT,
                format!("wrong checksum (node {paddr})"),
            ));
        }
        Self::parse_node(data)
    }

    /// Parses an (already checked) object block as a B-tree node.
    fn parse_node(data: Vec<u8>) -> Result<Node> {
        if data.len() < 96 {
            return Err(ImageError::corrupt(FMT, "B-tree node too short"));
        }
        let ty = le32(&data, 24) & 0xFFFF;
        if ty != OBJECT_TYPE_BTREE && ty != OBJECT_TYPE_BTREE_NODE && !is_noheader_node(&data) {
            return Err(ImageError::corrupt(FMT, "not a B-tree node"));
        }
        let flags = le16(&data, 32);
        let toc = 56 + le16(&data, 40) as usize;
        let keys = toc + le16(&data, 42) as usize;
        let vals_end = if flags & BTNODE_ROOT != 0 {
            data.len() - 40
        } else {
            data.len()
        };
        let nkeys = le32(&data, 36) as usize;
        let per = if flags & BTNODE_FIXED_KV_SIZE != 0 {
            4
        } else {
            8
        };
        if keys > vals_end || nkeys * per > le16(&data, 42) as usize {
            return Err(ImageError::corrupt(FMT, "B-tree node inconsistent"));
        }
        Ok(Node {
            level: le16(&data, 34),
            flags,
            nkeys,
            toc,
            keys,
            vals_end,
            data,
        })
    }

    /// Node of an object map, from the cache or read and checked like [`Apfs::node`].
    fn omap_node(&self, paddr: u64) -> Result<Arc<Node>> {
        if let Ok(c) = self.omap_nodes.lock()
            && let Some(n) = c.get(&paddr)
        {
            return Ok(n.clone());
        }
        let node = Arc::new(self.node(paddr)?);
        if let Ok(mut c) = self.omap_nodes.lock() {
            if c.len() >= MAX_OMAP_NODE_CACHE {
                c.clear();
            }
            c.insert(paddr, node.clone());
        }
        Ok(node)
    }

    /// Object map lookup: newest mapping of `oid` with xid ≤ checkpoint xid.
    fn omap_lookup(&self, root: u64, oid: u64) -> Result<u64> {
        if let Ok(c) = self.omap_cache.lock()
            && let Some(&p) = c.get(&(root, oid))
        {
            return Ok(p);
        }
        let mut node = self.omap_node(root)?;
        let mut level = node.level;
        for _ in 0..=MAX_TREE_DEPTH {
            // Only the index of the hit is remembered: a copy of the value per key would cost
            // dozens of allocations for every node of the file system tree.
            let mut found = None;
            for i in 0..node.nkeys {
                let Some((k, _)) = node.entry(i, (16, 16)) else {
                    break;
                };
                let (ko, kx) = (le64(k, 0), le64(k, 8));
                if (ko, kx) <= (oid, self.xid) {
                    found = (!node.leaf() || ko == oid).then_some(i);
                } else {
                    break;
                }
            }
            // (flags, address) of a leaf value, child address of an index value: read
            // straight from the node instead of copying the value.
            let (flags, paddr, child) = found
                .and_then(|i| node.entry(i, (16, 16)))
                .map(|(_, v)| (le32(v, 0), le64(v, 8), le64(v, 0)))
                .ok_or_else(|| {
                    ImageError::corrupt(FMT, format!("object {oid} not in the object map"))
                })?;
            if node.leaf() {
                if flags & OMAP_VAL_DELETED != 0 {
                    return Err(ImageError::corrupt(FMT, format!("object {oid} deleted")));
                }
                if let Ok(mut c) = self.omap_cache.lock()
                    && c.len() < 1 << 20
                {
                    c.insert((root, oid), paddr);
                }
                return Ok(paddr);
            }
            node = self.omap_node(child)?;
            if node.level >= level {
                return Err(ImageError::corrupt(FMT, "object map levels inconsistent"));
            }
            level = node.level;
        }
        Err(ImageError::corrupt(FMT, "object map too deep"))
    }

    /// Mount the volumes of a checkpoint. A volume whose superblock or object map
    /// is damaged is skipped (and reported); encrypted volumes abort.
    fn mount_volumes(&mut self, nx: &[u8]) -> Result<Vec<Volume>> {
        self.xid = le64(nx, 16);
        if let Ok(mut c) = self.omap_cache.lock() {
            c.clear();
        }
        let omap = self.object(le64(nx, 160), OBJECT_TYPE_OMAP)?;
        let nx_omap_root = le64(&omap, 48);
        let max_fs = (le32(nx, 180) as usize).clamp(1, 100);
        let mut vols = Vec::new();
        for i in 0..max_fs {
            let oid = le64(nx, 184 + i * 8);
            if oid == 0 {
                continue;
            }
            let sb = match self
                .omap_lookup(nx_omap_root, oid)
                .and_then(|paddr| self.object(paddr, OBJECT_TYPE_FS))
            {
                Ok(sb) if le32(&sb, 32) == APSB_MAGIC => sb,
                Ok(_) => {
                    self.note_damage(oid, "volume superblock without APSB");
                    continue;
                }
                Err(e) => {
                    self.note_damage(oid, &format!("Volume superblock: {e}"));
                    continue;
                }
            };
            let raw_name = sub(&sb, 704, 256);
            let end = raw_name
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(raw_name.len());
            let name = String::from_utf8_lossy(&raw_name[..end]).into_owned();
            if le64(&sb, 264) & APFS_FS_UNENCRYPTED == 0 {
                return Err(ImageError::Encrypted(format!("APFS volume “{name}”")));
            }
            vols.push((i, name, sb));
        }
        let multi = vols.len() > 1;
        let mut used = HashSet::new();
        let mut out = Vec::new();
        for (i, name, sb) in vols {
            let mut prefix = String::new();
            if multi {
                prefix = if valid_name(&name) {
                    crate::versions::real_name(&name).unwrap_or(name)
                } else {
                    format!("volume{i}")
                };
                if !used.insert(prefix.clone()) {
                    prefix = format!("{prefix}-{i}");
                    used.insert(prefix.clone());
                }
            }
            let vomap = match self.object(le64(&sb, 128), OBJECT_TYPE_OMAP) {
                Ok(v) => v,
                Err(e) => {
                    self.note_damage(le64(&sb, 8), &format!("Volume {prefix}: object map: {e}"));
                    continue;
                }
            };
            let incompat = le64(&sb, 56);
            let sealed = incompat & INCOMPAT_SEALED_VOLUME != 0;
            out.push(Volume {
                oid: le64(&sb, 8),
                prefix,
                omap_root: le64(&vomap, 48),
                physical_tree: le32(&sb, 116) & OBJ_PHYSICAL != 0,
                root_tree: le64(&sb, 136),
                fext_tree: sealed.then(|| le64(&sb, 1032)),
                hashed_names: incompat & INCOMPAT_HASHED_NAMES != 0,
            });
        }
        Ok(out)
    }

    /// Records a skipped subtree (at most 100 messages).
    fn note_damage(&self, oid: u64, why: &str) {
        mapping_lost();
        if let Ok(mut d) = self.damaged.lock()
            && d.len() < 100
        {
            d.push(format!("Object {oid}: {why}"));
        }
    }

    fn fs_node(&self, vol: &Volume, oid: u64) -> Result<Arc<Node>> {
        let paddr = if vol.physical_tree {
            oid
        } else {
            self.omap_lookup(vol.omap_root, oid)?
        };
        self.cached_tree_node(paddr)
    }

    /// [`Apfs::tree_node`] with the index nodes kept in [`Apfs::fs_nodes`] (by block address).
    fn cached_tree_node(&self, paddr: u64) -> Result<Arc<Node>> {
        if let Ok(c) = self.fs_nodes.lock()
            && let Some(n) = c.get(&paddr)
        {
            return Ok(n.clone());
        }
        let node = Arc::new(self.tree_node(paddr)?);
        // Leaves are visited once per lookup and would only push index nodes out.
        if !node.leaf()
            && let Ok(mut c) = self.fs_nodes.lock()
        {
            if c.len() >= MAX_FS_NODE_CACHE {
                c.clear();
            }
            c.insert(paddr, node.clone());
        }
        Ok(node)
    }

    /// Visits all leaves of the file system tree whose range `filter` (obj_id, type)
    /// can contain (None = all).
    fn scan(&self, vol: &Volume, filter: Option<(u64, u8)>, f: &mut RecordFn) -> Result<()> {
        let root = self.fs_node(vol, vol.root_tree)?;
        let mut budget = self.blocks.min(50_000_000);
        self.scan_node(vol, root, filter, f, &mut budget)
    }

    fn scan_node(
        &self,
        vol: &Volume,
        node: Arc<Node>,
        filter: Option<(u64, u8)>,
        f: &mut RecordFn,
        budget: &mut u64,
    ) -> Result<()> {
        if *budget == 0 || node.level > MAX_TREE_DEPTH {
            return Err(ImageError::corrupt(
                FMT,
                "file system tree too large or too deep",
            ));
        }
        *budget -= 1;
        let kt = |k: &[u8]| {
            let v = le64(k, 0);
            (v & OBJ_ID_MASK, (v >> 60) as u8)
        };
        if node.leaf() {
            for i in 0..node.nkeys {
                let Some((k, v)) = node.entry(i, (0, 0)) else {
                    continue;
                };
                if filter.is_none_or(|t| kt(k) == t) {
                    f(k, v)?;
                }
            }
            return Ok(());
        }
        let mut children = Vec::new();
        for i in 0..node.nkeys {
            let Some((k, v)) = node.entry(i, (0, 0)) else {
                continue;
            };
            if let Some(t) = filter {
                if kt(k) > t {
                    break;
                }
                if let Some((nk, _)) = node.entry(i + 1, (0, 0)).filter(|_| i + 1 < node.nkeys)
                    && kt(nk) < t
                {
                    continue;
                }
            }
            children.push(vol.child_oid(node.flags, le64(v, 0)));
        }
        for c in children {
            // A damaged child node only costs its subtree, not the whole volume.
            let child = match self.fs_node(vol, c) {
                Ok(n) if n.level < node.level => n,
                Ok(_) => {
                    self.note_damage(c, "B-tree levels inconsistent");
                    continue;
                }
                Err(e) => {
                    self.note_damage(c, &e.to_string());
                    continue;
                }
            };
            self.scan_node(vol, child, filter, f, budget)?;
        }
        Ok(())
    }

    fn walk_volume(&self, v: usize, out: &mut Vec<(Entry, Loc)>) -> Result<Live> {
        let vol = &self.volumes[v];
        let mut inodes: HashMap<u64, InodeInfo> = HashMap::new();
        let mut dirs: HashMap<u64, Vec<(String, u64)>> = HashMap::new();
        // uncompressed size from embedded decmpfs attributes
        let mut decmp: HashMap<u64, u64> = HashMap::new();
        let mut count = 0usize;
        self.scan(vol, None, &mut |k, val| {
            let hdr = le64(k, 0);
            let id = hdr & OBJ_ID_MASK;
            match (hdr >> 60) as u8 {
                TYPE_INODE if val.len() >= 92 => {
                    let ns = |o: usize| (le64(val, o) as i64).div_euclid(1_000_000);
                    let size = xfield(&val[92..], INO_EXT_TYPE_DSTREAM).map_or(0, |d| le64(d, 0));
                    let info = InodeInfo {
                        private_id: le64(val, 8),
                        mode: le16(val, 80),
                        size,
                        times: [ns(16), ns(24), ns(32), ns(40)],
                        compressed: le32(val, 68) & decmpfs::UF_COMPRESSED != 0,
                    };
                    inodes.insert(id, info);
                }
                TYPE_DIR_REC if val.len() >= 18 => {
                    let name = drec_name(k, vol.hashed_names).and_then(path_name);
                    if let Some(name) = name {
                        dirs.entry(id).or_default().push((name, le64(val, 0)));
                    }
                }
                TYPE_XATTR => {
                    if let Some((name, Xattr::Embedded(d))) = xattr(k, val)
                        && name == decmpfs::XATTR_NAME
                        && let Some((_, size)) = decmpfs::header(&d)
                    {
                        decmp.insert(id, size);
                    }
                }
                _ => return Ok(()),
            }
            count += 1;
            check_count(count, FMT)
        })?;
        let mut seen = HashSet::new();
        let mut dir_paths: HashMap<u64, String> = HashMap::new();
        let mut stack = vec![(ROOT_DIR_INO, vol.prefix.clone(), 0usize)];
        while let Some((dir, path, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !seen.insert(dir) {
                continue;
            }
            dir_paths.insert(dir, path.clone());
            let Some(children) = dirs.get(&dir) else {
                continue;
            };
            for (name, child) in children {
                let Some(ino) = inodes.get(child) else {
                    continue;
                };
                let p = join(&path, name);
                match ino.mode & S_IFMT {
                    S_IFDIR => stack.push((*child, p, depth + 1)),
                    S_IFREG => {
                        let mut size = ino.size;
                        if ino.compressed {
                            size = match decmp.get(child) {
                                Some(&s) => s,
                                // decmpfs as a separate data stream (rare): load header
                                None => self
                                    .decmpfs_xattr(v, *child)
                                    .ok()
                                    .and_then(|d| decmpfs::header(&d))
                                    .map_or(size, |h| h.1),
                            };
                        }
                        let mut e = Entry::new(p, size);
                        set_times(&mut e, ino.times);
                        e.inode = Some(child.to_string());
                        let loc = Loc {
                            vol: v,
                            private_id: ino.private_id,
                            size: ino.size,
                            inode: *child,
                            compressed: ino.compressed,
                            del: None,
                        };
                        out.push((e, loc));
                        check_count(out.len(), FMT)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(Live {
            ids: inodes.into_keys().collect(),
            dirs: dir_paths,
        })
    }

    /// All extended attributes of an inode.
    fn xattrs(&self, v: usize, inode: u64) -> Result<Vec<(String, Xattr)>> {
        let vol = self
            .volumes
            .get(v)
            .ok_or_else(|| ImageError::corrupt(FMT, "volume missing"))?;
        let mut out = Vec::new();
        self.scan(vol, Some((inode, TYPE_XATTR)), &mut |k, val| {
            if out.len() < 4096 {
                out.extend(xattr(k, val));
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Content of an attribute (embedded or data stream) as a reader.
    fn xattr_reader(&self, v: usize, x: Xattr) -> Result<RunReader> {
        match x {
            Xattr::Embedded(d) => Ok(mem_reader(d)),
            Xattr::Stream { oid, size } => {
                let runs = self.extents(v, oid, size)?.finish(size);
                Ok(RunReader::new(self.dev.clone(), runs, size))
            }
        }
    }

    fn decmpfs_xattr(&self, v: usize, inode: u64) -> Result<Vec<u8>> {
        self.decmpfs_from(v, &self.xattrs(v, inode)?)
    }

    /// The decmpfs attribute's content from an inode's attributes ([`Apfs::xattrs`]).
    fn decmpfs_from(&self, v: usize, xattrs: &[(String, Xattr)]) -> Result<Vec<u8>> {
        let x = xattrs
            .iter()
            .find(|(n, _)| n == decmpfs::XATTR_NAME)
            .map(|(_, x)| x.clone());
        let x = x.ok_or_else(|| ImageError::corrupt(FMT, "decmpfs attribute missing"))?;
        let r = self.xattr_reader(v, x)?;
        if r.size() > 16 << 20 {
            return Err(ImageError::corrupt(FMT, "decmpfs attribute too large"));
        }
        let mut d = vec![0u8; r.size() as usize];
        r.read_exact_at(0, &mut d)?;
        Ok(d)
    }

    fn extents(&self, v: usize, private_id: u64, size: u64) -> Result<RunList> {
        let vol = self
            .volumes
            .get(v)
            .ok_or_else(|| ImageError::corrupt(FMT, "volume missing"))?;
        let mut rl = RunList::new();
        let bs = self.bs;
        let blocks = self.blocks;
        let mut push = |logical: u64, len_flags: u64, phys: u64| {
            let len = len_flags & 0x00FF_FFFF_FFFF_FFFF;
            if logical < size && len > 0 {
                let ok = phys.saturating_add(len.div_ceil(bs)) <= blocks;
                match phys {
                    0 => rl.push(logical, len, None), // hole
                    _ if ok => rl.push(logical, len, Some(phys * bs)),
                    _ => mapping_lost(),
                }
            }
        };
        if let Some(fext) = vol.fext_tree {
            self.scan_fext(fext, private_id, &mut push)?;
        } else {
            self.scan(vol, Some((private_id, TYPE_FILE_EXTENT)), &mut |k, val| {
                push(le64(k, 8), le64(val, 0), le64(val, 8));
                Ok(())
            })?;
        }
        Ok(rl)
    }

    /// fext tree of sealed volumes (physical, fixed keys/values of 16 bytes).
    fn scan_fext(&self, root: u64, id: u64, push: &mut dyn FnMut(u64, u64, u64)) -> Result<()> {
        let mut stack = vec![(root, u16::MAX)];
        let mut budget = self.blocks.min(50_000_000);
        while let Some((paddr, parent_level)) = stack.pop() {
            if budget == 0 {
                return Err(ImageError::corrupt(FMT, "fext tree too large"));
            }
            budget -= 1;
            // Index nodes from the cache: every file of a sealed volume looks up its
            // extents from the root.
            let node = match self.cached_tree_node(paddr) {
                Ok(n) if n.level < parent_level => n,
                Ok(_) => {
                    self.note_damage(paddr, "fext levels inconsistent");
                    continue;
                }
                Err(e) => {
                    self.note_damage(paddr, &e.to_string());
                    continue;
                }
            };
            for i in 0..node.nkeys {
                let Some((k, v)) = node.entry(i, (16, 16)) else {
                    continue;
                };
                let kid = le64(k, 0);
                if node.leaf() {
                    if kid == id {
                        push(le64(k, 8), le64(v, 0), le64(v, 8));
                    }
                } else {
                    let next = node
                        .entry(i + 1, (16, 16))
                        .filter(|_| i + 1 < node.nkeys)
                        .map(|(nk, _)| le64(nk, 0));
                    if kid <= id && next.is_none_or(|n| n >= id) {
                        stack.push((le64(v, 0), node.level));
                    }
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- earlier states (ADR 0028)

impl Apfs {
    /// Reads an object block of an earlier state: checksum, type, subtype, object ID and
    /// transaction (`xid` exactly or at most `max_xid`) must match – otherwise the block
    /// has been overwritten in the meantime.
    fn old_object(
        &self,
        paddr: u64,
        types: &[u32],
        subtype: Option<u32>,
        oid: u64,
        xid: Option<u64>,
        max_xid: u64,
    ) -> Option<Vec<u8>> {
        let b = self.block(paddr).ok()?;
        let x = le64(&b, 16);
        let ok = checksum_ok(&b)
            && types.contains(&(le32(&b, 24) & 0xFFFF))
            && subtype.is_none_or(|s| le32(&b, 28) == s)
            && le64(&b, 8) == oid
            && x <= max_xid
            && xid.is_none_or(|k| k == x);
        ok.then_some(b)
    }

    /// Visits the leaf entries `(oid, xid, flags, paddr)` of an object map (physical tree).
    /// Nodes already visited are skipped: they belong unchanged to a newer
    /// state. `false` if the budget is exhausted.
    fn omap_entries(
        &self,
        root: u64,
        max_xid: u64,
        visited: &mut HashSet<u64>,
        budget: &mut usize,
        f: &mut dyn FnMut(u64, u64, u32, u64),
    ) -> bool {
        let mut stack = vec![(root, u16::MAX)];
        while let Some((paddr, parent_level)) = stack.pop() {
            if !visited.insert(paddr) {
                continue;
            }
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let types = [OBJECT_TYPE_BTREE, OBJECT_TYPE_BTREE_NODE];
            let Some(node) = self
                .old_object(paddr, &types, Some(OBJECT_TYPE_OMAP), paddr, None, max_xid)
                .and_then(|b| Self::parse_node(b).ok())
            else {
                continue;
            };
            if node.level >= parent_level {
                continue;
            }
            for i in 0..node.nkeys {
                let Some((k, v)) = node.entry(i, (16, 16)) else {
                    break;
                };
                if node.leaf() {
                    if v.len() >= 16 {
                        f(le64(k, 0), le64(k, 8), le32(v, 0), le64(v, 8));
                    }
                } else if v.len() >= 8 {
                    stack.push((le64(v, 0), node.level));
                }
            }
        }
        true
    }

    /// Volumes of an earlier container superblock (unencrypted, not sealed, with a
    /// virtual file system tree).
    fn old_volumes(&self, nx: &[u8]) -> Vec<OldVolume> {
        let sx = le64(nx, 16);
        let mut out = Vec::new();
        let omap_paddr = le64(nx, 160);
        let Some(omap) =
            self.old_object(omap_paddr, &[OBJECT_TYPE_OMAP], None, omap_paddr, None, sx)
        else {
            return out;
        };
        // The container object map is small: collect all entries.
        let mut map: HashMap<u64, (u64, u64)> = HashMap::new();
        let (mut visited, mut budget) = (HashSet::new(), 4096usize);
        self.omap_entries(
            le64(&omap, 48),
            sx,
            &mut visited,
            &mut budget,
            &mut |oid, xid, flags, paddr| {
                if flags & OMAP_VAL_DELETED == 0 && xid <= sx {
                    let e = map.entry(oid).or_insert((xid, paddr));
                    if xid >= e.0 {
                        *e = (xid, paddr);
                    }
                }
            },
        );
        let max_fs = (le32(nx, 180) as usize).clamp(1, 100);
        for i in 0..max_fs {
            let oid = le64(nx, 184 + i * 8);
            let Some(&(xid, paddr)) = map.get(&oid).filter(|_| oid != 0) else {
                continue;
            };
            let Some(sb) = self.old_object(paddr, &[OBJECT_TYPE_FS], None, oid, Some(xid), sx)
            else {
                continue;
            };
            let incompat = le64(&sb, 56);
            if le32(&sb, 32) != APSB_MAGIC
                || le64(&sb, 264) & APFS_FS_UNENCRYPTED == 0
                || incompat & INCOMPAT_SEALED_VOLUME != 0
                || le32(&sb, 116) & OBJ_PHYSICAL != 0
            {
                continue;
            }
            let vomap_paddr = le64(&sb, 128);
            let Some(vomap) = self.old_object(
                vomap_paddr,
                &[OBJECT_TYPE_OMAP],
                None,
                vomap_paddr,
                None,
                sx,
            ) else {
                continue;
            };
            let raw = sub(&sb, 704, 256);
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            out.push(OldVolume {
                oid,
                omap_root: le64(&vomap, 48),
                hashed_names: incompat & INCOMPAT_HASHED_NAMES != 0,
                name: String::from_utf8_lossy(&raw[..end]).into_owned(),
            });
        }
        out
    }

    /// Takes over the records of an earlier leaf of the file system tree.
    #[allow(clippy::too_many_arguments)]
    fn harvest(
        &self,
        h: &mut Harvest,
        vol: u64,
        hashed_names: bool,
        (oid, xid, paddr): (u64, u64, u64),
        state: u64,
        held: bool,
    ) {
        if h.nodes >= MAX_OLD_NODES {
            return;
        }
        h.nodes += 1;
        let types = [OBJECT_TYPE_BTREE, OBJECT_TYPE_BTREE_NODE];
        let Some(node) = self
            .old_object(
                paddr,
                &types,
                Some(OBJECT_TYPE_FSTREE),
                oid,
                Some(xid),
                state,
            )
            .and_then(|b| Self::parse_node(b).ok())
        else {
            return;
        };
        if !node.leaf() {
            return;
        }
        for i in 0..node.nkeys {
            let Some((k, val)) = node.entry(i, (0, 0)) else {
                continue;
            };
            let hdr = le64(k, 0);
            let id = hdr & OBJ_ID_MASK;
            match (hdr >> 60) as u8 {
                TYPE_INODE if val.len() >= 92 && !h.inodes.contains_key(&(vol, id)) => {
                    let ns = |o: usize| (le64(val, o) as i64).div_euclid(1_000_000);
                    let x = &val[92..];
                    let name = xfield(x, INO_EXT_TYPE_NAME).and_then(|raw| {
                        let raw = raw.split(|&c| c == 0).next().unwrap_or(raw);
                        component(String::from_utf8_lossy(raw).into_owned())
                    });
                    let ino = OldInode {
                        state,
                        held,
                        parent: le64(val, 0),
                        private_id: le64(val, 8),
                        mode: le16(val, 80),
                        size: xfield(x, INO_EXT_TYPE_DSTREAM).map_or(0, |d| le64(d, 0)),
                        times: [ns(16), ns(24), ns(32), ns(40)],
                        name,
                        compressed: le32(val, 68) & decmpfs::UF_COMPRESSED != 0,
                        sparse: le64(val, 48) & INODE_IS_SPARSE != 0,
                    };
                    h.inodes.insert((vol, id), ino);
                }
                TYPE_FILE_EXTENT if k.len() >= 16 && val.len() >= 16 => {
                    let e = h
                        .extents
                        .entry((vol, id))
                        .or_insert_with(|| (state, Vec::new()));
                    // Extents of a file only from one state, otherwise versions get mixed.
                    if e.0 == state && e.1.len() < 1 << 20 {
                        let len = le64(val, 0) & 0x00FF_FFFF_FFFF_FFFF;
                        e.1.push((le64(k, 8), len, le64(val, 8)));
                    }
                }
                TYPE_DIR_REC if val.len() >= 18 => {
                    if let Some(name) = drec_name(k, hashed_names).and_then(component) {
                        h.drecs.entry((vol, le64(val, 0))).or_insert((id, name));
                    }
                }
                TYPE_XATTR => {
                    let Some((name, x)) = xattr(k, val) else {
                        continue;
                    };
                    let (is_cmp, is_rsrc) =
                        (name == decmpfs::XATTR_NAME, name == decmpfs::RSRC_NAME);
                    if (is_cmp || is_rsrc) && h.xattrs.len() < 1 << 22 {
                        let e = h.xattrs.entry((vol, id)).or_insert(OldXattrs {
                            state,
                            decmpfs: None,
                            rsrc: None,
                        });
                        // As with the extents: both attributes only from one state.
                        if e.state == state {
                            let slot = if is_cmp { &mut e.decmpfs } else { &mut e.rsrc };
                            slot.get_or_insert(x);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Searches for deleted files in earlier states and appends them to `items`; returns their
    /// content ([`Loc::del`]).
    fn recover(
        &self,
        older: &[Vec<u8>],
        live: &[Live],
        items: &mut Vec<(Entry, Loc)>,
    ) -> Vec<Deleted> {
        let mut h = Harvest::default();
        let mut visited = HashSet::new();
        let mut seen: HashSet<u64> = HashSet::new();
        let mut budget = MAX_OMAP_NODES;
        // 1. Current object maps: newest mapping per object counts, older ones are held by a snapshot.
        let mut held: Vec<(usize, (u64, u64, u64))> = Vec::new();
        for (vi, vol) in self.volumes.iter().enumerate() {
            if vol.physical_tree || vol.fext_tree.is_some() {
                continue;
            }
            let mut all: Vec<(u64, u64, u32, u64)> = Vec::new();
            let done = self.omap_entries(
                vol.omap_root,
                self.xid,
                &mut visited,
                &mut budget,
                &mut |o, x, fl, p| all.push((o, x, fl, p)),
            );
            if !done {
                return Vec::new();
            }
            all.sort_unstable();
            for (i, &(oid, xid, flags, paddr)) in all.iter().enumerate() {
                if flags & OMAP_VAL_DELETED != 0 {
                    continue;
                }
                if all.get(i + 1).is_none_or(|n| n.0 != oid) {
                    seen.insert(paddr);
                } else {
                    held.push((vi, (oid, xid, paddr)));
                }
            }
        }
        held.sort_by_key(|e| std::cmp::Reverse(e.1.1));
        for (vi, e) in held {
            if seen.insert(e.2) {
                let v = &self.volumes[vi];
                self.harvest(&mut h, v.oid, v.hashed_names, e, e.1, true);
            }
        }
        // 2. Earlier checkpoints, newer ones first.
        'states: for nx in older {
            let sx = le64(nx, 16);
            for ov in self.old_volumes(nx) {
                let mut ents = Vec::new();
                let done = self.omap_entries(
                    ov.omap_root,
                    sx,
                    &mut visited,
                    &mut budget,
                    &mut |o, x, fl, p| {
                        if fl & OMAP_VAL_DELETED == 0 && x <= sx {
                            ents.push((o, x, p));
                        }
                    },
                );
                for e in ents {
                    if seen.insert(e.2) {
                        self.harvest(&mut h, ov.oid, ov.hashed_names, e, sx, false);
                    }
                }
                h.names.entry(ov.oid).or_insert(ov.name);
                if !done || h.nodes >= MAX_OLD_NODES {
                    break 'states;
                }
            }
        }
        self.emit_deleted(h, live, items)
    }

    /// Turns the collected inodes into entries under `[deleted]/xid-<n>/…`.
    fn emit_deleted(
        &self,
        h: Harvest,
        live: &[Live],
        items: &mut Vec<(Entry, Loc)>,
    ) -> Vec<Deleted> {
        let mut runs_out: Vec<Deleted> = Vec::new();
        if h.inodes.is_empty() {
            return runs_out;
        }
        let vol_index: HashMap<u64, usize> = self
            .volumes
            .iter()
            .enumerate()
            .map(|(i, v)| (v.oid, i))
            .collect();
        // Paths already used: 64-bit hash -> index of the first entry with it (into `items`, then
        // `added`), instead of a second copy of every path. A different path with the same hash
        // (a real collision) goes to the exact `collided` set.
        struct Taken {
            first: HashMap<u64, u32>,
            collided: HashSet<String>,
        }
        fn path_hash(p: &str) -> u64 {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            p.hash(&mut h);
            h.finish()
        }
        fn path_at<'a>(items: &'a [(Entry, Loc)], added: &'a [(Entry, Loc)], i: u32) -> &'a str {
            let i = i as usize;
            match items.get(i) {
                Some((e, _)) => &e.path,
                None => added
                    .get(i - items.len())
                    .map_or("", |(e, _)| e.path.as_str()),
            }
        }
        impl Taken {
            fn contains(&self, items: &[(Entry, Loc)], added: &[(Entry, Loc)], p: &str) -> bool {
                match self.first.get(&path_hash(p)) {
                    None => false,
                    Some(&i) => path_at(items, added, i) == p || self.collided.contains(p),
                }
            }
            /// Records `p` as the path of the entry at index `at` (`items`, then `added`); false
            /// if the path is taken.
            fn insert(
                &mut self,
                items: &[(Entry, Loc)],
                added: &[(Entry, Loc)],
                p: &str,
                at: usize,
            ) -> bool {
                if self.contains(items, added, p) {
                    return false;
                }
                let next = u32::try_from(at).unwrap_or(u32::MAX);
                match self.first.entry(path_hash(p)) {
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(next);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        self.collided.insert(p.to_string());
                    }
                }
                true
            }
        }
        let mut taken = Taken {
            first: HashMap::with_capacity(items.len()),
            collided: HashSet::new(),
        };
        let mut added: Vec<(Entry, Loc)> = Vec::new();
        for (i, (e, _)) in items.iter().enumerate() {
            taken.insert(items, &added, &e.path, i);
        }
        for (&(vol, ino), old) in &h.inodes {
            if old.mode & S_IFMT != S_IFREG {
                continue;
            }
            let vi = vol_index.get(&vol).copied();
            let lv = vi.and_then(|i| live.get(i));
            let alive = lv.is_some_and(|l| l.ids.contains(&ino));
            let prefix = match vi {
                Some(i) => self.volumes[i].prefix.clone(),
                None => {
                    let n = h.names.get(&vol).map_or("", String::as_str);
                    if valid_name(n) {
                        n.to_string()
                    } else {
                        format!("volume-{vol}")
                    }
                }
            };
            let (path, resolved) = old_path(&h, lv, &prefix, vol, ino);
            // Inode still exists: only an earlier, fully resolved path counts (renamed
            // or moved); otherwise the file is unchanged in its place.
            if alive && (!resolved || taken.contains(items, &added, &path)) {
                continue;
            }
            let state = format!("xid-{}", old.state);
            let mut runs = Deleted::Runs(Vec::new());
            let mut size = 0;
            if alive {
                // only the earlier name
            } else if old.compressed {
                if let Some((packed, unpacked)) = self.old_decmpfs(&h, vol, ino, old) {
                    runs = packed;
                    size = unpacked;
                }
            } else if old.size > 0
                && let Some(r) = self.old_runs(&h, vol, old.private_id, old.size, old)
            {
                runs = Deleted::Runs(r);
                size = old.size;
            }
            let mut e = Entry::deleted(&state, &path, size);
            let at = items.len() + added.len();
            if !taken.insert(items, &added, &e.path, at) {
                // Same path more than once: the inode goes into the state, the path stays.
                e = Entry::deleted_in(&state, Some(&ino.to_string()), &path, size);
                if !taken.insert(items, &added, &e.path, at) {
                    continue;
                }
            }
            // Deleted, but its extents are gone: keep the size the inode named (content
            // overwritten). An earlier name of a living file stays without size (name only).
            if !alive && size == 0 && old.size > 0 {
                e.recorded_size = Some(old.size);
            }
            set_times(&mut e, old.times);
            e.inode = Some(ino.to_string());
            let loc = Loc {
                vol: vi.unwrap_or(0),
                private_id: old.private_id,
                size,
                inode: ino,
                compressed: false,
                del: u32::try_from(runs_out.len()).ok(),
            };
            if loc.del.is_none() || check_count(items.len() + added.len(), FMT).is_err() {
                break;
            }
            runs_out.push(runs);
            added.push((e, loc));
        }
        items.extend(added);
        runs_out
    }

    /// decmpfs attribute and – depending on type – resource fork of a deleted compressed
    /// file from the earlier state, plus the decompressed size. Data streams of the attributes
    /// are subject to the same check as file extents. What the reader can decompress must be
    /// openable; unsupported types appear with their size, as with allocated
    /// files.
    fn old_decmpfs(
        &self,
        h: &Harvest,
        vol: u64,
        ino: u64,
        old: &OldInode,
    ) -> Option<(Deleted, u64)> {
        /// None of the compressions gets more than this out of one byte.
        const MAX_RATIO: u64 = 1100;
        let x = h.xattrs.get(&(vol, ino))?;
        let attr = match x.decmpfs.as_ref()? {
            Xattr::Embedded(d) => d.clone(),
            Xattr::Stream { oid, size } => {
                if *size > 16 << 20 {
                    return None;
                }
                let runs = self.old_runs(h, vol, *oid, *size, old)?;
                let mut d = vec![0u8; *size as usize];
                RunReader::new(self.dev.clone(), runs, *size)
                    .read_exact_at(0, &mut d)
                    .ok()?;
                d
            }
        };
        let (_, size) = decmpfs::header(&attr)?;
        let mut packed = attr.len() as u64;
        let rsrc = if decmpfs::needs_rsrc(&attr) {
            Some(match x.rsrc.as_ref()? {
                Xattr::Embedded(d) => {
                    packed = d.len() as u64;
                    OldFork::Mem(d.clone())
                }
                Xattr::Stream { oid, size } => {
                    packed = *size;
                    OldFork::Runs(self.old_runs(h, vol, *oid, *size, old)?, *size)
                }
            })
        } else {
            None
        };
        if size > packed.saturating_mul(MAX_RATIO) {
            return None;
        }
        let del = Deleted::Packed { attr, rsrc };
        match self.open_deleted(&del, size) {
            Ok(_) | Err(ImageError::Unsupported(_)) => Some((del, size)),
            Err(_) => None,
        }
    }

    /// Opens the content of a deleted file.
    fn open_deleted(&self, del: &Deleted, size: u64) -> Result<Box<dyn ReadSeek + '_>> {
        match del {
            Deleted::Runs(runs) => Ok(Box::new(RunReader::new(
                self.dev.clone(),
                runs.clone(),
                size,
            ))),
            Deleted::Packed { attr, rsrc } => {
                let rsrc = rsrc.as_ref().map(|r| match r {
                    OldFork::Mem(d) => mem_reader(d.clone()),
                    OldFork::Runs(runs, size) => {
                        RunReader::new(self.dev.clone(), runs.clone(), *size)
                    }
                });
                decmpfs::open(attr, rsrc, FMT)
            }
        }
    }

    /// Runs of a data stream (file or attribute) of a deleted file, if its content is
    /// plausibly still there: extents cover the size (except for sparse files) and are
    /// free or held by a snapshot.
    fn old_runs(
        &self,
        h: &Harvest,
        vol: u64,
        stream: u64,
        size: u64,
        old: &OldInode,
    ) -> Option<Vec<Run>> {
        // Only the data stream of the file itself can have holes.
        let sparse = old.sparse && stream == old.private_id;
        let (_, ext) = h.extents.get(&(vol, stream))?;
        let bs = self.bs;
        let mut rl = RunList::new();
        let mut sorted = ext.clone();
        sorted.sort_unstable();
        for &(logical, len, phys) in &sorted {
            if logical >= size || len == 0 {
                continue;
            }
            if phys == 0 {
                rl.push(logical, len, None);
                continue;
            }
            let nblocks = len.div_ceil(bs);
            if phys.checked_add(nblocks).is_none_or(|e| e > self.blocks) {
                return None;
            }
            if !old.held
                && !self
                    .free_space()
                    .is_some_and(|f| f.contains(phys * bs, nblocks * bs))
            {
                return None;
            }
            rl.push(logical, len, Some(phys * bs));
        }
        let runs = rl.finish(size);
        let covered: u64 = runs.iter().map(|r| r.len).sum();
        let whole = covered >= size && runs.first().is_some_and(|r| r.logical == 0);
        (whole || (sparse && !runs.is_empty())).then_some(runs)
    }

    // ------------------------------------------------------------------ space manager

    /// Ephemeral objects of the current checkpoint: oid → (block, size in bytes).
    fn ephemeral_map(&self) -> HashMap<u64, (u64, u64)> {
        let nx = &self.nx;
        let mut map = HashMap::new();
        let desc_blocks = le32(nx, 104);
        if desc_blocks & 0x8000_0000 != 0 || desc_blocks == 0 {
            return map;
        }
        let (base, index, len) = (le64(nx, 112), le32(nx, 136), le32(nx, 140));
        for k in 0..len.min(desc_blocks) {
            let n = base.saturating_add(u64::from((index.wrapping_add(k)) % desc_blocks));
            let Ok(b) = self.object(n, OBJECT_TYPE_CHECKPOINT_MAP) else {
                continue;
            };
            let count = (le32(&b, 36) as usize).min((b.len().saturating_sub(40)) / 40);
            for i in 0..count {
                let e = 40 + i * 40;
                map.insert(
                    le64(&b, e + 24),
                    (le64(&b, e + 32), u64::from(le32(&b, e + 8))),
                );
            }
        }
        map
    }

    /// Reads an ephemeral object (can span several blocks) and checks it.
    fn ephemeral(
        &self,
        map: &HashMap<u64, (u64, u64)>,
        oid: u64,
        types: &[u32],
    ) -> Option<Vec<u8>> {
        let &(paddr, size) = map.get(&oid)?;
        let size = size.max(self.bs);
        if size as usize > MAX_EPHEMERAL || paddr.checked_add(size.div_ceil(self.bs))? > self.blocks
        {
            return None;
        }
        let b = read_vec(self.dev.as_ref(), paddr * self.bs, size as usize, FMT).ok()?;
        (checksum_ok(&b) && le64(&b, 8) == oid && types.contains(&(le32(&b, 24) & 0xFFFF)))
            .then_some(b)
    }

    fn free_space(&self) -> Option<&FreeSpace> {
        self.free.get_or_init(|| self.read_free_space()).as_ref()
    }

    /// Free ranges of the main device: chunk bitmaps (via CIB/CAB) plus free queue (blocks
    /// freed in the current state but still marked allocated in the bitmap).
    fn read_free_space(&self) -> Option<FreeSpace> {
        let bs = self.bs;
        let eph = self.ephemeral_map();
        let sm = self.ephemeral(&eph, le64(&self.nx, 152), &[OBJECT_TYPE_SPACEMAN])?;
        let (cib_count, cab_count) = (le32(&sm, 64) as usize, le32(&sm, 68) as usize);
        let addr_off = le32(&sm, 80) as usize;
        check_count(cib_count, FMT).ok()?;
        let addr = |b: &[u8], off: usize, i: usize| {
            let o = off.checked_add(i.checked_mul(8)?)?;
            (o + 8 <= b.len()).then(|| le64(b, o))
        };
        let mut cibs = Vec::new();
        if cab_count == 0 {
            for i in 0..cib_count {
                cibs.push(addr(&sm, addr_off, i)?);
            }
        } else {
            for i in 0..cab_count.min(1 << 20) {
                let cab = self
                    .object(addr(&sm, addr_off, i)?, OBJECT_TYPE_SPACEMAN_CAB)
                    .ok()?;
                // An implausible count is cut to what the block holds.
                let n = (le32(&cab, 36) as usize).min(cab.len().saturating_sub(40) / 8);
                for k in 0..n {
                    cibs.push(addr(&cab, 40, k)?);
                    check_count(cibs.len(), FMT).ok()?;
                }
            }
        }
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut push = |start: u64, count: u64| {
            if count > 0 && start.checked_add(count).is_some_and(|e| e <= self.blocks) {
                match ranges.last_mut() {
                    Some((o, l)) if *o + *l == start * bs => *l += count * bs,
                    _ => ranges.push((start * bs, count * bs)),
                }
            }
        };
        for cib_addr in cibs {
            let cib = self.object(cib_addr, OBJECT_TYPE_SPACEMAN_CIB).ok()?;
            let n = (le32(&cib, 36) as usize).min(cib.len().saturating_sub(40) / 32);
            for i in 0..n {
                let e = 40 + i * 32;
                let first = le64(&cib, e + 8);
                let count = u64::from(le32(&cib, e + 16)).min(bs * 8);
                let (free, bitmap) = (le32(&cib, e + 20), le64(&cib, e + 24));
                if bitmap == 0 {
                    push(first, count); // without a bitmap: nothing allocated
                    continue;
                }
                if free == 0 {
                    continue;
                }
                let bm = self.block(bitmap).ok()?;
                let mut run: Option<u64> = None;
                let mut i = 0u64;
                while i < count {
                    // whole words at once
                    if i.is_multiple_of(64) && i + 64 <= count {
                        let w = le64(&bm, (i / 8) as usize);
                        if w == u64::MAX || w == 0 {
                            match (w == 0, run) {
                                (true, None) => run = Some(i),
                                (false, Some(s)) => {
                                    push(first.saturating_add(s), i - s);
                                    run = None;
                                }
                                _ => {}
                            }
                            i += 64;
                            continue;
                        }
                    }
                    let used = bm
                        .get((i / 8) as usize)
                        .is_none_or(|b| b >> (i % 8) & 1 != 0);
                    match (used, run) {
                        (false, None) => run = Some(i),
                        (true, Some(s)) => {
                            push(first.saturating_add(s), i - s);
                            run = None;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if let Some(s) = run {
                    push(first.saturating_add(s), count - s);
                }
            }
        }
        // Free queue of the main device (sm_fq[1]): ephemeral B-tree, key (xid, block),
        // value = number of blocks (if missing: 1).
        let fq_root = le64(&sm, 248);
        if fq_root != 0 {
            let types = [OBJECT_TYPE_BTREE, OBJECT_TYPE_BTREE_NODE];
            let mut stack = vec![(fq_root, u16::MAX)];
            let mut budget = 1usize << 16;
            while let Some((oid, parent_level)) = stack.pop() {
                if budget == 0 {
                    break;
                }
                budget -= 1;
                let Some(node) = self
                    .ephemeral(&eph, oid, &types)
                    .and_then(|b| Self::parse_node(b).ok())
                else {
                    continue;
                };
                if node.level >= parent_level {
                    continue;
                }
                for i in 0..node.nkeys {
                    let Some((k, v)) = node.entry(i, (16, 8)) else {
                        break;
                    };
                    if !node.leaf() {
                        stack.push((le64(v, 0), node.level));
                    } else if k.len() >= 16 {
                        let count = if v.len() >= 8 { le64(v, 0) } else { 1 };
                        let start = le64(k, 8);
                        if start.checked_add(count).is_some_and(|e| e <= self.blocks) {
                            ranges.push((start * bs, count * bs));
                        }
                    }
                }
            }
        }
        let block = u32::try_from(bs).ok()?;
        Some(FreeSpace::new(block, ranges, self.dev.size()))
    }
}

/// Earlier path of an inode: name and parent ID from the inode (fallback: directory entry,
/// `inode-<n>`); ancestors from the current state, otherwise from earlier states, otherwise
/// `[orphan]/` (then the second result is `false`).
fn old_path(h: &Harvest, live: Option<&Live>, prefix: &str, vol: u64, ino: u64) -> (String, bool) {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = ino;
    let mut base: Option<String> = None;
    for depth in 0..MAX_DEPTH {
        let rec = h.inodes.get(&(vol, cur));
        let drec = h.drecs.get(&(vol, cur));
        let name = rec
            .and_then(|r| r.name.clone())
            .or_else(|| drec.map(|d| d.1.clone()));
        let parent = rec.map(|r| r.parent).or_else(|| drec.map(|d| d.0));
        if depth > 0 && name.is_none() {
            break; // ancestor unknown
        }
        parts.push(name.unwrap_or_else(|| format!("inode-{cur}")));
        let Some(parent) = parent else {
            break;
        };
        if let Some(p) = live.and_then(|l| l.dirs.get(&parent)) {
            base = Some(p.clone());
            break;
        }
        if parent == ROOT_DIR_INO {
            base = Some(prefix.to_string());
            break;
        }
        cur = parent;
    }
    parts.reverse();
    let rel = parts.join("/");
    match base {
        Some(b) => (join(&b, &rel), true),
        None => (join(prefix, &format!("[orphan]/{rel}")), false),
    }
}

/// Extended attribute from key (name) and value (flags, length, data).
fn xattr(k: &[u8], val: &[u8]) -> Option<(String, Xattr)> {
    let name_len = le16(k, 8) as usize;
    let raw = sub(k, 10, name_len);
    let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
    let name = String::from_utf8_lossy(raw).into_owned();
    let flags = le16(val, 0);
    let len = le16(val, 2) as usize;
    let data = sub(val, 4, len);
    if data.len() != len {
        return None;
    }
    if flags & XATTR_DATA_EMBEDDED != 0 {
        Some((name, Xattr::Embedded(data.to_vec())))
    } else if flags & XATTR_DATA_STREAM != 0 && len >= 20 {
        Some((
            name,
            Xattr::Stream {
                oid: le64(data, 0),
                size: le64(data, 8),
            },
        ))
    } else {
        None
    }
}

/// Searches for an extended field (xfield) in the blob of an inode value.
fn xfield(blob: &[u8], ty: u8) -> Option<&[u8]> {
    let n = le16(blob, 0) as usize;
    let mut data = 4 + n * 4;
    for i in 0..n {
        let h = 4 + i * 4;
        let size = le16(blob, h + 2) as usize;
        if blob.get(h).copied() == Some(ty) {
            let d = sub(blob, data, size);
            return (d.len() == size).then_some(d);
        }
        data += size.div_ceil(8) * 8;
    }
    None
}

/// Name from a directory key (hashed or plain, depending on key length), as stored.
fn drec_name(k: &[u8], hashed_default: bool) -> Option<String> {
    let hashed_len = (le32(k, 8) & 0x3FF) as usize;
    let plain_len = le16(k, 8) as usize;
    let raw = if k.len() == 12 + hashed_len && (hashed_default || k.len() != 10 + plain_len) {
        sub(k, 12, hashed_len)
    } else if k.len() == 10 + plain_len {
        sub(k, 10, plain_len)
    } else {
        return None;
    };
    let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
    Some(String::from_utf8_lossy(raw).into_owned())
}

impl FileSystem for Apfs {
    fn kind(&self) -> &'static str {
        "apfs"
    }

    fn warnings(&self) -> Vec<String> {
        let d = self.damaged.lock().map(|d| d.clone()).unwrap_or_default();
        if d.is_empty() {
            return Vec::new();
        }
        vec![format!(
            "APFS: {} damaged tree nodes skipped – files below them are missing ({})",
            d.len(),
            d.iter().take(5).cloned().collect::<Vec<_>>().join("; ")
        )]
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // A container carries several volumes: their names (path prefixes) as label, the
        // container UUID (nx_uuid, offset 0x48 in the container superblock) as UUID.
        let names: Vec<&str> = self
            .volumes
            .iter()
            .map(|v| v.prefix.as_str())
            .filter(|p| !p.is_empty())
            .collect();
        super::VolumeInfo {
            label: (!names.is_empty()).then(|| names.join(", ")),
            serial: None,
            uuid: self.nx.get(0x48..0x58).and_then(super::uuid_text),
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = *self.index.get(path)?;
        if let Some(i) = loc.del {
            return match self.deleted.get(i as usize) {
                Some(d) => self.open_deleted(d, loc.size),
                None => Err(ImageError::NoSuchFile(path.to_string())),
            };
        }
        // The attributes are looked up once for the decmpfs header and the resource fork.
        // Without them the content is not known: the data stream of a compressed file is empty.
        let mut lost_attr = None;
        let attr = if loc.compressed {
            self.xattrs(loc.vol, loc.inode)
                .and_then(|x| self.decmpfs_from(loc.vol, &x).map(|d| (x, d)))
                .map_err(|e| lost_attr = Some(e))
                .ok()
        } else {
            None
        };
        if let Some((xattrs, d)) = attr {
            let rsrc = if decmpfs::needs_rsrc(&d) {
                let x = xattrs.into_iter().find(|(n, _)| n == decmpfs::RSRC_NAME);
                match x {
                    Some((_, x)) => Some(self.xattr_reader(loc.vol, x)?),
                    None => None,
                }
            } else {
                None
            };
            return decmpfs::open(&d, rsrc, FMT);
        }
        if let Some(e) = lost_attr.filter(|_| loc.size == 0) {
            return Err(e);
        }
        let before = mapping_losses();
        let runs = self
            .extents(loc.vol, loc.private_id, loc.size)?
            .finish(loc.size);
        // Holes may be missing in the extent list too; only after a loss are gaps suspicious.
        let lost = if mapping_losses() == before {
            Vec::new()
        } else {
            gaps(&runs, loc.size)
        };
        let r = RunReader::new(self.dev.clone(), runs, loc.size);
        Ok(with_lost(Box::new(r), "apfs", lost))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let loc = *self.index.get(path).ok()?;
        if let Some(i) = loc.del {
            return match self.deleted.get(i as usize)? {
                Deleted::Runs(r) => Some(allocated_bytes(r)),
                Deleted::Packed { .. } => None,
            };
        }
        if loc.compressed {
            return None; // data in the decmpfs attribute or resource fork
        }
        let runs = self
            .extents(loc.vol, loc.private_id, loc.size)
            .ok()?
            .finish(loc.size);
        Some(allocated_bytes(&runs))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        // Compressed files have no contiguous data area of their own.
        let Deleted::Runs(runs) = self.deleted.get(loc.del? as usize)? else {
            return None;
        };
        runs.first().filter(|r| r.logical == 0)?.phys
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        self.free_space().cloned()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Sealed volumes: file system tree nodes without object header are accepted (no
    /// checksum), child IDs of hashed index nodes count from the root's object ID.
    #[test]
    fn sealed_volume_tree_nodes() {
        let mut b = vec![0u8; 4096];
        b[32..34].copy_from_slice(&(BTNODE_ROOT | BTNODE_HASHED | BTNODE_NOHEADER).to_le_bytes());
        b[34..36].copy_from_slice(&3u16.to_le_bytes());
        assert!(is_noheader_node(&b));
        assert!(!checksum_ok(&b));
        let n = Apfs::parse_node(b.clone()).unwrap();
        assert_eq!(n.level, 3);
        // A header byte set: not a header-less node, and not a B-tree object either.
        b[0] = 1;
        assert!(!is_noheader_node(&b));
        assert!(Apfs::parse_node(b).is_err());
        let vol = Volume {
            oid: 1,
            prefix: String::new(),
            omap_root: 0,
            physical_tree: false,
            root_tree: 437_419,
            fext_tree: None,
            hashed_names: true,
        };
        assert_eq!(vol.child_oid(BTNODE_HASHED, 3108), 440_527);
        assert_eq!(vol.child_oid(0, 3108), 3108);
        let phys = Volume {
            physical_tree: true,
            ..vol
        };
        assert_eq!(phys.child_oid(BTNODE_HASHED, 3108), 3108);
    }

    /// The block-wise reduction yields the same as modulo after every word, even with all
    /// maximum values and across several 1024-word chunks.
    #[test]
    fn fletcher_matches_wordwise() {
        let naive = |data: &[u8]| {
            let m: u64 = 0xFFFF_FFFF;
            let (mut s1, mut s2) = (0u64, 0u64);
            for c in data.as_chunks::<4>().0 {
                s1 = (s1 + u32::from_le_bytes(*c) as u64) % m;
                s2 = (s2 + s1) % m;
            }
            let c1 = m - ((s1 + s2) % m);
            let c2 = m - ((s1 + c1) % m);
            (c2 << 32) | c1
        };
        let ones = vec![0xFFu8; 65536];
        assert_eq!(fletcher64(&ones), naive(&ones));
        let mixed: Vec<u8> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for len in [0, 4, 4088, 4096, 4100, 8184, 20_000] {
            assert_eq!(fletcher64(&mixed[..len]), naive(&mixed[..len]), "{len}");
        }
    }

    #[test]
    fn fletcher() {
        let mut obj = vec![0u8; 64];
        obj[8..16].copy_from_slice(&7u64.to_le_bytes());
        let c = fletcher64(&obj[8..]);
        obj[..8].copy_from_slice(&c.to_le_bytes());
        assert!(checksum_ok(&obj));
        obj[20] ^= 1;
        assert!(!checksum_ok(&obj));
    }

    #[test]
    fn xfields() {
        // two fields: type 4 (name, 5 bytes → padded to 8), type 8 (dstream, 40 bytes)
        let mut b = vec![2, 0, 48, 0, 4, 0, 5, 0, 8, 0, 40, 0];
        b.extend_from_slice(b"abcd\0\0\0\0");
        let mut ds = vec![0u8; 40];
        ds[..8].copy_from_slice(&1234u64.to_le_bytes());
        b.extend_from_slice(&ds);
        assert_eq!(xfield(&b, 8).map(|d| le64(d, 0)), Some(1234));
        assert_eq!(xfield(&b, 4), Some(&b"abcd\0"[..]));
        assert_eq!(xfield(&b, 9), None);
    }
}
