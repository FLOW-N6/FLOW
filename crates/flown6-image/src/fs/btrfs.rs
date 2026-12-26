//! btrfs (Linux), read-only, following the public format description (btrfs documentation
//! "On-disk Format", btrfs.readthedocs.io, and the former btrfs wiki); no code copied.
//!
//! - Superblock at 64 KiB, `sys_chunk_array` and chunk tree → mapping logical → physical.
//!   Profiles SINGLE, DUP, RAID1/1C3/1C4 (every local copy), RAID0/10/5/6 as far as all required
//!   stripes lie on this device. Several devices: `Unsupported`, unless every chunk is
//!   readable with this device alone.
//! - Root tree, FS trees of all subvolumes and snapshots. The walk starts at FS_TREE (5);
//!   directory entries that point to a ROOT_ITEM (and match a ROOT_REF) are
//!   entered. Unlinked subvolumes appear under `[subvol-<id>]/…`.
//!   Inode text `<subvol>:<ino>`, btime = otime.
//! - File extents: inline, regular, prealloc (zeros), holes; zlib, LZO (btrfs segments),
//!   zstd, each with `offset`/`num_bytes` into the unpacked data.
//! - Deleted files: the (at most four) `backup_roots` of the superblock point to older
//!   root trees. Their nodes only count if bytenr, fsid, level and generation (pointer
//!   generation, at most that of the backup) match – overwritten nodes drop out this way.
//!   Only nodes that do not occur in the current state are read (shared subtrees
//!   are identical). A regular file from them whose inode (same inode generation) or
//!   path is missing in the current state appears as `[deleted]/gen-<generation>/<path>` (only
//!   from the youngest state that contains it). Paths from the INODE_REFs of the old nodes and
//!   the current directory paths; otherwise `inode-<n>` or `inode-<directory>/<name>`.
//!   The content may have been overwritten in the meantime (extents are not checked).
//! - Unallocated space (`unallocated`, for carving): gaps of the extent tree in the chunks
//!   and device space outside all chunks. The block group tree (compat_ro, block group
//!   items in a tree of their own) changes nothing about that. With extent tree v2 (incompat, several
//!   global roots, the extent tree no longer records everything) the allocation instead comes
//!   from the free space tree (all roots with object ID 10): FREE_SPACE_EXTENT and
//!   FREE_SPACE_BITMAP per block group, checked against `extent_count` of the FREE_SPACE_INFO; without
//!   a valid free space tree or on an inconsistency `None`. Open log tree (fsync log
//!   after an unclean unmount): its nodes and the extents of its EXTENT_DATA items
//!   are not yet in the extent tree; they count – as when the driver replays them – as
//!   allocated. If the log tree is not completely readable, `None`.
//! - Not supported: files from the log tree (fsync log after an unclean unmount),
//!   encrypted extents, checksums (nodes are validated via their header).

mod file;
mod tree;

use super::util::{
    Index, MAX_DEPTH, check_count, escaped, gaps, join, le16, le32, le64, mapping_losses,
    path_name, sub, u8_at, valid_name, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use file::{FileReader, Kind, Piece};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use tree::{CHUNK_ITEM, Geo, Key, MAX_NODES, Tree};

const FMT: &str = "btrfs";
const SB_OFF: usize = 0x10000;
const MAGIC: &[u8; 8] = b"_BHRfS_M";

const INODE_ITEM: u8 = 1;
const INODE_REF: u8 = 12;
const DIR_ITEM: u8 = 84;
const DIR_INDEX: u8 = 96;
const EXTENT_DATA: u8 = 108;
const ROOT_ITEM: u8 = 132;
const ROOT_REF: u8 = 156;

const FS_TREE: u64 = 5;
const FIRST_FREE: u64 = 256;
const LAST_FREE: u64 = u64::MAX - 255;

const INCOMPAT_METADATA_UUID: u64 = 0x400;
const INCOMPAT_EXTENT_TREE_V2: u64 = 0x2000;
/// compat_ro: free space tree present and valid.
const COMPAT_RO_FST: u64 = 0x1 | 0x2;
const EXTENT_TREE: u64 = 2;
const FREE_SPACE_TREE: u64 = 10;
const FREE_SPACE_INFO: u8 = 198;
const FREE_SPACE_EXTENT: u8 = 199;
const FREE_SPACE_BITMAP: u8 = 200;
/// FREE_SPACE_INFO.flags: the block group is tracked via bitmaps.
const FREE_SPACE_USING_BITMAPS: u32 = 1;
const EXTENT_ITEM: u8 = 168;
const METADATA_ITEM: u8 = 169;
/// Maximum number of allocated extents collected for the free space.
const MAX_EXTENTS: usize = 64 << 20;
/// Reserved start of the device and location of the superblock copies (64 KiB each).
const RESERVED_HEAD: u64 = 1 << 20;
const SB_MIRRORS: [u64; 3] = [0x1_0000, 0x400_0000, 0x40_0000_0000];

const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

/// Maximum number of tree nodes read for older states (deleted files).
const OLD_NODE_BUDGET: u64 = 1 << 19;

/// Does `head` carry the superblock magic?
pub(crate) fn detect(head: &[u8]) -> bool {
    sub(head, SB_OFF + 0x40, 8) == MAGIC
}

/// Recognises btrfs by the superblock magic and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    if !detect(head) {
        return Ok(None);
    }
    Ok(Some(Box::new(Btrfs::open(dev.clone(), head)?)))
}

/// Where a file lies: tree (current or old) and inode.
struct Loc {
    tree: Tree,
    ino: u64,
    size: u64,
}

pub(crate) struct Btrfs {
    geo: Geo,
    sectorsize: usize,
    index: Index<Loc>,
    /// Current root tree (for the extent tree in `unallocated`).
    root_tree: Tree,
    /// Size of the device according to the superblock's `dev_item` (0 = unknown).
    dev_bytes: u64,
    /// Extent tree v2: allocation from the free space tree instead of the extent tree.
    extent_v2: bool,
    /// Free space tree present and valid according to the superblock.
    fst_valid: bool,
    /// Open log tree (root of the log roots), otherwise `None`.
    log_tree: Option<Tree>,
}

/// Entry from the root tree.
#[derive(Debug, Clone, Copy)]
struct RootInfo {
    tree: Tree,
    dirid: u64,
}

#[derive(Debug, Clone, Copy)]
struct Ino {
    generation: u64,
    mode: u32,
    size: u64,
    atime: i64,
    ctime: i64,
    mtime: i64,
    otime: i64,
    /// Nanoseconds of atime, ctime, mtime, otime (`btrfs_timespec.nsec`).
    nsec: [u32; 4],
}

struct DirEnt {
    name: String,
    ty: u8,
    target: u64,
}

/// Content of an FS tree, as far as needed for the paths.
#[derive(Default)]
struct Scan {
    inodes: HashMap<u64, Ino>,
    dirs: HashMap<u64, Vec<DirEnt>>,
    /// Inode → (parent directory, name) from the first INODE_REF (old states only).
    refs: HashMap<u64, (u64, String)>,
}

/// Current state against which older states are compared.
#[derive(Default)]
struct Current {
    /// All nodes of the current FS trees.
    nodes: HashSet<u64>,
    /// (subvolume, inode) → inode generation of the regular files.
    inodes: HashMap<(u64, u64), u64>,
    /// (subvolume, inode, hash of the path in the subvolume)
    paths: HashSet<(u64, u64, u64)>,
    /// (subvolume, directory inode) → path in the subvolume.
    dirs: HashMap<(u64, u64), String>,
    /// Subvolume → path prefix.
    prefixes: HashMap<u64, String>,
}

/// Result of a directory walk within a subvolume.
#[derive(Default)]
struct Listing {
    /// (relative path, inode)
    files: Vec<(String, u64)>,
    /// (relative path, directory inode)
    dirs: Vec<(String, u64)>,
    /// (relative path, directory inode, name, subvolume ID)
    links: Vec<(String, u64, String, u64)>,
}

struct Super {
    generation: u64,
    root: u64,
    chunk_root: u64,
    root_level: u8,
    chunk_level: u8,
    chunk_gen: u64,
    num_devices: u64,
    backups: Vec<Backup>,
}

#[derive(Debug, Clone, Copy)]
struct Backup {
    tree_root: Tree,
    fs_root: Tree,
}

fn ts(b: &[u8], o: usize) -> i64 {
    le64(b, o) as i64
}

fn hash_path(p: &str) -> u64 {
    let mut h = DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

/// Path of an inode in the old state (relative to the subvolume): names from the INODE_REFs of the
/// old tree, directories otherwise from the current state. `Err` with a substitute path
/// (`inode-<n>` or `inode-<directory>/<name>`) if a name is missing.
fn old_path(
    scan: &Scan,
    cur: &Current,
    subvol: u64,
    dirid: u64,
    ino: u64,
) -> std::result::Result<String, String> {
    let named = |n: u64| {
        scan.refs
            .get(&n)
            .filter(|(parent, name)| valid_name(name) && *parent != n)
    };
    let Some(&(mut dir, ref name)) = named(ino) else {
        return Err(format!("inode-{ino}"));
    };
    let mut parts = vec![name.as_str()];
    let build = |base: &str, parts: &[&str]| {
        parts
            .iter()
            .rev()
            .fold(base.to_string(), |acc, p| join(&acc, p))
    };
    for _ in 0..MAX_DEPTH {
        if dir == dirid {
            return Ok(build("", &parts));
        }
        if let Some((parent, n)) = named(dir) {
            parts.push(n);
            dir = *parent;
            continue;
        }
        if let Some(p) = cur.dirs.get(&(subvol, dir)) {
            return Ok(build(p, &parts));
        }
        break;
    }
    Err(build(&format!("inode-{dir}"), &parts))
}

fn subvol_id(id: u64) -> bool {
    id == FS_TREE || (FIRST_FREE..=LAST_FREE).contains(&id)
}

impl Btrfs {
    fn open(dev: Arc<dyn BlockDevice>, head: &[u8]) -> Result<Btrfs> {
        let sb = sub(head, SB_OFF, 4096);
        if sb.len() < 4096 {
            return Err(ImageError::corrupt(FMT, "superblock truncated"));
        }
        let nodesize = le32(sb, 0x94) as usize;
        let sectorsize = le32(sb, 0x90) as usize;
        if !nodesize.is_power_of_two()
            || !(4096..=65536).contains(&nodesize)
            || !sectorsize.is_power_of_two()
            || !(512..=65536).contains(&sectorsize)
        {
            return Err(ImageError::corrupt(FMT, "invalid node or sector size"));
        }
        let incompat = le64(sb, 0xbc);
        let mut fsid = [0u8; 16];
        fsid.copy_from_slice(sub(
            sb,
            if incompat & INCOMPAT_METADATA_UUID != 0 {
                0x23b
            } else {
                0x20
            },
            16,
        ));
        let generation = le64(sb, 0x48);
        let backups = (0..4)
            .map(|i| {
                let b = sub(sb, 0xb2b + i * 168, 168);
                Backup {
                    tree_root: Tree {
                        bytenr: le64(b, 0),
                        level: u8_at(b, 152),
                        generation: le64(b, 8),
                        max_gen: le64(b, 8),
                    },
                    fs_root: Tree {
                        bytenr: le64(b, 48),
                        level: u8_at(b, 155),
                        generation: le64(b, 56),
                        max_gen: le64(b, 8).max(le64(b, 56)),
                    },
                }
            })
            .collect();
        let s = Super {
            generation,
            root: le64(sb, 0x50),
            chunk_root: le64(sb, 0x58),
            root_level: u8_at(sb, 0xc6),
            chunk_level: u8_at(sb, 0xc7),
            chunk_gen: le64(sb, 0xa4),
            num_devices: le64(sb, 0x88),
            backups,
        };
        let mut geo = Geo {
            dev,
            chunks: Vec::new(),
            nodesize,
            fsid,
            devid: le64(sb, 0xc9),
            single_dev: s.num_devices <= 1,
            skipped: Default::default(),
        };
        // Bootstrap: system chunks from the superblock.
        let arr_len = (le32(sb, 0xa0) as usize).min(2048);
        let arr = sub(sb, 0x32b, arr_len);
        let mut sys = Vec::new();
        let mut p = 0usize;
        while p + 17 + 48 <= arr.len() {
            let key = Key::at(arr, p);
            if key.ty != CHUNK_ITEM {
                return Err(ImageError::corrupt(FMT, "sys_chunk_array: unexpected key"));
            }
            let (c, len) = tree::parse_chunk(arr, p + 17, key.off)?;
            sys.push(c);
            p += 17 + len;
        }
        if sys.is_empty() {
            return Err(ImageError::corrupt(FMT, "sys_chunk_array empty"));
        }
        geo.set_chunks(sys.clone());
        let multi = || {
            ImageError::Unsupported(format!(
                "btrfs across {} devices: multi-device is not supported (ADR 0026); \
                 readable only if all data lies on this device",
                s.num_devices
            ))
        };
        if !geo.single_dev && !geo.chunks.iter().all(|c| geo.chunk_local(c)) {
            return Err(multi());
        }
        // Chunk tree.
        let mut chunks = sys;
        let mut budget = MAX_NODES;
        let chunk_tree = Tree {
            bytenr: s.chunk_root,
            level: s.chunk_level,
            generation: s.chunk_gen,
            max_gen: generation,
        };
        geo.walk(chunk_tree, Key::MIN, Key::MAX, &mut budget, &mut |k, d| {
            if k.ty == CHUNK_ITEM {
                let (c, _) = tree::parse_chunk(d, 0, k.off)?;
                chunks.push(c);
                check_count(chunks.len(), FMT)?;
            }
            Ok(())
        })?;
        geo.set_chunks(chunks);
        if !geo.single_dev && !geo.chunks.iter().all(|c| geo.chunk_local(c)) {
            return Err(multi());
        }
        let mut fs = Btrfs {
            geo,
            sectorsize,
            index: Index::new(Vec::new()),
            root_tree: Tree {
                bytenr: s.root,
                level: s.root_level,
                generation: 0,
                max_gen: s.generation,
            },
            dev_bytes: le64(sb, 0xd1),
            extent_v2: incompat & INCOMPAT_EXTENT_TREE_V2 != 0,
            fst_valid: le64(sb, 0xb4) & COMPAT_RO_FST == COMPAT_RO_FST,
            // Log nodes carry the generation of the running transaction.
            log_tree: (le64(sb, 0x60) != 0).then(|| Tree {
                bytenr: le64(sb, 0x60),
                level: u8_at(sb, 0xc8),
                generation: 0,
                max_gen: s.generation.saturating_add(1),
            }),
        };
        fs.index = Index::new(fs.collect(&s)?);
        Ok(fs)
    }

    /// Reads ROOT_ITEMs (subvolumes) and ROOT_REFs from a root tree.
    #[allow(clippy::type_complexity)]
    fn roots(
        &self,
        tree: Tree,
        budget: &mut u64,
    ) -> Result<(
        HashMap<u64, RootInfo>,
        HashMap<u64, Vec<(u64, u64, String)>>,
    )> {
        let mut roots: HashMap<u64, (u64, RootInfo)> = HashMap::new();
        let mut refs: HashMap<u64, Vec<(u64, u64, String)>> = HashMap::new();
        self.geo
            .walk(tree, Key::MIN, Key::MAX, budget, &mut |k, d| {
                if k.ty == ROOT_ITEM && subvol_id(k.obj) && d.len() >= 239 {
                    // Dropped subvolumes (refs = 0) no longer count.
                    if le32(d, 216) == 0 {
                        return Ok(());
                    }
                    let info = RootInfo {
                        tree: Tree {
                            bytenr: le64(d, 176),
                            level: u8_at(d, 238),
                            generation: le64(d, 160),
                            max_gen: tree.max_gen,
                        },
                        dirid: le64(d, 168),
                    };
                    let e = roots.entry(k.obj).or_insert((k.off, info));
                    if k.off >= e.0 {
                        *e = (k.off, info);
                    }
                    check_count(roots.len(), FMT)?;
                } else if k.ty == ROOT_REF && d.len() >= 18 {
                    let len = le16(d, 16) as usize;
                    let name = String::from_utf8_lossy(sub(d, 18, len)).into_owned();
                    refs.entry(k.off)
                        .or_default()
                        .push((k.obj, le64(d, 0), name));
                }
                Ok(())
            })?;
        Ok((roots.into_iter().map(|(k, (_, v))| (k, v)).collect(), refs))
    }

    /// Reads inodes and directory entries of an FS tree. `visit` filters nodes (see
    /// [`Geo::walk_filtered`]); with `refs` INODE_REFs are collected too.
    fn scan(
        &self,
        tree: Tree,
        budget: &mut u64,
        visit: &mut dyn FnMut(u64) -> bool,
        refs: bool,
    ) -> Result<Scan> {
        let mut s = Scan::default();
        let mut n = 0usize;
        self.geo
            .walk_filtered(tree, Key::MIN, Key::MAX, budget, visit, &mut |k, d| {
                match k.ty {
                    INODE_ITEM if d.len() >= 160 => {
                        s.inodes.insert(
                            k.obj,
                            Ino {
                                generation: le64(d, 0),
                                mode: le32(d, 52),
                                size: le64(d, 16),
                                atime: ts(d, 112),
                                ctime: ts(d, 124),
                                mtime: ts(d, 136),
                                otime: ts(d, 148),
                                nsec: [120, 132, 144, 156].map(|o| le32(d, o)),
                            },
                        );
                    }
                    INODE_REF if refs && d.len() >= 10 => {
                        // First name (index u64, name_len u16, name); parent directory = offset.
                        let len = le16(d, 8) as usize;
                        let name = sub(d, 10, len);
                        if name.len() == len {
                            s.refs.entry(k.obj).or_insert_with(|| {
                                (k.off, escaped(String::from_utf8_lossy(name).into_owned()))
                            });
                        }
                    }
                    DIR_ITEM | DIR_INDEX => {
                        let list = s.dirs.entry(k.obj).or_default();
                        let mut p = 0usize;
                        // DIR_ITEM may contain several entries (hash collisions).
                        while p + 30 <= d.len() {
                            let loc = Key::at(d, p);
                            let data_len = le16(d, p + 25) as usize;
                            let name_len = le16(d, p + 27) as usize;
                            let name = sub(d, p + 30, name_len);
                            if name.len() != name_len {
                                break;
                            }
                            list.push(DirEnt {
                                name: escaped(String::from_utf8_lossy(name).into_owned()),
                                ty: loc.ty,
                                target: loc.obj,
                            });
                            p += 30 + name_len + data_len;
                            if k.ty == DIR_INDEX {
                                break;
                            }
                        }
                    }
                    _ => return Ok(()),
                }
                n += 1;
                check_count(n, FMT)
            })?;
        Ok(s)
    }

    /// Walks the directories of a subvolume from `dirid` (without entering other
    /// subvolumes): regular files, directories and references to subvolumes.
    fn list(scan: &Scan, dirid: u64) -> Result<Listing> {
        let mut out = Listing::default();
        let mut seen = HashSet::from([dirid]);
        let mut stack = vec![(dirid, String::new(), 0usize)];
        while let Some((dir, path, depth)) = stack.pop() {
            let Some(ents) = scan.dirs.get(&dir) else {
                continue;
            };
            let mut names = HashSet::new();
            for e in ents {
                if !valid_name(&e.name) {
                    let _ = path_name(e.name.clone()); // counts it
                    continue;
                }
                // The same entry occurs as DIR_ITEM and as DIR_INDEX.
                if !names.insert(e.name.as_str()) {
                    continue;
                }
                let p = join(&path, &e.name);
                if e.ty == ROOT_ITEM {
                    out.links.push((p, dir, e.name.clone(), e.target));
                    continue;
                }
                if e.ty != INODE_ITEM {
                    continue;
                }
                let Some(ino) = scan.inodes.get(&e.target) else {
                    continue;
                };
                match ino.mode & S_IFMT {
                    S_IFREG => {
                        out.files.push((p, e.target));
                        check_count(out.files.len(), FMT)?;
                    }
                    S_IFDIR if depth < MAX_DEPTH && seen.insert(e.target) => {
                        out.dirs.push((p.clone(), e.target));
                        stack.push((e.target, p, depth + 1));
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    fn entry(ino: &Ino, path: &str, subvol: u64, num: u64, state: Option<&str>) -> Entry {
        let mut e = match state {
            Some(s) => Entry::deleted(s, path, ino.size),
            None => Entry::new(path, ino.size),
        };
        let [an, cn, mn, on] = ino.nsec;
        e.set_unix_ns(crate::T_M, Some(ino.mtime), mn);
        e.set_unix_ns(crate::T_C, Some(ino.ctime), cn);
        e.set_unix_ns(crate::T_A, Some(ino.atime), an);
        e.set_unix_ns(crate::T_B, (ino.otime != 0).then_some(ino.otime), on);
        e.inode = Some(format!("{subvol}:{num}"));
        e
    }

    fn collect(&self, s: &Super) -> Result<Vec<(Entry, Loc)>> {
        let mut budget = MAX_NODES;
        let root_tree = Tree {
            bytenr: s.root,
            level: s.root_level,
            generation: 0,
            max_gen: s.generation,
        };
        let (roots, refs) = self.roots(root_tree, &mut budget)?;
        if !roots.contains_key(&FS_TREE) {
            return Err(ImageError::corrupt(FMT, "FS_TREE missing in the root tree"));
        }
        let mut out = Vec::new();
        let mut cur = Current::default();
        let mut queue = vec![(FS_TREE, String::new())];
        let mut ids: Vec<u64> = roots.keys().copied().collect();
        ids.sort_unstable();
        let mut unlinked = ids.into_iter();
        while let Some((id, prefix)) = queue.pop().or_else(|| {
            unlinked
                .by_ref()
                .find(|id| !cur.prefixes.contains_key(id))
                .map(|id| (id, format!("[subvol-{id}]")))
        }) {
            if cur.prefixes.contains_key(&id) {
                continue;
            }
            let Some(info) = roots.get(&id) else {
                continue;
            };
            cur.prefixes.insert(id, prefix.clone());
            let nodes = &mut cur.nodes;
            let scan = self.scan(
                info.tree,
                &mut budget,
                &mut |b| {
                    nodes.insert(b);
                    true
                },
                false,
            )?;
            let listing = Self::list(&scan, info.dirid)?;
            for (rel, num) in listing.files {
                let Some(ino) = scan.inodes.get(&num) else {
                    continue;
                };
                cur.inodes.insert((id, num), ino.generation);
                cur.paths.insert((id, num, hash_path(&rel)));
                let path = join(&prefix, &rel);
                out.push((
                    Self::entry(ino, &path, id, num, None),
                    Loc {
                        tree: info.tree,
                        ino: num,
                        size: ino.size,
                    },
                ));
                check_count(out.len(), FMT)?;
            }
            for (rel, num) in listing.dirs {
                cur.dirs.insert((id, num), rel);
            }
            for (rel, dir, name, child) in listing.links {
                if cur.prefixes.contains_key(&child) || !roots.contains_key(&child) {
                    continue;
                }
                // Only the real parent reference (ROOT_REF) counts; snapshots contain copies
                // of the directory entries of nested subvolumes.
                let ok = refs.get(&child).is_none_or(|v| {
                    v.iter()
                        .any(|(p, d, n)| *p == id && *d == dir && *n == name)
                });
                if ok {
                    queue.push((child, join(&prefix, &rel)));
                }
            }
        }
        self.deleted(s, &roots, &cur, &mut out);
        Ok(out)
    }

    /// Files that only occur in older states (backup_roots). Only the nodes of old
    /// trees that no longer occur in the current state are read (shared subtrees
    /// are identical and contain nothing deleted). Paths come from the INODE_REFs
    /// of these nodes, supplemented by the current directory paths.
    fn deleted(
        &self,
        s: &Super,
        roots: &HashMap<u64, RootInfo>,
        cur: &Current,
        out: &mut Vec<(Entry, Loc)>,
    ) {
        let mut backups: Vec<Backup> = s
            .backups
            .iter()
            .copied()
            .filter(|b| b.tree_root.bytenr != 0 && b.tree_root.generation < s.generation)
            .collect();
        backups.sort_by_key(|b| std::cmp::Reverse(b.tree_root.generation));
        backups.dedup_by_key(|b| b.tree_root.generation);
        let mut budget = OLD_NODE_BUDGET;
        let mut reported: HashSet<(u64, u64, u64)> = HashSet::new();
        let mut done_trees: HashSet<u64> = roots.values().map(|r| r.tree.bytenr).collect();
        for b in backups {
            let generation = b.tree_root.generation;
            let old_roots: Vec<(u64, RootInfo)> = match self.roots(b.tree_root, &mut budget) {
                Ok((r, _)) => r.into_iter().collect(),
                // Root tree overwritten: at least FS_TREE from the backup.
                Err(_) if b.fs_root.bytenr != 0 => vec![(
                    FS_TREE,
                    RootInfo {
                        tree: b.fs_root,
                        dirid: FIRST_FREE,
                    },
                )],
                Err(_) => continue,
            };
            let state = format!("gen-{generation}");
            for (id, info) in old_roots {
                // Unchanged (or already checked) trees contain nothing deleted.
                if !done_trees.insert(info.tree.bytenr) {
                    continue;
                }
                let tree = Tree {
                    max_gen: generation,
                    ..info.tree
                };
                let Ok(scan) = self.scan(tree, &mut budget, &mut |b| !cur.nodes.contains(&b), true)
                else {
                    continue;
                };
                let prefix = cur
                    .prefixes
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| format!("[subvol-{id}]"));
                let mut nums: Vec<u64> = scan.inodes.keys().copied().collect();
                nums.sort_unstable();
                for num in nums {
                    let Some(ino) = scan.inodes.get(&num) else {
                        continue;
                    };
                    if ino.mode & S_IFMT != S_IFREG
                        || out.len() >= super::util::MAX_ENTRIES
                        || reported.contains(&(id, num, ino.generation))
                    {
                        continue;
                    }
                    let rel = old_path(&scan, cur, id, info.dirid, num);
                    let same_inode = cur.inodes.get(&(id, num)) == Some(&ino.generation);
                    let gone = match &rel {
                        Ok(p) => !same_inode || !cur.paths.contains(&(id, num, hash_path(p))),
                        Err(_) => !same_inode,
                    };
                    if !gone {
                        continue;
                    }
                    reported.insert((id, num, ino.generation));
                    let rel = rel.unwrap_or_else(|p| p);
                    out.push((
                        Self::entry(ino, &join(&prefix, &rel), id, num, Some(&state)),
                        Loc {
                            tree,
                            ino: num,
                            size: ino.size,
                        },
                    ));
                }
            }
        }
    }

    /// Roots from the root tree: all ROOT_ITEMs with object ID `obj` (the youngest per offset).
    fn tree_roots(&self, obj: u64, budget: &mut u64) -> Option<Vec<Tree>> {
        let key = |off| Key {
            obj,
            ty: ROOT_ITEM,
            off,
        };
        let mut out: Vec<(u64, Tree)> = Vec::new();
        self.geo
            .walk(
                self.root_tree,
                key(0),
                key(u64::MAX),
                budget,
                &mut |k, d| {
                    if k.obj == obj && k.ty == ROOT_ITEM && d.len() >= 239 {
                        out.push((
                            k.off,
                            Tree {
                                bytenr: le64(d, 176),
                                level: u8_at(d, 238),
                                generation: le64(d, 160),
                                max_gen: self.root_tree.max_gen,
                            },
                        ));
                        check_count(out.len(), FMT)?;
                    }
                    Ok(())
                },
            )
            .ok()?;
        Some(out.into_iter().map(|(_, t)| t).collect())
    }

    /// Allocated logical ranges according to the extent tree, ascending and merged.
    fn used_from_extent_tree(&self, budget: &mut u64) -> Option<Vec<(u64, u64)>> {
        // ROOT_ITEM of the extent tree (youngest entry).
        let ext_root = self.tree_roots(EXTENT_TREE, budget)?.pop()?;
        let nodesize = self.geo.nodesize as u64;
        let mut used: Vec<(u64, u64)> = Vec::new();
        self.geo
            .walk(ext_root, Key::MIN, Key::MAX, budget, &mut |k, _| {
                let len = match k.ty {
                    EXTENT_ITEM => k.off,
                    METADATA_ITEM => nodesize,
                    _ => return Ok(()),
                };
                match used.last_mut() {
                    Some((o, l)) if o.saturating_add(*l) >= k.obj => {
                        *l = (*l).max(k.obj.saturating_add(len).saturating_sub(*o));
                    }
                    _ => {
                        if used.len() >= MAX_EXTENTS {
                            return Err(ImageError::corrupt(FMT, "too many extents"));
                        }
                        used.push((k.obj, len));
                    }
                }
                Ok(())
            })
            .ok()?;
        Some(used)
    }

    /// Allocated logical ranges as the counterpart of the free space tree (extent tree v2): per
    /// chunk with a matching FREE_SPACE_INFO everything not reported free; chunks without
    /// information entirely. `None` if the tree is missing, not readable, a free range
    /// lies outside its block group, or the number of free ranges does not match
    /// `extent_count` (the same check as in the driver).
    fn used_from_free_space_tree(&self, budget: &mut u64) -> Option<Vec<(u64, u64)>> {
        if !self.fst_valid {
            return None;
        }
        let roots = self.tree_roots(FREE_SPACE_TREE, budget)?;
        if roots.is_empty() {
            return None;
        }
        let sector = self.sectorsize as u64;
        // Block group: (start, length, expected number of free ranges, counted, via bitmaps).
        let mut groups: Vec<(u64, u64, u32, u32, bool)> = Vec::new();
        let mut free: Vec<(u64, u64)> = Vec::new();
        for root in roots {
            // First free range of the current block group in `free`.
            let mut first = free.len();
            let bad = || ImageError::corrupt(FMT, "free space tree inconsistent");
            self.geo
                .walk(root, Key::MIN, Key::MAX, budget, &mut |k, d| {
                    if k.ty == FREE_SPACE_INFO {
                        if d.len() < 8 {
                            return Err(bad());
                        }
                        let bitmaps = le32(d, 4) & FREE_SPACE_USING_BITMAPS != 0;
                        groups.push((k.obj, k.off, le32(d, 0), 0, bitmaps));
                        first = free.len();
                        return check_count(groups.len(), FMT);
                    }
                    let mut add = |o: u64, l: u64| {
                        let g = groups.last_mut().ok_or_else(bad)?;
                        let end = o.checked_add(l).ok_or_else(bad)?;
                        // A block group tracks either extents or bitmaps.
                        if o < g.0
                            || end > g.0.saturating_add(g.1)
                            || g.4 != (k.ty == FREE_SPACE_BITMAP)
                        {
                            return Err(bad());
                        }
                        // Merge neighbours (bitmap boundaries), but never beyond the
                        // block group.
                        let same_group = free.len() > first;
                        match free.last_mut() {
                            Some(last) if same_group && last.0.saturating_add(last.1) == o => {
                                last.1 += l
                            }
                            _ => {
                                if free.len() >= MAX_EXTENTS {
                                    return Err(bad());
                                }
                                free.push((o, l));
                                g.3 += 1;
                            }
                        }
                        Ok(())
                    };
                    match k.ty {
                        FREE_SPACE_EXTENT => add(k.obj, k.off)?,
                        FREE_SPACE_BITMAP => {
                            let bits = k.off / sector;
                            if !k.off.is_multiple_of(sector) || bits > d.len() as u64 * 8 {
                                return Err(bad());
                            }
                            let mut start: Option<u64> = None;
                            for i in 0..bits {
                                let set = d[(i / 8) as usize] & (1 << (i % 8)) != 0;
                                match (set, start) {
                                    (true, None) => start = Some(i),
                                    (false, Some(s)) => {
                                        let o = k.obj.checked_add(s * sector).ok_or_else(bad)?;
                                        add(o, (i - s) * sector)?;
                                        start = None;
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(s) = start {
                                let o = k.obj.checked_add(s * sector).ok_or_else(bad)?;
                                add(o, (bits - s) * sector)?;
                            }
                        }
                        _ => {}
                    }
                    Ok(())
                })
                .ok()?;
        }
        if groups.iter().any(|g| g.2 != g.3) {
            return None;
        }
        groups.sort_unstable();
        free.sort_unstable();
        let mut used = Vec::new();
        for c in &self.geo.chunks {
            let end = c.logical.saturating_add(c.length);
            let known = groups
                .binary_search_by_key(&c.logical, |g| g.0)
                .is_ok_and(|i| groups[i].1 == c.length);
            if !known {
                used.push((c.logical, c.length));
                continue;
            }
            let mut pos = c.logical;
            let i = free.partition_point(|f| f.0 < c.logical);
            for &(o, l) in free[i..].iter().take_while(|f| f.0 < end) {
                if o > pos {
                    used.push((pos, o - pos));
                }
                pos = pos.max(o.saturating_add(l));
            }
            if end > pos {
                used.push((pos, end - pos));
            }
        }
        Some(used)
    }

    /// What an open log tree allocates: all nodes of the log root and of the log trees per
    /// subvolume as well as the extents of their EXTENT_DATA items (the driver locks exactly
    /// these ranges when replaying). `None` if a node is not readable.
    fn log_used(&self, log: Tree, budget: &mut u64) -> Option<Vec<(u64, u64)>> {
        let nodesize = self.geo.nodesize as u64;
        let mut nodes: Vec<u64> = Vec::new();
        let mut trees: Vec<Tree> = Vec::new();
        self.geo
            .walk_filtered(
                log,
                Key::MIN,
                Key::MAX,
                budget,
                &mut |b| {
                    nodes.push(b);
                    true
                },
                &mut |k, d| {
                    if k.ty == ROOT_ITEM && d.len() >= 239 {
                        trees.push(Tree {
                            bytenr: le64(d, 176),
                            level: u8_at(d, 238),
                            generation: 0,
                            max_gen: log.max_gen,
                        });
                        check_count(trees.len(), FMT)?;
                    }
                    Ok(())
                },
            )
            .ok()?;
        let mut used: Vec<(u64, u64)> = Vec::new();
        for t in trees {
            self.geo
                .walk_filtered(
                    t,
                    Key::MIN,
                    Key::MAX,
                    budget,
                    &mut |b| {
                        nodes.push(b);
                        true
                    },
                    &mut |k, d| {
                        // Not inline (type ≠ 0), with an extent on the device (bytenr ≠ 0).
                        if k.ty == EXTENT_DATA && d.len() >= 53 && u8_at(d, 20) != 0 {
                            let (disk, len) = (le64(d, 21), le64(d, 29));
                            if disk != 0 && len != 0 {
                                if used.len() >= MAX_EXTENTS {
                                    return Err(ImageError::corrupt(FMT, "too many extents"));
                                }
                                used.push((disk, len));
                            }
                        }
                        Ok(())
                    },
                )
                .ok()?;
        }
        used.extend(nodes.into_iter().map(|b| (b, nodesize)));
        Some(used)
    }

    /// The file extents of a file, sorted and trimmed to the size.
    fn pieces(&self, loc: &Loc) -> Result<Vec<Piece>> {
        let mut pieces = Vec::new();
        let mut budget = MAX_NODES;
        let min = Key {
            obj: loc.ino,
            ty: EXTENT_DATA,
            off: 0,
        };
        let max = Key {
            off: u64::MAX,
            ..min
        };
        self.geo
            .walk(loc.tree, min, max, &mut budget, &mut |k, d| {
                pieces.push(file::piece(k.off, d, self.sectorsize)?);
                check_count(pieces.len(), FMT)
            })?;
        Ok(file::finish(pieces, loc.size))
    }
}

impl FileSystem for Btrfs {
    fn kind(&self) -> &'static str {
        "btrfs"
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Superblock: fsid at 0x20 (16 bytes), label at 0x12B (256 bytes, UTF-8, padded
        // with zeros).
        let mut sb = vec![0u8; 0x12B + 256];
        if self.geo.dev.read_exact_at(SB_OFF as u64, &mut sb).is_err() {
            return super::VolumeInfo::default();
        }
        let raw = &sb[0x12B..];
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        let label = String::from_utf8_lossy(&raw[..end]).trim().to_string();
        super::VolumeInfo {
            label: (!label.is_empty() && !label.chars().any(char::is_control)).then_some(label),
            serial: None,
            uuid: super::uuid_text(&sb[0x20..0x30]),
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = self.index.get(path)?;
        let before = mapping_losses();
        let pieces = self.pieces(loc)?;
        // With the feature NO_HOLES a gap is an ordinary hole; only after a skipped tree node
        // are gaps suspicious.
        let lost = if mapping_losses() == before {
            Vec::new()
        } else {
            let mut covered = super::util::RunList::new();
            for p in &pieces {
                covered.push(p.start, p.len, None);
            }
            gaps(&covered.finish(loc.size), loc.size)
        };
        let r = FileReader {
            geo: &self.geo,
            pieces,
            size: loc.size,
            pos: 0,
            sectorsize: self.sectorsize,
            cache: None,
        };
        Ok(with_lost(Box::new(r), "btrfs", lost))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        Some(file::allocated(&self.pieces(loc).ok()?))
    }

    fn warnings(&self) -> Vec<String> {
        match self.geo.skipped.load(std::sync::atomic::Ordering::Relaxed) {
            0 => Vec::new(),
            n => vec![format!("btrfs: {n} damaged tree nodes or items skipped")],
        }
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        self.pieces(loc).ok()?.iter().find_map(|p| {
            let l = match p.kind {
                Kind::Plain(l) => l,
                Kind::Comp { disk, .. } => disk,
                _ => return None,
            };
            self.geo.map(l).ok()?.0.first().copied()
        })
    }

    /// Free space: within every chunk everything not allocated according to the extent tree (EXTENT_ITEM,
    /// METADATA_ITEM) or, with extent tree v2, according to the free space tree (logical →
    /// physical per local copy; only SINGLE, DUP, RAID1*, striped profiles count as
    /// allocated), plus the device space outside all chunks (without the first MiB and the
    /// superblock copies). Because of copy-on-write this includes the nodes of older states.
    /// Nodes and data extents of an open log tree count as allocated. `None` if the
    /// respective source is not completely readable or inconsistent in itself.
    fn unallocated(&self) -> Option<FreeSpace> {
        let block = u32::try_from(self.sectorsize).ok()?;
        let mut budget = MAX_NODES;
        // Skipped nodes would mean here: allocated space would count as free.
        let skipped = self.geo.skipped.load(std::sync::atomic::Ordering::Relaxed);
        let mut used = if self.extent_v2 {
            self.used_from_free_space_tree(&mut budget)?
        } else {
            self.used_from_extent_tree(&mut budget)?
        };
        if let Some(log) = self.log_tree {
            used.extend(self.log_used(log, &mut budget)?);
            used = FreeSpace::new(1, used, u64::MAX).ranges;
        }
        if self.geo.skipped.load(std::sync::atomic::Ordering::Relaxed) != skipped {
            return None;
        }
        let dev_size = match self.dev_bytes {
            0 => self.geo.dev.size(),
            n => n.min(self.geo.dev.size()),
        };
        let mut free: Vec<(u64, u64)> = Vec::new();
        // Ranges of the device allocated by chunks (for the space outside all chunks).
        let mut striped: Vec<(u64, u64)> = Vec::new();
        let mut geometry_ok = true;
        for c in &self.geo.chunks {
            let local: Vec<u64> = c
                .stripes
                .iter()
                .filter(|s| self.geo.local(s.0))
                .map(|s| s.1)
                .collect();
            match c.stripe_bytes() {
                Some(n) => striped.extend(local.iter().map(|&p| (p, n))),
                None => geometry_ok = false,
            }
            if !c.mirrored() {
                continue;
            }
            let end = c.logical.saturating_add(c.length);
            let mut pos = c.logical;
            let first = used.partition_point(|u| u.0.saturating_add(u.1) <= c.logical);
            let mut gap = |from: u64, to: u64| {
                if to > from {
                    for &p in &local {
                        if let Some(phys) = p.checked_add(from - c.logical) {
                            free.push((phys, to - from));
                        }
                    }
                }
            };
            for &(o, l) in used[first..].iter().take_while(|u| u.0 < end) {
                gap(pos, o.min(end));
                pos = pos.max(o.saturating_add(l));
            }
            gap(pos.min(end), end);
        }
        let mut reserved = vec![(0, RESERVED_HEAD)];
        reserved.extend(SB_MIRRORS.iter().map(|&m| (m, 0x1_0000)));
        if geometry_ok {
            striped.extend(reserved.iter().copied());
            let covered = FreeSpace::new(block, striped, dev_size);
            let mut pos = 0u64;
            for (o, l) in covered.ranges {
                if o > pos {
                    free.push((pos, o - pos));
                }
                pos = o + l;
            }
            if dev_size > pos {
                free.push((pos, dev_size - pos));
            }
        }
        // Superblock copies also lie inside chunks; the allocator leaves them out,
        // they are not in the extent tree.
        let mut out = Vec::new();
        for (mut o, l) in FreeSpace::new(block, free, dev_size).ranges {
            let end = o + l;
            for &(ro, rl) in &reserved {
                if ro < end && ro + rl > o {
                    if ro > o {
                        out.push((o, ro - o));
                    }
                    o = (ro + rl).min(end);
                }
            }
            if end > o {
                out.push((o, end - o));
            }
        }
        Some(FreeSpace::new(block, out, dev_size))
    }
}

#[cfg(test)]
mod tests;
