//! SquashFS 4.0 (Linux live systems, router firmware, older Android images), read-only.
//!
//! Superblock, compressor options, metadata blocks (8 KiB, length word with bit 15 =
//! uncompressed), inode and directory table (also extended directories with index),
//! regular files (basic/extended) with data blocks (bit 24 = uncompressed, size 0 =
//! sparse block) and fragment table (tail ends). Symlinks, devices, FIFOs and sockets are
//! skipped. Compression: gzip (zlib), lzma (LZMA-alone), lzo, xz (LZMA2 only; blocks with
//! BCJ/delta filters report `Unsupported` when read), lz4, zstd (see `squashfs/decomp.rs`).
//! Time: `mtime` from the inode. Older versions (3.x and earlier, big-endian `sqsh`) are
//! recognised and rejected with a clear message.
//!
//! Deleted files: SquashFS is created compressed in a single pass and never modified;
//! there are no freed inodes or directory entries, hence no deleted files.
//!
//! Format knowledge: Linux `Documentation/filesystems/squashfs.rst` and the public
//! format description "SquashFS Binary Format" (project squashfs-spec on GitHub); compressor
//! options following `squashfs-tools` (read only as a tool and format source); no code copied.

pub(crate) mod decomp;

use super::FileSystem;
use super::util::{
    Damage, Index, MAX_DEPTH, MAX_META_READ, be16, check_count, check_size, join, le16, le32, le64,
    path_name, read_vec, seek_pos,
};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use decomp::Codec;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

const FMT: &str = "squashfs";
const SB_LEN: usize = 96;
const META_SIZE: usize = 8192;
const NO_FRAGMENT: u32 = 0xFFFF_FFFF;
const FLAG_NO_FRAGMENTS: u16 = 0x0010;
const FLAG_COMP_OPTS: u16 = 0x0400;
const BLOCK_UNCOMPRESSED: u32 = 1 << 24;
/// Largest unpacked inode or directory table.
const MAX_TABLE: usize = 1 << 30;

/// Recognises the file system from `head` (first [`super::HEAD_LEN`] bytes) and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    match head.get(..4) {
        Some(b"hsqs") => {}
        Some(b"sqsh") => {
            return Err(ImageError::Unsupported(format!(
                "SquashFS big-endian (version {}.{}) is not read; only SquashFS 4.0",
                be16(head, 28),
                be16(head, 30),
            )));
        }
        _ => return Ok(None),
    }
    let (major, minor) = (le16(head, 28), le16(head, 30));
    if major != 4 {
        return Err(ImageError::Unsupported(format!(
            "SquashFS version {major}.{minor} is not read; only SquashFS 4.0"
        )));
    }
    Ok(Some(Box::new(SquashFs::open(dev.clone(), head)?)))
}

/// Data storage of a regular file.
#[derive(Debug, Clone)]
struct FileLoc {
    size: u64,
    /// Device offset of the first data block.
    start: u64,
    /// Size words of the data blocks (bit 24 = uncompressed, 0 = sparse); shared by all hard
    /// links of an inode.
    blocks: Arc<[u32]>,
    /// Fragment index and offset in the unpacked fragment block.
    frag: Option<(u32, u32)>,
}

pub(crate) struct SquashFs {
    dev: Arc<dyn BlockDevice>,
    codec: Codec,
    block_size: u32,
    /// Fragment table: device offset and size word.
    frags: Vec<(u64, u32)>,
    index: Index<FileLoc>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
    /// Recently unpacked fragment blocks, shared by all readers: the tails of many small
    /// files lie in the same fragment block, which would otherwise be unpacked again for
    /// every one of them.
    frag_cache: std::sync::Mutex<Vec<FragCached>>,
}

/// A fragment block in [`SquashFs::frag_cache`]: (device offset, size word) and its data.
type FragCached = ((u64, u32), Arc<Vec<u8>>);

/// Number of fragment blocks kept in [`SquashFs::frag_cache`].
const FRAG_CACHE: usize = 8;

/// Placeholder in the fragment table for entries from unreadable index blocks.
const FRAG_MISSING: u64 = u64::MAX;

/// Unpacked metadata table: contiguous data plus a mapping block start (relative to the
/// table start) → offset in `data`.
struct Table {
    data: Vec<u8>,
    starts: HashMap<u64, usize>,
    /// Block lists already read (position in `data`).
    lists: std::cell::RefCell<HashMap<usize, Arc<[u32]>>>,
}

impl Table {
    /// Byte position of a reference (block start relative, offset in the block).
    fn pos(&self, block: u64, off: usize) -> Result<usize> {
        let base = self
            .starts
            .get(&block)
            .ok_or_else(|| ImageError::corrupt(FMT, format!("metadata block {block} unknown")))?;
        if off >= META_SIZE {
            return Err(ImageError::corrupt(
                FMT,
                "offset in the metadata block too large",
            ));
        }
        Ok(base + off)
    }

    fn get(&self, pos: usize, len: usize) -> Result<&[u8]> {
        pos.checked_add(len)
            .and_then(|e| self.data.get(pos..e))
            .ok_or_else(|| ImageError::corrupt(FMT, "metadata beyond the end of the table"))
    }
}

/// An inode, as far as needed here.
enum Inode {
    Dir { block: u64, off: usize, size: usize },
    File { loc: FileLoc, mtime: u32, ino: u32 },
    Other,
}

impl SquashFs {
    fn open(dev: Arc<dyn BlockDevice>, head: &[u8]) -> Result<SquashFs> {
        let sb = head
            .get(..SB_LEN)
            .ok_or_else(|| ImageError::corrupt(FMT, "superblock truncated"))?;
        let block_size = le32(sb, 12);
        let block_log = le16(sb, 22);
        if !(4096..=1 << 20).contains(&block_size)
            || !block_size.is_power_of_two()
            || u32::from(block_log) != block_size.trailing_zeros()
        {
            return Err(ImageError::corrupt(
                FMT,
                format!("block size {block_size} invalid"),
            ));
        }
        let codec = match le16(sb, 20) {
            1 => Codec::Zlib,
            2 => Codec::LzmaAlone,
            3 => Codec::Lzo,
            4 => Codec::Xz,
            5 => Codec::Lz4,
            6 => Codec::Zstd,
            n => {
                return Err(ImageError::Unsupported(format!(
                    "SquashFS compression {n} unknown"
                )));
            }
        };
        let flags = le16(sb, 24);
        let mut fs = SquashFs {
            dev,
            codec,
            block_size,
            frags: Vec::new(),
            index: Index::new(Vec::new()),
            damage: Damage::default(),
            frag_cache: std::sync::Mutex::new(Vec::new()),
        };
        if flags & FLAG_COMP_OPTS != 0 {
            let (opts, _) = fs.meta_block(SB_LEN as u64)?;
            // LZ4: only the "legacy" format (version 1) exists.
            if codec == Codec::Lz4 && le32(&opts, 0) != 1 {
                return Err(ImageError::Unsupported(format!(
                    "SquashFS LZ4 version {} unknown",
                    le32(&opts, 0)
                )));
            }
        }
        let size = fs.dev.size().min(le64(sb, 40));
        let root = le64(sb, 32);
        let inode_start = le64(sb, 64);
        let dir_start = le64(sb, 72);
        let frag_start = le64(sb, 80);
        let tables = [le64(sb, 48), le64(sb, 56), frag_start, le64(sb, 88)];
        let dir_end = tables
            .iter()
            .copied()
            .filter(|&t| t > dir_start && t <= size)
            .min()
            .unwrap_or(size);
        let inodes = fs.load_table(inode_start, dir_start)?;
        let dirs = fs.load_table(dir_start, dir_end)?;
        if flags & FLAG_NO_FRAGMENTS == 0
            && let Err(e) = fs.load_frags(frag_start, le32(sb, 16))
        {
            // Only affects files with a tail end (error on open).
            fs.damage.note("fragment table unreadable", || {
                format!("Byte {frag_start}: {e}")
            });
        }
        let mut items = Vec::new();
        let root_dir = match fs.inode(&inodes, root)? {
            Inode::Dir { block, off, size } => (block, off, size),
            _ => return Err(ImageError::corrupt(FMT, "root is not a directory")),
        };
        let mut seen = HashSet::new();
        seen.insert(root);
        fs.walk(&inodes, &dirs, root_dir, "", 0, &mut seen, &mut items)?;
        fs.index = Index::new(items);
        Ok(fs)
    }

    /// Reads a metadata block at `pos`; returns the data and the position of the next block.
    fn meta_block(&self, pos: u64) -> Result<(Vec<u8>, u64)> {
        let h = read_vec(&*self.dev, pos, 2, FMT)?;
        let hdr = le16(&h, 0);
        let len = (hdr & 0x7FFF) as usize;
        if len == 0 || len > META_SIZE {
            return Err(ImageError::corrupt(
                FMT,
                format!("metadata block at {pos} invalid"),
            ));
        }
        let raw = read_vec(&*self.dev, pos + 2, len, FMT)?;
        let data = self.unpack_meta(raw, hdr)?;
        Ok((data, pos + 2 + len as u64))
    }

    fn unpack_meta(&self, raw: Vec<u8>, hdr: u16) -> Result<Vec<u8>> {
        if hdr & 0x8000 != 0 {
            Ok(raw)
        } else {
            decomp::decompress(self.codec, &raw, META_SIZE, false, FMT)
        }
    }

    /// Unpacks all metadata blocks between `start` and `end`.
    fn load_table(&self, start: u64, end: u64) -> Result<Table> {
        if end < start {
            return Err(ImageError::corrupt(FMT, "table bounds swapped"));
        }
        let len = usize::try_from(end - start).unwrap_or(usize::MAX);
        if len > MAX_META_READ {
            return Err(ImageError::corrupt(FMT, "metadata table too large"));
        }
        let raw = read_vec(&*self.dev, start, len, FMT)?;
        let mut t = Table {
            data: Vec::new(),
            starts: HashMap::new(),
            lists: Default::default(),
        };
        let mut p = 0usize;
        while p + 2 <= raw.len() {
            let hdr = le16(&raw, p);
            let n = (hdr & 0x7FFF) as usize;
            let Some(chunk) = raw
                .get(p + 2..p + 2 + n)
                .filter(|_| n > 0 && n <= META_SIZE)
            else {
                if t.data.is_empty() {
                    return Err(ImageError::corrupt(
                        FMT,
                        format!("metadata block at {} invalid", start + p as u64),
                    ));
                }
                // Without a valid length the rest of the table can no longer be found.
                self.damage.note("metadata block unreadable", || {
                    format!(
                        "Byte {}: header 0x{hdr:04x} invalid, rest of the table missing",
                        start + p as u64
                    )
                });
                break;
            };
            match self.unpack_meta(chunk.to_vec(), hdr) {
                Ok(data) => {
                    t.starts.insert(p as u64, t.data.len());
                    t.data.extend_from_slice(&data);
                }
                Err(e) => {
                    // Length known: skip the block. Zeros keep the following blocks at
                    // their position (inodes across the block boundary); references to the block
                    // itself fail as "unknown".
                    self.damage.note("metadata block unreadable", || {
                        format!("Byte {}: {e}", start + p as u64)
                    });
                    t.data.resize(t.data.len() + META_SIZE, 0);
                }
            }
            if t.data.len() > MAX_TABLE {
                return Err(ImageError::corrupt(FMT, "metadata table too large"));
            }
            p += 2 + n;
        }
        Ok(t)
    }

    fn load_frags(&mut self, table: u64, count: u32) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let count = count as usize;
        check_count(count, FMT)?;
        let nidx = count.div_ceil(512);
        let idx = read_vec(&*self.dev, table, nidx * 8, FMT)?;
        let mut frags = Vec::with_capacity(count.min(1 << 20));
        for i in 0..nidx {
            let at = le64(&idx, i * 8);
            let blk = match self.meta_block(at) {
                Ok((blk, _)) => blk,
                Err(e) => {
                    self.damage.note("fragment block unreadable", || {
                        format!("fragment index {i} (byte {at}): {e}")
                    });
                    let n = (count - frags.len()).min(512);
                    frags.extend(std::iter::repeat_n((FRAG_MISSING, 0), n));
                    continue;
                }
            };
            for e in blk.as_chunks::<16>().0 {
                if frags.len() == count {
                    break;
                }
                frags.push((le64(e, 0), le32(e, 8)));
            }
        }
        if frags.len() != count {
            return Err(ImageError::corrupt(FMT, "fragment table incomplete"));
        }
        self.frags = frags;
        Ok(())
    }

    fn inode(&self, t: &Table, iref: u64) -> Result<Inode> {
        let pos = t.pos(iref >> 16, (iref & 0xFFFF) as usize)?;
        let h = t.get(pos, 16)?;
        let (ty, mtime, ino) = (le16(h, 0), le32(h, 8), le32(h, 12));
        let bs = u64::from(self.block_size);
        let file = |start: u64, size: u64, frag: u32, foff: u32, list: usize| -> Result<Inode> {
            check_size(size, FMT)?;
            let n = if frag == NO_FRAGMENT {
                size.div_ceil(bs)
            } else {
                size / bs
            } as usize;
            let raw = t.get(
                list,
                n.checked_mul(4)
                    .ok_or_else(|| ImageError::corrupt(FMT, "block list"))?,
            )?;
            let blocks = t
                .lists
                .borrow_mut()
                .entry(list)
                .or_insert_with(|| {
                    let words = raw.as_chunks::<4>().0;
                    words.iter().map(|c| u32::from_le_bytes(*c)).collect()
                })
                .clone();
            let frag = (frag != NO_FRAGMENT).then_some((frag, foff));
            Ok(Inode::File {
                loc: FileLoc {
                    size,
                    start,
                    blocks,
                    frag,
                },
                mtime,
                ino,
            })
        };
        match ty {
            1 => {
                let b = t.get(pos, 32)?;
                Ok(Inode::Dir {
                    block: u64::from(le32(b, 16)),
                    off: le16(b, 26) as usize,
                    size: (le16(b, 24) as usize).saturating_sub(3),
                })
            }
            8 => {
                let b = t.get(pos, 40)?;
                Ok(Inode::Dir {
                    block: u64::from(le32(b, 24)),
                    off: le16(b, 34) as usize,
                    size: (le32(b, 20) as usize).saturating_sub(3),
                })
            }
            2 => {
                let b = t.get(pos, 32)?;
                file(
                    u64::from(le32(b, 16)),
                    u64::from(le32(b, 28)),
                    le32(b, 20),
                    le32(b, 24),
                    pos + 32,
                )
            }
            9 => {
                let b = t.get(pos, 56)?;
                file(le64(b, 16), le64(b, 24), le32(b, 44), le32(b, 48), pos + 56)
            }
            3..=7 | 10..=14 => Ok(Inode::Other),
            n => Err(ImageError::corrupt(FMT, format!("inode type {n} unknown"))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        inodes: &Table,
        dirs: &Table,
        (block, off, size): (u64, usize, usize),
        path: &str,
        depth: usize,
        seen: &mut HashSet<u64>,
        out: &mut Vec<(Entry, FileLoc)>,
    ) -> Result<()> {
        // Broken directories: only this one (or its rest) is missing, the root stays an error.
        let skip = |why: String| -> Result<()> {
            if depth == 0 {
                return Err(ImageError::corrupt(FMT, why));
            }
            self.damage
                .note("directory skipped", || format!("/{path}: {why}"));
            Ok(())
        };
        if depth > MAX_DEPTH {
            return skip("nested too deeply".into());
        }
        if size == 0 {
            return Ok(());
        }
        let list = match dirs.pos(block, off).and_then(|s| dirs.get(s, size)) {
            Ok(l) => l,
            Err(e) => return skip(e.to_string()),
        };
        let mut p = 0usize;
        while p + 12 <= list.len() {
            let count = le32(list, p) as usize + 1;
            let iblock = u64::from(le32(list, p + 4));
            if count > 256 {
                return skip(format!("directory header at {p} invalid"));
            }
            p += 12;
            for _ in 0..count {
                let Some(e) = list.get(p..p + 8) else {
                    return skip(format!("directory entry at {p} truncated"));
                };
                let ioff = u64::from(le16(e, 0));
                let nlen = le16(e, 6) as usize + 1;
                let Some(name) = list.get(p + 8..p + 8 + nlen) else {
                    return skip(format!("name at {p} truncated"));
                };
                p += 8 + nlen;
                let Some(name) = path_name(String::from_utf8_lossy(name).into_owned()) else {
                    continue;
                };
                let child = join(path, &name);
                let iref = iblock << 16 | ioff;
                let ino = match self.inode(inodes, iref) {
                    Ok(i) => i,
                    Err(e) => {
                        self.damage.note("inode unreadable", || {
                            format!("/{child} (Block {iblock}, Offset {ioff}): {e}")
                        });
                        continue;
                    }
                };
                match ino {
                    Inode::Dir { block, off, size } => {
                        if seen.insert(iref) {
                            self.walk(
                                inodes,
                                dirs,
                                (block, off, size),
                                &child,
                                depth + 1,
                                seen,
                                out,
                            )?;
                        }
                    }
                    Inode::File { loc, mtime, ino } => {
                        check_count(out.len(), FMT)?;
                        let mut ent = Entry::new(child, loc.size);
                        ent.mtime = Some(i64::from(mtime));
                        ent.inode = Some(ino.to_string());
                        out.push((ent, loc));
                    }
                    Inode::Other => {}
                }
            }
        }
        Ok(())
    }

    /// Reads and unpacks a data block (size word `word`) with expected length `want`.
    fn data_block(&self, off: u64, word: u32, want: usize) -> Result<Vec<u8>> {
        let len = (word & (BLOCK_UNCOMPRESSED - 1)) as usize;
        if len > self.block_size as usize {
            return Err(ImageError::corrupt(
                FMT,
                "data block larger than the block size",
            ));
        }
        let raw = read_vec(&*self.dev, off, len, FMT)?;
        let data = if word & BLOCK_UNCOMPRESSED != 0 {
            raw
        } else {
            decomp::decompress(self.codec, &raw, self.block_size as usize, false, FMT)?
        };
        if data.len() < want {
            return Err(ImageError::corrupt(FMT, "data block too short"));
        }
        Ok(data)
    }

    /// Unpacked fragment block, from the shared cache or read and unpacked.
    fn frag_block(&self, start: u64, word: u32) -> Result<Arc<Vec<u8>>> {
        if let Ok(c) = self.frag_cache.lock()
            && let Some((_, d)) = c.iter().find(|e| e.0 == (start, word))
        {
            return Ok(d.clone());
        }
        let d = Arc::new(self.data_block(start, word, 0)?);
        if let Ok(mut c) = self.frag_cache.lock() {
            if c.len() >= FRAG_CACHE {
                c.remove(0);
            }
            c.push(((start, word), d.clone()));
        }
        Ok(d)
    }

    fn locate(&self, path: &str) -> Result<&FileLoc> {
        self.index.get(path)
    }
}

impl FileSystem for SquashFs {
    fn kind(&self) -> &'static str {
        "squashfs"
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.list()
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = self.locate(path)?;
        let mut offs = Vec::with_capacity(loc.blocks.len());
        let mut o = loc.start;
        for &w in loc.blocks.iter() {
            offs.push(o);
            o = o
                .checked_add(u64::from(w & (BLOCK_UNCOMPRESSED - 1)))
                .ok_or_else(|| ImageError::corrupt(FMT, "block offset overflow"))?;
        }
        if let Some((idx, _)) = loc.frag
            && idx as usize >= self.frags.len()
        {
            return Err(ImageError::corrupt(FMT, format!("fragment {idx} missing")));
        }
        Ok(Box::new(Reader {
            fs: self,
            loc,
            offs,
            pos: 0,
            cache: None,
        }))
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let loc = self.locate(path).ok()?;
        let blocks = loc.blocks.iter().fold(0u64, |s, &w| {
            s.saturating_add(u64::from(w & (BLOCK_UNCOMPRESSED - 1)))
        });
        let bs = u64::from(self.block_size);
        let tail = loc
            .frag
            .map_or(0, |_| loc.size.saturating_sub(loc.blocks.len() as u64 * bs));
        Some(blocks.saturating_add(tail))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        let loc = self.locate(path).ok()?;
        match loc.blocks.first() {
            Some(&w) if w & BLOCK_UNCOMPRESSED != 0 => Some(loc.start),
            Some(_) => None,
            None => {
                let (idx, off) = loc.frag?;
                let &(start, w) = self.frags.get(idx as usize)?;
                (w & BLOCK_UNCOMPRESSED != 0).then(|| start.saturating_add(u64::from(off)))
            }
        }
    }
}

/// Read stream of a file; keeps the last unpacked block.
struct Reader<'a> {
    fs: &'a SquashFs,
    loc: &'a FileLoc,
    offs: Vec<u64>,
    pos: u64,
    /// (block number or `u64::MAX` for the fragment, unpacked data)
    cache: Option<(u64, Arc<Vec<u8>>)>,
}

impl Reader<'_> {
    fn block(&mut self, idx: u64) -> Result<Arc<Vec<u8>>> {
        let key = if idx < self.loc.blocks.len() as u64 {
            idx
        } else {
            u64::MAX
        };
        if let Some((k, d)) = &self.cache
            && *k == key
        {
            return Ok(d.clone());
        }
        let bs = u64::from(self.fs.block_size);
        let data = if key == u64::MAX {
            let (fi, foff) = self
                .loc
                .frag
                .ok_or_else(|| ImageError::corrupt(FMT, "file without fragment too short"))?;
            let &(start, word) = self
                .fs
                .frags
                .get(fi as usize)
                .ok_or_else(|| ImageError::corrupt(FMT, "fragment missing"))?;
            if start == FRAG_MISSING {
                return Err(ImageError::corrupt(
                    FMT,
                    format!("fragment {fi} lies in an unreadable index block"),
                ));
            }
            let tail = (self.loc.size - self.loc.blocks.len() as u64 * bs) as usize;
            let blk = self.fs.frag_block(start, word).inspect_err(|e| {
                self.fs.damage.note("fragment block unreadable", || {
                    format!("fragment {fi}: {e}")
                });
            })?;
            let foff = foff as usize;
            blk.get(foff..foff + tail)
                .ok_or_else(|| ImageError::corrupt(FMT, "tail end outside the fragment"))?
                .to_vec()
        } else {
            let i = idx as usize;
            let word = self.loc.blocks[i];
            let want = (self.loc.size - idx * bs).min(bs) as usize;
            if word & (BLOCK_UNCOMPRESSED - 1) == 0 {
                vec![0u8; want]
            } else {
                let mut d = self.fs.data_block(self.offs[i], word, want)?;
                d.truncate(want);
                d
            }
        };
        let d = Arc::new(data);
        self.cache = Some((key, d.clone()));
        Ok(d)
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.loc.size || buf.is_empty() {
            return Ok(0);
        }
        let bs = u64::from(self.fs.block_size);
        let idx = self.pos / bs;
        let data = self.block(idx).map_err(io::Error::other)?;
        let rel = (self.pos - idx * bs) as usize;
        let avail = data.get(rel..).unwrap_or_default();
        let n = avail
            .len()
            .min(buf.len())
            .min((self.loc.size - self.pos) as usize);
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "data block too short",
            ));
        }
        buf[..n].copy_from_slice(&avail[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.loc.size, pos)?;
        Ok(self.pos)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::MemDevice;

    fn dev(b: Vec<u8>) -> Arc<dyn BlockDevice> {
        Arc::new(MemDevice(b))
    }

    #[test]
    fn old_versions_are_rejected() {
        let mut b = vec![0u8; 4096];
        b[..4].copy_from_slice(b"sqsh");
        b[28..30].copy_from_slice(&3u16.to_be_bytes());
        let d = dev(b.clone());
        match probe(&d, &b) {
            Err(ImageError::Unsupported(m)) => assert!(m.contains("3.0"), "{m}"),
            _ => panic!("expected Unsupported"),
        }
        b[..4].copy_from_slice(b"hsqs");
        b[28..30].copy_from_slice(&3u16.to_le_bytes());
        b[30..32].copy_from_slice(&1u16.to_le_bytes());
        match probe(&d, &b) {
            Err(ImageError::Unsupported(m)) => assert!(m.contains("3.1"), "{m}"),
            _ => panic!("expected Unsupported"),
        }
        assert!(probe(&d, &[0u8; 512]).unwrap().is_none());
    }

    #[test]
    fn hostile_superblocks_do_not_panic() {
        let mut seed = 0xDEAD_BEEF_u64;
        for i in 0..3000 {
            let mut b: Vec<u8> = (0..8192)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            b[..4].copy_from_slice(b"hsqs");
            b[28..30].copy_from_slice(&4u16.to_le_bytes());
            b[12..16].copy_from_slice(&4096u32.to_le_bytes());
            b[22..24].copy_from_slice(&12u16.to_le_bytes());
            b[20..22].copy_from_slice(&((i % 7) as u16).to_le_bytes());
            // Point the tables into the buffer
            for (k, off) in [32usize, 40, 48, 56, 64, 72, 80, 88].iter().enumerate() {
                let v = (seed.rotate_left(k as u32) % 8192) & !((i as u64) & 1);
                b[*off..*off + 8].copy_from_slice(&v.to_le_bytes());
            }
            let d = dev(b.clone());
            if let Ok(Some(fs)) = probe(&d, &b) {
                for e in fs.entries().iter().take(50) {
                    if let Ok(mut r) = fs.open(&e.path) {
                        let mut v = Vec::new();
                        let _ = r.by_ref().take(1 << 20).read_to_end(&mut v);
                    }
                }
            }
        }
    }
}
