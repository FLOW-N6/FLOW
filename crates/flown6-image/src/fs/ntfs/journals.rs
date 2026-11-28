//! Names of deleted files from `$UsnJrnl:$J`, the slack of the `$I30` index blocks and
//! `$LogFile` (ADR 0028). These sources apply when the MFT entry of a deleted file has been
//! reused and the `mft` state therefore no longer yields anything. They carry metadata only:
//! every entry has size 0 and no content.
//!
//! Common rules:
//!
//! - A file is its MFT reference (entry number and sequence number). Only what is neither in
//!   use (entry with the same sequence number allocated) nor in the `mft` state (free entry
//!   with the same sequence number or the one incremented by one on release) is returned. At
//!   most one entry per reference, precedence `usn` > `i30` > `logfile`.
//! - Directories are not returned but serve path resolution.
//! - Path: parent chain via in-use MFT directories (sequence number checked), free directory
//!   entries, otherwise via directory names from the three sources; unresolvable →
//!   `[orphan]/…`. The same path several times in the same state → suffix `.<entry>-<sequence>`.
//!
//! State `usn`: USN_RECORD_V2 and V3 with reason FILE_DELETE (V4 carries no names and is
//! skipped). Only the allocated runs of `$J` are read; the sparse start is not touched. A
//! record only counts if its USN field equals its offset in `$J`. The record carries the last
//! name and the parent reference but no file times: its timestamp is the time of deletion,
//! and [`crate::Entry`] has no field for that – the times stay empty.
//!
//! State `i30`: `$FILE_NAME` entries after the last valid index entry of in-use index blocks,
//! in index blocks that are free according to `$BITMAP`, and in the index blocks of free
//! directory entries. A hit must be valid as a whole index entry (lengths, name length,
//! namespace, four timestamps in the plausible range, parent reference = this directory).
//! The four times of the entry are taken over; the size recorded there is not (no content,
//! and `Entry` has no field for an original size). The slack mostly contains shifted copies
//! of the entries of in-use files; they drop out via the reference.
//!
//! For the most recently deleted entry of a node, the end entry overwrites the first
//! 16 bytes (file reference and lengths) while the `$FILE_NAME` behind it remains. Such names
//! without reference are checked just as strictly and only returned if no in-use file, no
//! file from the `mft` state and no file from the journals in the same directory has that
//! name (case-insensitive comparison) and no MFT entry carries the same creation time
//! (otherwise it is the former name of a renamed or moved file). They have no entry number
//! (`inode` empty). Pure DOS names without reference are discarded. Limitation: if a file was
//! renamed, then deleted and its MFT entry reassigned, its former name can additionally
//! appear here.
//!
//! State `logfile`: see [`super::logfile`].

use super::logfile;
use super::{
    AT_BITMAP, AT_DATA, AT_INDEX_ALLOCATION, AT_INDEX_ROOT, Attr, DelStream, FMT, Loc, Node, Ntfs,
    ORPHAN, REF_MASK, ROOT, dir_path, fixup_in_place,
};
use crate::fs::util::{
    MAX_DEPTH, MAX_FILE_SIZE, check_count, filetime, join, le16, le32, le64, sub, u8_at,
    utf16_units, valid_name,
};
use crate::{Entry, Result};
use std::collections::{HashMap, HashSet};

/// MFT reference: (entry number, sequence number).
pub(super) type Ref = (u64, u16);

const STATE_USN: &str = "usn";
const STATE_I30: &str = "i30";
const STATE_LOGFILE: &str = "logfile";

/// At most this many deleted names or directory names are kept per source.
pub(super) const MAX_NAMES: usize = 2_000_000;
/// At most this many allocated bytes of `$J` are read (the most recent ones).
const MAX_USN_BYTES: u64 = 2 << 30;
/// Read chunk for `$J`.
const USN_CHUNK: usize = 1 << 20;
/// Largest USN record: header (V3: 0x4C) + 255 UTF-16 characters, rounded to 8; the records
/// lie in 4096-byte pages and do not cross their boundary.
const USN_MAX_RECORD: usize = 4096;
const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
/// Directory flag in the file flags of a `$FILE_NAME`.
const FN_FLAG_DIRECTORY: u32 = 0x1000_0000;
/// At most this many bytes of `$INDEX_ALLOCATION` are searched per directory.
const MAX_I30_DIR_BYTES: u64 = 1 << 30;
/// FILETIME range for plausible timestamps: 1970-01-01 to 2200-01-01.
const FT_MIN: u64 = 116_444_736_000_000_000;
const FT_MAX: u64 = 189_026_208_000_000_000;

/// A name of a deleted file from one of the sources.
pub(super) struct Cand {
    pub file: Ref,
    pub parent: Ref,
    pub name: String,
    /// Order as in `Node::times`: creation, modification, MFT change, access.
    pub times: [Option<i64>; 4],
}

/// Directory names from the sources: reference → (name, parent reference).
pub(super) type DirNames = HashMap<Ref, (String, Ref)>;

/// `$I30` index of a directory with `$INDEX_ALLOCATION` (collected during the MFT pass).
pub(super) struct DirIndex {
    rec: u64,
    seq: u16,
    /// Free MFT entry (deleted directory): all index blocks count as slack.
    free: bool,
    block: usize,
    alloc: Vec<Attr>,
    bitmap: Vec<Attr>,
}

impl DirIndex {
    pub(super) fn from_attrs(rec: u64, seq: u16, free: bool, attrs: &[Attr]) -> Option<DirIndex> {
        let named = |ty: u32| attrs.iter().filter(move |a| a.ty == ty && a.name == "$I30");
        let alloc: Vec<Attr> = named(AT_INDEX_ALLOCATION)
            .filter(|a| a.resident.is_none())
            .cloned()
            .collect();
        if alloc.is_empty() {
            return None;
        }
        let root = named(AT_INDEX_ROOT).find_map(|a| a.resident.as_deref())?;
        let block = le32(root, 8) as usize;
        if !(512..=65536).contains(&block) || !block.is_power_of_two() {
            return None;
        }
        Some(DirIndex {
            rec,
            seq,
            free,
            block,
            alloc,
            bitmap: named(AT_BITMAP).cloned().collect(),
        })
    }
}

/// What the MFT pass collects for the journals.
#[derive(Default)]
pub(super) struct Sources {
    pub dirs: Vec<DirIndex>,
    /// `$DATA` extents of the `$J` stream of `$Extend\$UsnJrnl`.
    pub usn: Vec<Attr>,
}

impl Sources {
    /// Collects from the attributes of an MFT entry what the journals need later.
    pub(super) fn collect(&mut self, rec: u64, nd: &Node, free: bool, attrs: &[Attr]) {
        if nd.is_dir {
            if let Some(ix) = DirIndex::from_attrs(rec, nd.seq, free, attrs) {
                self.dirs.push(ix);
            }
        } else if !free
            && self.usn.is_empty()
            && nd
                .names
                .iter()
                .any(|(parent, _, name)| *parent == super::EXTEND && name == "$UsnJrnl")
        {
            self.usn = attrs
                .iter()
                .filter(|a| a.ty == AT_DATA && a.name == "$J")
                .cloned()
                .collect();
        }
    }
}

/// Sequence number after an entry is released (0 is skipped).
fn next_seq(seq: u16) -> u16 {
    if seq == u16::MAX { 1 } else { seq + 1 }
}

/// View of the MFT pass: in-use and free entries.
pub(super) struct Mft<'a> {
    pub nodes: &'a HashMap<u64, Node>,
    pub dead: &'a HashMap<u64, (Node, Vec<DelStream>)>,
    /// Number of MFT entries.
    pub total: u64,
}

impl Mft<'_> {
    /// Is the file in use or already in the `mft` state?
    pub(super) fn known(&self, f: Ref) -> bool {
        self.nodes.get(&f.0).is_some_and(|n| n.seq == f.1)
            || self
                .dead
                .get(&f.0)
                .is_some_and(|(n, _)| n.seq == f.1 || n.seq == next_seq(f.1))
    }

    /// Names (lowercased) of all in-use and free entries in the directories `dirs`, as
    /// (directory, name).
    fn names_in(&self, dirs: &HashSet<u64>) -> HashSet<(u64, String)> {
        let mut out = HashSet::new();
        if dirs.is_empty() {
            return out;
        }
        let dead = self.dead.values().map(|(n, _)| n);
        for nd in self.nodes.values().chain(dead) {
            for (parent, _, name) in &nd.names {
                if dirs.contains(parent) {
                    out.insert((*parent, name.to_lowercase()));
                }
            }
        }
        out
    }

    /// Creation times (FILETIME) of all in-use and free entries; empty if not `wanted`.
    fn created(&self, wanted: bool) -> HashSet<u64> {
        if !wanted {
            return HashSet::new();
        }
        let dead = self.dead.values().map(|(n, _)| n);
        self.nodes
            .values()
            .chain(dead)
            .map(|n| n.created)
            .filter(|c| *c != 0)
            .collect()
    }

    /// Can `f` denote a user file of this volume? Entries 0–15 are system files and are never
    /// deleted; the MFT does not shrink.
    pub(super) fn plausible(&self, f: Ref) -> bool {
        f.0 >= 16 && f.0 < self.total && f.1 != 0
    }
}

/// Resolves parent references to paths.
struct Resolver<'a> {
    mft: &'a Mft<'a>,
    live: &'a mut HashMap<u64, Option<(String, usize)>>,
    names: &'a DirNames,
    memo: HashMap<Ref, String>,
}

impl Resolver<'_> {
    fn dir(&mut self, parent: Ref) -> String {
        if let Some(p) = self.memo.get(&parent) {
            return p.clone();
        }
        let mut chain: Vec<String> = Vec::new();
        let mut cur = parent;
        let mut seen = HashSet::new();
        let base = loop {
            if cur.0 == ROOT {
                break Some(String::new());
            }
            if chain.len() >= MAX_DEPTH || !seen.insert(cur) {
                break None;
            }
            if self.mft.nodes.get(&cur.0).is_some_and(|n| n.seq == cur.1) {
                break dir_path(self.mft.nodes, self.live, cur.0, cur.1);
            }
            if let Some((nd, _)) = self.mft.dead.get(&cur.0)
                && nd.is_dir
                && !nd.skip
                && (nd.seq == cur.1 || nd.seq == next_seq(cur.1))
                && let Some((p, pseq, name)) = nd.names.first()
            {
                chain.push(name.clone());
                cur = (*p, *pseq);
                continue;
            }
            if let Some((name, p)) = self.names.get(&cur) {
                chain.push(name.clone());
                cur = *p;
                continue;
            }
            break None;
        };
        let mut path = base.unwrap_or_else(|| ORPHAN.to_string());
        let depth = path.split('/').filter(|s| !s.is_empty()).count();
        if depth + chain.len() > MAX_DEPTH {
            path = ORPHAN.to_string();
            chain.clear();
        }
        for name in chain.into_iter().rev() {
            path = join(&path, &name);
        }
        self.memo.insert(parent, path.clone());
        path
    }
}

/// A name from one of the sources is usable if it is a valid path component without
/// control characters.
pub(super) fn clean_name(units: &[u16]) -> Option<String> {
    if units.is_empty() || units.len() > 255 || units.iter().any(|&u| u < 0x20) {
        return None;
    }
    let name = String::from_utf16(units).ok()?;
    valid_name(&name).then_some(name)
}

fn split_ref(v: u64) -> Ref {
    (v & REF_MASK, (v >> 48) as u16)
}

/// A checked index entry with `$FILE_NAME` as key.
pub(super) struct IndexEntry {
    pub cand: Cand,
    pub is_dir: bool,
    /// DOS name only (8.3): a Win32 name of the same file takes precedence.
    pub dos: bool,
    /// Length of the entry in bytes.
    pub len: usize,
}

/// A checked `$FILE_NAME` key of an index entry.
struct Key {
    parent: Ref,
    times: [Option<i64>; 4],
    name: String,
    /// Creation time as FILETIME.
    created: u64,
    is_dir: bool,
    dos: bool,
    /// Length of the key in bytes.
    len: usize,
}

/// Strictly checks `k` as a `$FILE_NAME` key: parent reference, four timestamps in the
/// plausible range, sizes, name length, namespace and the characters of the name.
fn file_name_key(k: &[u8], mft: &Mft) -> Option<Key> {
    let name_len = u8_at(k, 0x40) as usize;
    let ns = u8_at(k, 0x41);
    let len = 0x42 + name_len * 2;
    if name_len == 0 || ns > 3 || len > k.len() {
        return None;
    }
    let parent = split_ref(le64(k, 0));
    if parent.1 == 0
        || parent.0 >= mft.total
        || (parent.0 < 16 && parent.0 != ROOT && parent.0 != super::EXTEND)
    {
        return None;
    }
    let mut times = [None; 4];
    for (i, t) in times.iter_mut().enumerate() {
        let ft = le64(k, 8 + i * 8);
        if !(FT_MIN..FT_MAX).contains(&ft) {
            return None;
        }
        *t = filetime(ft);
    }
    if le64(k, 0x28) > MAX_FILE_SIZE || le64(k, 0x30) > MAX_FILE_SIZE {
        return None;
    }
    let units = utf16_units(sub(k, 0x42, name_len * 2));
    // Win32 and DOS names do not allow these characters; only the POSIX namespace (0) does.
    let reserved = |u: &u16| matches!(*u, 0x22 | 0x2A | 0x3A | 0x3C | 0x3E | 0x3F | 0x7C);
    if (ns != 0 && units.iter().any(reserved)) || (ns == 2 && name_len > 12) {
        return None;
    }
    Some(Key {
        parent,
        times,
        name: clean_name(&units)?,
        created: le64(k, 8),
        is_dir: le32(k, 0x38) & FN_FLAG_DIRECTORY != 0,
        dos: ns == 2,
        len,
    })
}

/// Strictly checks `b` as an index entry of an `$I30` index (header 0x10 bytes, key
/// `$FILE_NAME`). `b` extends to the end of the area in which the entry may lie.
pub(super) fn index_entry(b: &[u8], mft: &Mft) -> Option<IndexEntry> {
    let len = le16(b, 8) as usize;
    let key_len = le16(b, 0x0A) as usize;
    let flags = le32(b, 0x0C);
    // Only the "has subnode" flag; the last entry of a node (flag 2) has no key.
    if flags & !1 != 0 || !len.is_multiple_of(8) || len > b.len() || key_len < 0x44 {
        return None;
    }
    let body = (0x10 + key_len).next_multiple_of(8);
    if len != body + if flags & 1 != 0 { 8 } else { 0 } {
        return None;
    }
    let key = file_name_key(sub(b, 0x10, key_len), mft)?;
    let file = split_ref(le64(b, 0));
    if key.len != key_len || !mft.plausible(file) || key.parent.0 == file.0 {
        return None;
    }
    Some(IndexEntry {
        cand: Cand {
            file,
            parent: key.parent,
            name: key.name,
            times: key.times,
        },
        is_dir: key.is_dir,
        dos: key.dos,
        len,
    })
}

/// A `$FILE_NAME` from the slack whose entry header (file reference, lengths) is overwritten
/// – the normal case for the most recently deleted entry of a node: the end entry moves onto
/// its first 16 bytes. The file is identified only by directory and name.
pub(super) struct Loose {
    parent: Ref,
    name: String,
    times: [Option<i64>; 4],
    /// Creation time as FILETIME.
    created: u64,
}

/// Collects checked index entries per file: a Win32 name replaces a DOS name; at equal rank
/// the entry with the higher `order` wins.
#[derive(Default)]
pub(super) struct Found {
    files: HashMap<Ref, (Cand, bool, u64)>,
}

impl Found {
    pub(super) fn add(&mut self, e: IndexEntry, order: u64, mft: &Mft, names: &mut DirNames) {
        if mft.known(e.cand.file) {
            return;
        }
        if e.is_dir {
            if !e.dos && (names.len() < MAX_NAMES || names.contains_key(&e.cand.file)) {
                names
                    .entry(e.cand.file)
                    .or_insert((e.cand.name, e.cand.parent));
            }
            return;
        }
        match self.files.get(&e.cand.file) {
            Some((_, dos, o)) if (!*dos, *o) >= (!e.dos, order) => {}
            None if self.files.len() >= MAX_NAMES => {}
            _ => {
                self.files.insert(e.cand.file, (e.cand, e.dos, order));
            }
        }
    }

    pub(super) fn into_cands(self) -> Vec<Cand> {
        self.files.into_values().map(|(c, _, _)| c).collect()
    }
}

/// A decoded USN record.
struct UsnRec {
    len: usize,
    file: Ref,
    parent: Ref,
    reason: u32,
    attrs: u32,
    name: String,
}

enum Usn {
    Rec(UsnRec),
    /// Valid record without name (V4), skip `len` bytes.
    Skip(usize),
    Bad,
}

/// Decodes a USN record at position `pos` in `$J`. The USN field of every record is its
/// offset in `$J`; only then does it count.
fn usn_record(b: &[u8], pos: u64) -> Usn {
    let len = le32(b, 0) as usize;
    if len < 0x40 || !len.is_multiple_of(8) || len > USN_MAX_RECORD || len > b.len() {
        return Usn::Bad;
    }
    // V2: 64-bit references, USN at 0x18. V3: 128-bit references (FILE_ID_128, on NTFS the
    // upper half is 0), USN at 0x28. V4 (range tracking): header as V3, without name.
    let (wide, base) = match le16(b, 4) {
        2 => (false, 0x18),
        3 => (true, 0x28),
        4 if le64(b, 0x28) == pos => return Usn::Skip(len),
        _ => return Usn::Bad,
    };
    if le64(b, base) != pos {
        return Usn::Bad;
    }
    let parent_at = if wide { 0x18 } else { 0x10 };
    if wide && (le64(b, 0x10) != 0 || le64(b, 0x20) != 0) {
        return Usn::Bad;
    }
    let name_len = le16(b, base + 0x20) as usize;
    let name_off = le16(b, base + 0x22) as usize;
    let end = name_off + name_len;
    if name_off < base + 0x24
        || !name_len.is_multiple_of(2)
        || end > len
        || len > end.next_multiple_of(8) + 8
    {
        return Usn::Bad;
    }
    let Some(name) = clean_name(&utf16_units(sub(b, name_off, name_len))) else {
        return Usn::Bad;
    };
    Usn::Rec(UsnRec {
        len,
        file: split_ref(le64(b, 8)),
        parent: split_ref(le64(b, parent_at)),
        reason: le32(b, base + 0x10),
        attrs: le32(b, base + 0x1C),
        name,
    })
}

/// Reads the ranges `ranges` (start, end) of `$J` in chunks and passes every valid record
/// to `sink`. `read` fills the buffer from an offset or reports `false`.
fn parse_usn(
    read: &dyn Fn(u64, &mut [u8]) -> bool,
    ranges: &[(u64, u64)],
    sink: &mut dyn FnMut(UsnRec),
) {
    let mut buf = vec![0u8; USN_CHUNK];
    for &(start, end) in ranges {
        let mut pos = start.next_multiple_of(8);
        let (mut buf_start, mut buf_len) = (pos, 0usize);
        while pos.saturating_add(0x40) <= end {
            let need = (end - pos).min(USN_MAX_RECORD as u64) as usize;
            if pos < buf_start || pos + need as u64 > buf_start + buf_len as u64 {
                let n = (end - pos).min(USN_CHUNK as u64) as usize;
                if !read(pos, &mut buf[..n]) {
                    // Skip unreadable chunk.
                    pos = (pos + n as u64).next_multiple_of(8);
                    buf_len = 0;
                    continue;
                }
                (buf_start, buf_len) = (pos, n);
            }
            let at = (pos - buf_start) as usize;
            let b = &buf[at..at + need];
            if le64(b, 0) == 0 {
                // Padding up to the next page (or an empty page).
                pos = (pos / 4096 + 1) * 4096;
                continue;
            }
            match usn_record(b, pos) {
                Usn::Rec(r) => {
                    pos += r.len as u64;
                    sink(r);
                }
                Usn::Skip(n) => pos += n as u64,
                Usn::Bad => pos += 8,
            }
        }
    }
}

impl Ntfs {
    /// Appends the files from `$UsnJrnl:$J`, `$I30` slack and `$LogFile` that are neither in
    /// use nor in the `mft` state.
    pub(super) fn walk_journals(
        &self,
        mft: &Mft,
        live: &mut HashMap<u64, Option<(String, usize)>>,
        src: &Sources,
        out: &mut Vec<(Entry, Loc)>,
    ) -> Result<()> {
        let mut names = DirNames::new();
        let usn = self.scan_usn(&src.usn, mft, &mut names);
        let (i30, loose) = self.scan_i30(&src.dirs, mft, &mut names);
        let log = logfile::scan(self, mft, &mut names);
        let mut res = Resolver {
            mft,
            live,
            names: &names,
            memo: HashMap::new(),
        };
        // Directories with names without reference: there the match by name counts.
        let loose_dirs: HashSet<u64> = loose.iter().map(|l| l.parent.0).collect();
        let mut used = mft.names_in(&loose_dirs);
        let mut push = |state: &str,
                        disc: Option<&str>,
                        path: &str,
                        times: [Option<i64>; 4],
                        rec: Option<u64>| {
            let mut e = Entry::deleted_in(state, disc, path, 0);
            [e.btime, e.mtime, e.ctime, e.atime] = times;
            e.inode = rec.map(|r| r.to_string());
            out.push((
                e,
                Loc {
                    rec: rec.unwrap_or(0),
                    stream: String::new(),
                    del: Some(DelStream {
                        ok: false,
                        offset: None,
                    }),
                    slack: false,
                },
            ));
            check_count(out.len(), FMT)
        };
        let mut seen: HashSet<Ref> = HashSet::new();
        let mut taken_i30: HashSet<String> = HashSet::new();
        for (state, mut cands) in [(STATE_USN, usn), (STATE_I30, i30), (STATE_LOGFILE, log)] {
            cands.sort_by_key(|c| c.file);
            let mut taken: HashSet<String> = HashSet::new();
            for c in cands {
                if !seen.insert(c.file) {
                    continue;
                }
                let path = join(&res.dir(c.parent), &c.name);
                // A further file with the same name: its reference (record-sequence) goes into
                // the state (`[deleted]/usn#83-41/…`), the path stays the original one.
                let mut disc = None;
                let mut slot = path.clone();
                if taken.contains(&slot) {
                    let d = format!("{}-{}", c.file.0, c.file.1);
                    slot = format!("{path}{}{d}", crate::STATE_DISC);
                    if taken.contains(&slot) {
                        continue;
                    }
                    disc = Some(d);
                }
                taken.insert(slot);
                if loose_dirs.contains(&c.parent.0) {
                    used.insert((c.parent.0, c.name.to_lowercase()));
                }
                push(state, disc.as_deref(), &path, c.times, Some(c.file.0))?;
            }
            if state == STATE_I30 {
                taken_i30 = taken;
            }
        }
        // Names without reference: only if no in-use file, no free one (`mft` state) and no
        // file from the journals in the same directory has that name – otherwise it would be
        // an old copy of the entry of one of these files. If an MFT entry carries the same
        // creation time (to 100 ns), it is the former name of a renamed or moved file that
        // still exists or is in the `mft` state.
        let created = mft.created(!loose.is_empty());
        let mut loose = loose;
        loose.sort_by(|a, b| (a.parent, &a.name).cmp(&(b.parent, &b.name)));
        for l in loose {
            if created.contains(&l.created) || !used.insert((l.parent.0, l.name.to_lowercase())) {
                continue;
            }
            let path = join(&res.dir(l.parent), &l.name);
            if taken_i30.insert(path.clone()) {
                push(STATE_I30, None, &path, l.times, None)?;
            }
        }
        Ok(())
    }

    /// Deleted files according to `$UsnJrnl:$J`; directory names go to `names`.
    fn scan_usn(&self, j: &[Attr], mft: &Mft, names: &mut DirNames) -> Vec<Cand> {
        let mut del: HashMap<Ref, Cand> = HashMap::new();
        let mut sink = |r: UsnRec| {
            if !mft.plausible(r.file) {
                return;
            }
            if r.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                // The most recent record carries the last name of the directory.
                if names.len() < MAX_NAMES || names.contains_key(&r.file) {
                    names.insert(r.file, (r.name, r.parent));
                }
            } else if r.reason & USN_REASON_FILE_DELETE != 0
                && !mft.known(r.file)
                && (del.len() < MAX_NAMES || del.contains_key(&r.file))
            {
                del.insert(
                    r.file,
                    Cand {
                        file: r.file,
                        parent: r.parent,
                        name: r.name,
                        times: [None; 4],
                    },
                );
            }
        };
        if let Some(v) = j.iter().find_map(|a| a.resident.as_deref()) {
            let read = |pos: u64, buf: &mut [u8]| {
                let s = sub(v, pos as usize, buf.len());
                s.len() == buf.len() && {
                    buf.copy_from_slice(s);
                    true
                }
            };
            parse_usn(&read, &[(0, v.len() as u64)], &mut sink);
        } else if let Some(first) = j.iter().find(|a| a.lowest_vcn == 0)
            && let Ok(runs) = self.cluster_runs(j)
            && let Ok(rd) = self.nonresident(j)
        {
            // Only allocated runs within the valid length; adjacent ones are merged.
            let valid = first.init_size.min(first.data_size).min(MAX_FILE_SIZE);
            let mut ranges: Vec<(u64, u64)> = Vec::new();
            for (vcn, len, lcn) in runs {
                let (Some(start), Some(bytes)) =
                    (vcn.checked_mul(self.cluster), len.checked_mul(self.cluster))
                else {
                    break;
                };
                let end = start.saturating_add(bytes).min(valid);
                if lcn.is_none() || start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some(last) if last.1 == start => last.1 = end,
                    _ => ranges.push((start, end)),
                }
            }
            // Upper limit: keep the most recent bytes (the journal grows towards the end).
            let mut budget = MAX_USN_BYTES;
            let mut keep = Vec::new();
            for &(start, end) in ranges.iter().rev() {
                if budget == 0 {
                    break;
                }
                let take = (end - start).min(budget);
                budget -= take;
                // Round up to the next page boundary inside the range: a record is sure to
                // start there.
                keep.push(((end - take).next_multiple_of(4096).min(end), end));
            }
            keep.reverse();
            let read = |pos: u64, buf: &mut [u8]| rd.read_exact_at(pos, buf).is_ok();
            parse_usn(&read, &keep, &mut sink);
        }
        del.into_values().collect()
    }

    /// `$FILE_NAME` entries in the slack of the `$I30` index blocks.
    fn scan_i30(
        &self,
        dirs: &[DirIndex],
        mft: &Mft,
        names: &mut DirNames,
    ) -> (Vec<Cand>, Vec<Loose>) {
        let mut found = Found::default();
        let mut loose = Vec::new();
        for d in dirs {
            let Ok(rd) = self.nonresident(&d.alloc) else {
                continue;
            };
            let blocks = rd.size().min(MAX_I30_DIR_BYTES) / d.block as u64;
            let bitmap = self.index_bitmap(d, blocks);
            let mut buf = vec![0u8; d.block];
            for i in 0..blocks {
                if rd.read_exact_at(i * d.block as u64, &mut buf).is_err() {
                    continue;
                }
                if fixup_in_place(&mut buf, b"INDX").is_err() {
                    continue;
                }
                let b = &buf[..];
                // Without a readable bitmap every block counts as in use (only the slack counts).
                let in_use = !d.free
                    && bitmap
                        .as_ref()
                        .is_none_or(|bm| u8_at(bm, (i / 8) as usize) >> (i % 8) & 1 != 0);
                let Some((start, end)) = slack_range(b, in_use) else {
                    continue;
                };
                // The parent reference must be this directory (for a free entry also
                // with the sequence number before release).
                let here = |(prec, pseq): Ref| {
                    prec == d.rec && (pseq == d.seq || (d.free && next_seq(pseq) == d.seq))
                };
                let mut p = start;
                while p + 0x48 <= end {
                    if let Some(e) = index_entry(&b[p..end], mft) {
                        p += e.len;
                        if here(e.cand.parent) {
                            found.add(e, 0, mft, names);
                        }
                    } else if let Some(k) = file_name_key(&b[p..end], mft)
                        && here(k.parent)
                    {
                        // Key without a usable entry header. Directories and pure DOS names
                        // (second name of a file) cannot be assigned without reference.
                        p += k.len.next_multiple_of(8);
                        if !k.is_dir && !k.dos && loose.len() < MAX_NAMES {
                            loose.push(Loose {
                                parent: k.parent,
                                name: k.name,
                                times: k.times,
                                created: k.created,
                            });
                        }
                    } else {
                        p += 8;
                    }
                }
            }
        }
        (found.into_cands(), loose)
    }

    /// `$BITMAP` of the `$I30` index: bit i set = index block i in use.
    fn index_bitmap(&self, d: &DirIndex, blocks: u64) -> Option<Vec<u8>> {
        if let Some(v) = d.bitmap.iter().find_map(|a| a.resident.as_ref()) {
            return Some(v.clone());
        }
        let rd = self.nonresident(&d.bitmap).ok()?;
        let n = rd.size().min(blocks.div_ceil(8));
        let mut v = vec![0u8; usize::try_from(n).ok()?];
        rd.read_exact_at(0, &mut v).ok()?;
        Some(v)
    }
}

/// Area of an index block (after fixup) in which old entries can be found: for an in-use
/// block after the last valid entry, otherwise the whole entry area.
fn slack_range(b: &[u8], in_use: bool) -> Option<(usize, usize)> {
    // Node header at 0x18: offset of the entries, used and allocated length (relative to 0x18).
    let first = 0x18usize.checked_add(le32(b, 0x18) as usize)?;
    let end = 0x18usize
        .checked_add(le32(b, 0x20) as usize)
        .filter(|e| *e <= b.len())
        .unwrap_or(b.len());
    let usa_end = le16(b, 4) as usize + le16(b, 6) as usize * 2;
    if first % 8 != 0 || first < usa_end.max(0x28) || first >= end {
        return None;
    }
    if !in_use {
        return Some((first, end));
    }
    // Walk valid entries up to the end entry (flag 2).
    let mut p = first;
    loop {
        let len = le16(b, p + 8) as usize;
        if len < 0x10 || !len.is_multiple_of(8) || p + len > end {
            // Chain damaged: fall back to the used length from the header.
            let used = 0x18usize.checked_add(le32(b, 0x1C) as usize)?;
            return (used % 8 == 0 && used >= first && used <= end).then_some((used, end));
        }
        let last = le16(b, p + 0x0C) & 2 != 0;
        p += len;
        if last {
            return Some((p, end));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn usn_v2(pos: u64, file: u64, parent: u64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
        let n: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (0x3C + n.len()).next_multiple_of(8);
        let mut b = vec![0u8; len];
        b[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        b[4..6].copy_from_slice(&2u16.to_le_bytes());
        b[8..16].copy_from_slice(&file.to_le_bytes());
        b[16..24].copy_from_slice(&parent.to_le_bytes());
        b[0x18..0x20].copy_from_slice(&pos.to_le_bytes());
        b[0x28..0x2C].copy_from_slice(&reason.to_le_bytes());
        b[0x34..0x38].copy_from_slice(&attrs.to_le_bytes());
        b[0x38..0x3A].copy_from_slice(&(n.len() as u16).to_le_bytes());
        b[0x3A..0x3C].copy_from_slice(&0x3Cu16.to_le_bytes());
        b[0x3C..0x3C + n.len()].copy_from_slice(&n);
        b
    }

    fn collect(j: &[u8], ranges: &[(u64, u64)]) -> Vec<(u64, String, u32)> {
        let read = |pos: u64, buf: &mut [u8]| {
            let s = sub(j, pos as usize, buf.len());
            s.len() == buf.len() && {
                buf.copy_from_slice(s);
                true
            }
        };
        let mut out = Vec::new();
        parse_usn(&read, ranges, &mut |r| {
            out.push((r.file.0, r.name, r.reason))
        });
        out
    }

    /// Records across chunk and page boundaries, padding, garbage and a record with a wrong USN.
    #[test]
    fn usn_parsing_across_chunks() {
        let mut j = vec![0u8; 3 * USN_CHUNK];
        let mut want = Vec::new();
        let mut put = |j: &mut Vec<u8>, pos: usize, file: u64, good: bool| {
            let usn = if good { pos as u64 } else { pos as u64 + 8 };
            let r = usn_v2(
                usn,
                file | 3 << 48,
                5 | 5 << 48,
                0x8000_0200,
                0x20,
                "gelöscht.txt",
            );
            j[pos..pos + r.len()].copy_from_slice(&r);
            if good {
                want.push((file, "gelöscht.txt".to_string(), 0x8000_0200));
            }
            pos + r.len()
        };
        // Start (sparse) stays empty; records from 1 MiB, two directly after each other.
        let p = put(&mut j, USN_CHUNK, 100, true);
        put(&mut j, p, 101, true);
        // Contiguous sequence whose last record extends past the boundary of the first read chunk.
        let mut p = 2 * USN_CHUNK - 4096;
        let mut file = 200;
        while p < 2 * USN_CHUNK {
            p = put(&mut j, p, file, true);
            file += 1;
        }
        assert!(p > 2 * USN_CHUNK && p < 2 * USN_CHUNK + 4096);
        // Wrong USN field: no record.
        put(&mut j, 2 * USN_CHUNK + 4096, 103, false);
        // Garbage before a valid record in the same page.
        j[2 * USN_CHUNK + 8192..2 * USN_CHUNK + 8200].copy_from_slice(&[0xFF; 8]);
        put(&mut j, 2 * USN_CHUNK + 8200, 104, true);
        let got = collect(&j, &[(USN_CHUNK as u64, j.len() as u64)]);
        assert_eq!(got, want);
        // Truncated range: the last record no longer fits.
        let got = collect(&j, &[(USN_CHUNK as u64, 2 * USN_CHUNK as u64 + 8210)]);
        assert_eq!(got.len(), want.len() - 1);
    }

    #[test]
    fn usn_v3_and_v4() {
        // V3: 128-bit references, name from 0x4C.
        let name: Vec<u8> = "a.txt".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (0x4C + name.len()).next_multiple_of(8);
        let mut b = vec![0u8; len];
        b[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        b[4..6].copy_from_slice(&3u16.to_le_bytes());
        b[8..16].copy_from_slice(&(77u64 | 9 << 48).to_le_bytes());
        b[0x18..0x20].copy_from_slice(&(40u64 | 2 << 48).to_le_bytes());
        b[0x28..0x30].copy_from_slice(&4096u64.to_le_bytes());
        b[0x38..0x3C].copy_from_slice(&0x200u32.to_le_bytes());
        b[0x48..0x4A].copy_from_slice(&(name.len() as u16).to_le_bytes());
        b[0x4A..0x4C].copy_from_slice(&0x4Cu16.to_le_bytes());
        b[0x4C..0x4C + name.len()].copy_from_slice(&name);
        let Usn::Rec(r) = usn_record(&b, 4096) else {
            panic!("V3 not recognised");
        };
        assert_eq!(
            (r.file, r.parent, r.name.as_str()),
            ((77, 9), (40, 2), "a.txt")
        );
        assert!(matches!(usn_record(&b, 4104), Usn::Bad));
        // Upper half of the 128-bit reference set: not an NTFS record.
        let mut bad = b.clone();
        bad[0x10] = 1;
        assert!(matches!(usn_record(&bad, 4096), Usn::Bad));
        // V4 is skipped by its length.
        let mut v4 = vec![0u8; 0x50];
        v4[0..4].copy_from_slice(&0x50u32.to_le_bytes());
        v4[4..6].copy_from_slice(&4u16.to_le_bytes());
        v4[0x28..0x30].copy_from_slice(&8192u64.to_le_bytes());
        assert!(matches!(usn_record(&v4, 8192), Usn::Skip(0x50)));
        assert!(matches!(usn_record(&v4, 0), Usn::Bad));
    }

    #[test]
    fn index_entry_plausibility() {
        let nodes = HashMap::new();
        let dead = HashMap::new();
        let mft = Mft {
            nodes: &nodes,
            dead: &dead,
            total: 1000,
        };
        let name: Vec<u8> = "report.docx"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let key = 0x42 + name.len();
        let len = (0x10 + key).next_multiple_of(8);
        let mut b = vec![0u8; len + 16];
        b[0..8].copy_from_slice(&(70u64 | 4 << 48).to_le_bytes());
        b[8..10].copy_from_slice(&(len as u16).to_le_bytes());
        b[0x0A..0x0C].copy_from_slice(&(key as u16).to_le_bytes());
        b[0x10..0x18].copy_from_slice(&(64u64 | 1 << 48).to_le_bytes());
        let ft = (1_600_000_000u64 + 11_644_473_600) * 10_000_000;
        for i in 0..4 {
            b[0x18 + i * 8..0x20 + i * 8]
                .copy_from_slice(&(ft + i as u64 * 10_000_000).to_le_bytes());
        }
        b[0x40..0x48].copy_from_slice(&1234u64.to_le_bytes());
        b[0x50] = 11;
        b[0x51] = 1;
        b[0x52..0x52 + name.len()].copy_from_slice(&name);
        let e = index_entry(&b, &mft).unwrap();
        assert_eq!((e.cand.file, e.cand.parent, e.len), ((70, 4), (64, 1), len));
        assert_eq!(e.cand.name, "report.docx");
        assert_eq!(e.cand.times[1], Some(1_600_000_001));
        assert!(!e.is_dir && !e.dos);
        // Every single deviation discards the entry.
        let broken = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut x = b.clone();
            f(&mut x);
            index_entry(&x, &mft).is_none()
        };
        assert!(broken(&|x| x[8] += 8)); // entry length
        assert!(broken(&|x| x[0x0A] += 2)); // key length
        assert!(broken(&|x| x[0x0C] = 2)); // end entry
        assert!(broken(&|x| x[0x51] = 4)); // namespace
        assert!(broken(&|x| x[0x1F] = 0xFF)); // timestamp out of range
        assert!(broken(&|x| x[0x28..0x30].fill(0))); // timestamp 0
        assert!(broken(&|x| x[0x52] = 0x3A)); // `:` in the Win32 name
        assert!(broken(&|x| x[0x54] = 1)); // control character
        assert!(broken(
            &|x| x[0..8].copy_from_slice(&(5000u64 | 4 << 48).to_le_bytes())
        )); // outside the MFT
        assert!(broken(&|x| x[6] = 0)); // sequence number 0
        assert!(index_entry(&b[..len - 8], &mft).is_none());
    }

    #[test]
    fn slack_starts_after_end_entry() {
        let mut b = vec![0u8; 4096];
        b[0..4].copy_from_slice(b"INDX");
        b[4..6].copy_from_slice(&0x28u16.to_le_bytes());
        b[6..8].copy_from_slice(&9u16.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&0x28u32.to_le_bytes()); // entries from 0x40
        b[0x1C..0x20].copy_from_slice(&(0x28u32 + 0x60 + 0x10).to_le_bytes());
        b[0x20..0x24].copy_from_slice(&(4096u32 - 0x18).to_le_bytes());
        b[0x48..0x4A].copy_from_slice(&0x60u16.to_le_bytes()); // one entry
        b[0xA8..0xAA].copy_from_slice(&0x10u16.to_le_bytes()); // end entry
        b[0xAC] = 2;
        assert_eq!(slack_range(&b, true), Some((0xB0, 4096)));
        assert_eq!(slack_range(&b, false), Some((0x40, 4096)));
        // Chain damaged: used length from the header.
        b[0x48] = 0x61;
        assert_eq!(slack_range(&b, true), Some((0xB0, 4096)));
        b[0x1C] = 0xFF;
        b[0x1D] = 0xFF;
        assert_eq!(slack_range(&b, true), None);
    }
}
