//! Windows registry hives (regf), read-only, ADR 0039. Own implementation based on the
//! public format description (libyal "Windows NT Registry File (REGF) format").
//!
//! Layout: base block (4 KiB, `regf`, offset of the root key at 36), then hive bins
//! (`hbin`) with cells (`i32` size, negative = allocated). Offsets count from the end of the
//! base block. Keys (`nk`): last-modified time, subkey list (`lf`/`lh`/`li`/`ri`), value list;
//! values (`vk`): name, type, data (up to 4 bytes in the offset field, large values as `db`
//! segments).
//!
//! Transaction logs (`.LOG1`/`.LOG2`, format from Windows 8.1): [`recover`] replays the entries
//! (`HvLE`, checked via their Marvin32 hashes) in order, starting at the hive's sequence number.
//! The older log format (Windows 7, `DIRT`) and deleted keys in free space are not evaluated.
//! Broken cells are skipped.

use crate::bytes::{le16, le32, le64, utf16le as utf16, utf16le_z as utf16_text};
use std::collections::HashSet;

const BASE: usize = 4096;
const MAX_DEPTH: usize = 64;
const MAX_VALUE: usize = 16 << 20;
/// Maximum number of subkeys of a key.
const MAX_SUBKEYS: usize = 1 << 20;

/// Is this a registry hive?
pub fn is_regf(head: &[u8]) -> bool {
    head.starts_with(b"regf")
}

/// Data of a value.
#[derive(Debug, Clone, PartialEq)]
pub enum RegData {
    Text(String),
    Multi(Vec<String>),
    Int(i64),
    Bytes(Vec<u8>),
}

/// A value.
#[derive(Debug, Clone, PartialEq)]
pub struct RegValue {
    /// Name; the default value has an empty name.
    pub name: String,
    pub ty: u32,
    pub data: RegData,
    /// Raw data (also for text types, for binary evaluation).
    pub raw: Vec<u8>,
}

/// A key with its path (without the root key's name, separator `\`).
#[derive(Debug, Clone, PartialEq)]
pub struct RegKey {
    pub path: String,
    pub name: String,
    /// Last modification (FILETIME).
    pub last_written: u64,
    pub values: Vec<RegValue>,
    pub class_name: Option<String>,
}

/// Name of the type (`REG_SZ` …).
pub fn type_name(ty: u32) -> &'static str {
    match ty {
        0 => "REG_NONE",
        1 => "REG_SZ",
        2 => "REG_EXPAND_SZ",
        3 => "REG_BINARY",
        4 => "REG_DWORD",
        5 => "REG_DWORD_BIG_ENDIAN",
        6 => "REG_LINK",
        7 => "REG_MULTI_SZ",
        8 => "REG_RESOURCE_LIST",
        9 => "REG_FULL_RESOURCE_DESCRIPTOR",
        10 => "REG_RESOURCE_REQUIREMENTS_LIST",
        11 => "REG_QWORD",
        _ => "REG_UNKNOWN",
    }
}

/// What a walk ([`Hive::walk_where`]) could not read although the hive refers to it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Damage {
    /// Keys or lists of subkeys: with them everything below is missing.
    pub keys: usize,
    /// Values of the keys asked for.
    pub values: usize,
}

pub struct Hive<'a> {
    b: &'a [u8],
    root: u32,
    /// Base block: sequence numbers differ → hive not written cleanly.
    pub dirty: bool,
    pub last_written: u64,
}

impl<'a> Hive<'a> {
    pub fn open(b: &'a [u8]) -> Option<Hive<'a>> {
        if !is_regf(b) || b.len() < BASE + 32 {
            return None;
        }
        Some(Hive {
            b,
            root: le32(b, 36)?,
            dirty: le32(b, 4) != le32(b, 8),
            last_written: le64(b, 12).unwrap_or(0),
        })
    }

    /// Data of an allocated cell (without the size field).
    fn cell(&self, off: u32) -> Option<&'a [u8]> {
        let o = BASE.checked_add(off as usize)?;
        let size = le32(self.b, o)? as i32;
        if size >= 0 {
            return None; // free
        }
        let len = size.unsigned_abs() as usize;
        if len < 4 {
            return None;
        }
        self.b.get(o + 4..o + len)
    }

    fn subkeys(&self, list: u32, out: &mut Vec<u32>, depth: usize, lists: &mut HashSet<u32>) {
        // Index lists (`ri`) that point to themselves or repeatedly to the same list would
        // otherwise be read an exponential number of times.
        if depth > 8 || list == u32::MAX || out.len() > MAX_SUBKEYS || !lists.insert(list) {
            return;
        }
        let Some(c) = self.cell(list) else { return };
        let n = usize::from(le16(c, 2).unwrap_or(0));
        match c.get(..2) {
            Some(b"lf") | Some(b"lh") => {
                for i in 0..n {
                    if let Some(o) = le32(c, 4 + 8 * i) {
                        out.push(o);
                    }
                }
            }
            Some(b"li") => {
                for i in 0..n {
                    if let Some(o) = le32(c, 4 + 4 * i) {
                        out.push(o);
                    }
                }
            }
            Some(b"ri") => {
                for i in 0..n {
                    if let Some(o) = le32(c, 4 + 4 * i) {
                        self.subkeys(o, out, depth + 1, lists);
                    }
                }
            }
            _ => {}
        }
    }

    fn value(&self, off: u32) -> Option<RegValue> {
        let c = self.cell(off)?;
        if c.get(..2)? != b"vk" {
            return None;
        }
        let nlen = usize::from(le16(c, 2)?);
        let size_raw = le32(c, 4)?;
        let data_off = le32(c, 8)?;
        let ty = le32(c, 12)?;
        let flags = le16(c, 16)?;
        let nb = c.get(20..20 + nlen)?;
        let name = if flags & 1 != 0 {
            nb.iter().map(|&x| char::from(x)).collect()
        } else {
            utf16(nb)
        };
        let resident = size_raw & 0x8000_0000 != 0;
        let size = (size_raw & 0x7FFF_FFFF) as usize;
        let raw: Vec<u8> = if resident {
            data_off.to_le_bytes()[..size.min(4)].to_vec()
        } else if size == 0 {
            Vec::new()
        } else if size > MAX_VALUE {
            return None;
        } else {
            let d = self.cell(data_off)?;
            if d.starts_with(b"db") && size > 16344 {
                // Large data: list of segments.
                let n = usize::from(le16(d, 2)?);
                let list = self.cell(le32(d, 4)?)?;
                let mut v = Vec::with_capacity(size);
                for i in 0..n {
                    let seg = self.cell(le32(list, 4 * i)?)?;
                    let take = (size - v.len()).min(seg.len()).min(16344);
                    v.extend_from_slice(&seg[..take]);
                    if v.len() >= size {
                        break;
                    }
                }
                v
            } else {
                d.get(..size.min(d.len()))?.to_vec()
            }
        };
        let data = match ty {
            1 | 2 | 6 => RegData::Text(utf16_text(&raw)),
            7 => RegData::Multi(
                utf16(&raw)
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
            ),
            4 if raw.len() >= 4 => RegData::Int(i64::from(le32(&raw, 0)?)),
            5 if raw.len() >= 4 => RegData::Int(i64::from(u32::from_be_bytes([
                raw[0], raw[1], raw[2], raw[3],
            ]))),
            11 if raw.len() >= 8 => RegData::Int(le64(&raw, 0)? as i64),
            _ => RegData::Bytes(raw.clone()),
        };
        Some(RegValue {
            name,
            ty,
            data,
            raw,
        })
    }

    /// Visits all keys (depth-first, subkeys in list order).
    pub fn walk(&self, f: &mut dyn FnMut(&RegKey)) -> Damage {
        self.walk_where(&mut |_| true, f)
    }

    /// Like [`Hive::walk`], but `f` only sees keys whose path `want` accepts – and values are read
    /// only for those. Most consumers want a handful of keys; decoding the values of all others
    /// (hundreds of thousands in the SOFTWARE hive) just to discard them was most of the work.
    /// Accordingly, the value-byte budget only counts values that were read.
    pub fn walk_where(
        &self,
        want: &mut dyn FnMut(&str) -> bool,
        f: &mut dyn FnMut(&RegKey),
    ) -> Damage {
        self.walk_from(MAX_DEPTH, want, f)
    }

    fn walk_from(
        &self,
        max_depth: usize,
        want: &mut dyn FnMut(&str) -> bool,
        f: &mut dyn FnMut(&RegKey),
    ) -> Damage {
        // Visited keys and total value-byte budget: many references to the same large cell must not
        // cost a multiple of the hive in memory and time.
        let budget = self.b.len().saturating_mul(4).saturating_add(64 << 20);
        let mut st = Walk {
            seen: HashSet::new(),
            budget,
            max_depth,
            want,
            damage: Damage::default(),
        };
        self.walk_key(self.root, String::new(), true, 0, &mut st, f);
        st.damage
    }

    fn walk_key(
        &self,
        off: u32,
        parent: String,
        is_root: bool,
        depth: usize,
        st: &mut Walk<'_>,
        f: &mut dyn FnMut(&RegKey),
    ) {
        if depth > st.max_depth || !st.seen.insert(off) {
            return;
        }
        let Some(c) = self.cell(off).filter(|c| c.starts_with(b"nk")) else {
            st.damage.keys += 1;
            return;
        };
        let flags = le16(c, 2).unwrap_or(0);
        let last_written = le64(c, 4).unwrap_or(0);
        let n_sub = le32(c, 20).unwrap_or(0);
        let sub_list = le32(c, 28).unwrap_or(u32::MAX);
        let n_val = le32(c, 36).unwrap_or(0) as usize;
        let val_list = le32(c, 40).unwrap_or(u32::MAX);
        let class_off = le32(c, 48).unwrap_or(u32::MAX);
        let nlen = usize::from(le16(c, 72).unwrap_or(0));
        let clen = usize::from(le16(c, 74).unwrap_or(0));
        let nb = c.get(76..76 + nlen).unwrap_or(&[]);
        let name: String = if flags & 0x20 != 0 {
            nb.iter().map(|&x| char::from(x)).collect()
        } else {
            utf16(nb)
        };
        let path = if is_root {
            String::new()
        } else if parent.is_empty() {
            name.clone()
        } else {
            format!("{parent}\\{name}")
        };
        let wanted = !is_root && (st.want)(&path);
        let mut values = Vec::new();
        if wanted && n_val > 0 {
            let list = self.cell(val_list).filter(|_| n_val < 1 << 20);
            for i in 0..list.map_or(0, |_| n_val) {
                if st.budget == 0 {
                    break;
                }
                if let Some(v) = list
                    .and_then(|vl| le32(vl, 4 * i))
                    .and_then(|o| self.value(o))
                {
                    st.budget = st.budget.saturating_sub(v.raw.len().max(1));
                    values.push(v);
                }
            }
            // A count of a million is itself the damage.
            st.damage.values += n_val.min(1 << 20) - values.len();
        }
        if wanted {
            let class_name = (clen > 0 && class_off != u32::MAX)
                .then(|| self.cell(class_off).and_then(|c| c.get(..clen)).map(utf16))
                .flatten();
            f(&RegKey {
                path: path.clone(),
                name,
                last_written,
                values,
                class_name,
            });
        }
        if n_sub > 0 && depth < st.max_depth {
            let mut subs = Vec::new();
            self.subkeys(sub_list, &mut subs, 0, &mut HashSet::new());
            st.damage.keys += usize::from(subs.is_empty());
            for s in subs {
                self.walk_key(s, path.clone(), false, depth + 1, st, f);
            }
        }
    }

    /// Value `Current` from `Select` (SYSTEM hive): number of the current ControlSet.
    pub fn current_control_set(&self) -> Option<u32> {
        let mut cur = None;
        // `Select` lies directly below the root: do not walk the whole hive.
        self.walk_from(1, &mut |path| path == "Select", &mut |k| {
            if k.path == "Select"
                && let Some(RegValue {
                    data: RegData::Int(n),
                    ..
                }) = k.values.iter().find(|v| v.name == "Current")
            {
                cur = Some(*n as u32);
            }
        });
        cur
    }
}

/// State of one walk ([`Hive::walk_where`]).
struct Walk<'w> {
    /// Visited keys (cycles).
    seen: HashSet<u32>,
    /// Remaining value bytes.
    budget: usize,
    max_depth: usize,
    damage: Damage,
    want: &'w mut dyn FnMut(&str) -> bool,
}

const MARVIN_SEED: u64 = 0x82EF_4D88_7A4E_55C5;

/// Marvin32 (hash of the registry log entries); the registry stores the full 64-bit state
/// (`hi << 32 | lo`).
fn marvin32(data: &[u8]) -> u64 {
    let mut lo = MARVIN_SEED as u32;
    let mut hi = (MARVIN_SEED >> 32) as u32;
    let block = |lo: &mut u32, hi: &mut u32| {
        *hi ^= *lo;
        *lo = lo.rotate_left(20);
        *lo = lo.wrapping_add(*hi);
        *hi = hi.rotate_left(9);
        *hi ^= *lo;
        *lo = lo.rotate_left(27);
        *lo = lo.wrapping_add(*hi);
        *hi = hi.rotate_left(19);
    };
    let words = data.as_chunks::<4>();
    for w in words.0 {
        lo = lo.wrapping_add(u32::from_le_bytes(*w));
        block(&mut lo, &mut hi);
    }
    let rest = words.1;
    let mut fin: u32 = 0x80;
    for &b in rest.iter().rev() {
        fin = (fin << 8) | u32::from(b);
    }
    lo = lo.wrapping_add(fin);
    block(&mut lo, &mut hi);
    block(&mut lo, &mut hi);
    (u64::from(hi) << 32) | u64::from(lo)
}

/// A valid log entry: sequence number, size of the hive bins afterwards, pages (offset, data).
struct LogEntry<'a> {
    seq: u32,
    bins: u32,
    pages: Vec<(usize, &'a [u8])>,
}

fn log_entries(log: &[u8]) -> Vec<LogEntry<'_>> {
    let mut out = Vec::new();
    let mut p = 512;
    while p + 40 <= log.len() && log.get(p..p + 4) == Some(b"HvLE") {
        let size = le32(log, p + 4).unwrap_or(0) as usize;
        if size < 40 || !size.is_multiple_of(512) || p + size > log.len() {
            break;
        }
        let e = &log[p..p + size];
        let ok = le64(e, 24) == Some(marvin32(&e[40..])) && le64(e, 32) == Some(marvin32(&e[..32]));
        if !ok {
            break;
        }
        let n = le32(e, 20).unwrap_or(0) as usize;
        let mut data = 40 + 8 * n;
        // The count comes from the file: at most as many as references fit into the entry
        // (otherwise an entry with count 0xFFFFFFFF reserved ~100 GiB and killed the process).
        let mut pages = Vec::with_capacity(n.min(size / 8));
        for i in 0..n {
            let off = le32(e, 40 + 8 * i).unwrap_or(0) as usize;
            let len = le32(e, 44 + 8 * i).unwrap_or(0) as usize;
            let Some(d) = e.get(data..data + len) else {
                break;
            };
            pages.push((off, d));
            data += len;
        }
        out.push(LogEntry {
            seq: le32(e, 12).unwrap_or(0),
            bins: le32(e, 16).unwrap_or(0),
            pages,
        });
        p += size;
    }
    out
}

/// Result of [`recover_checked`]: the recovered hive (if anything was replayed) and notes on
/// log entries that were deliberately not replayed.
#[derive(Debug, Default)]
pub struct Recovery {
    /// Recovered hive and number of replayed entries; `None` without replayed entries.
    pub result: Option<(Vec<u8>, usize)>,
    /// Why entries were skipped (sequence number gap at the start or in the middle).
    pub warnings: Vec<String>,
}

/// Replays the transaction logs into a hive. Returns the recovered hive and the number of
/// replayed entries; `None` without matching entries. Like [`recover_checked`] without the
/// warnings.
pub fn recover(primary: &[u8], logs: &[&[u8]]) -> Option<(Vec<u8>, usize)> {
    recover_checked(primary, logs).result
}

/// Replays the transaction logs into a hive, in sequence order starting exactly at the
/// hive's secondary sequence number. A gap – also before the first entry – stops the replay:
/// applying an entry whose predecessors are missing would produce a hive state that never
/// existed. Each stop is reported in [`Recovery::warnings`].
pub fn recover_checked(primary: &[u8], logs: &[&[u8]]) -> Recovery {
    let mut rec = Recovery::default();
    if !is_regf(primary) || primary.len() < BASE {
        return rec;
    }
    let Some(start) = le32(primary, 8) else {
        return rec;
    };
    let mut entries: Vec<LogEntry> = logs.iter().flat_map(|l| log_entries(l)).collect();
    entries.sort_by_key(|e| e.seq);
    entries.dedup_by_key(|e| e.seq);
    let mut out = primary.to_vec();
    let mut expect = start;
    let mut applied = 0;
    for e in entries.iter().filter(|e| e.seq >= start) {
        if e.seq != expect {
            rec.warnings.push(format!(
                "registry log: sequence gap (expected {expect}, found {}); \
                 {} entries replayed, the rest not",
                e.seq, applied
            ));
            break;
        }
        let need = BASE + e.bins as usize;
        if need > 1 << 31 {
            break;
        }
        if out.len() < need {
            out.resize(need, 0);
        }
        for (off, d) in &e.pages {
            let at = BASE + off;
            if let Some(dst) = out.get_mut(at..at + d.len()) {
                dst.copy_from_slice(d);
            }
        }
        out[40..44].copy_from_slice(&e.bins.to_le_bytes());
        out[4..8].copy_from_slice(&e.seq.to_le_bytes());
        out[8..12].copy_from_slice(&e.seq.to_le_bytes());
        expect = e.seq.wrapping_add(1);
        applied += 1;
    }
    rec.result = (applied > 0).then_some((out, applied));
    rec
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_does_not_panic() {
        let mut d = vec![0u8; 8192];
        d[..4].copy_from_slice(b"regf");
        d[36..40].copy_from_slice(&32u32.to_le_bytes());
        for (i, x) in d[4096..].iter_mut().enumerate() {
            *x = (i.wrapping_mul(2_654_435_761) >> 9) as u8;
        }
        if let Some(h) = Hive::open(&d) {
            h.walk(&mut |_| {});
        }
    }

    /// A key and a value that cannot be read are counted; the rest of the hive still comes.
    #[test]
    fn unreadable_cells_are_counted() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../catalog/fixtures/Microsoft.Windows.Registry/seed/Users/quorvin/NTUSER.DAT",
        );
        let d = std::fs::read(p).expect("fixture");
        let count = |d: &[u8]| {
            let (mut keys, mut values) = (0, 0);
            let damage = Hive::open(d).expect("hive").walk(&mut |k| {
                keys += 1;
                values += k.values.len();
            });
            (keys, values, damage)
        };
        let (keys, values, damage) = count(&d);
        assert_eq!(damage, Damage::default());
        let find = |sig: &[u8], nth: usize| {
            (BASE + 32..d.len() - 8)
                .step_by(8)
                .filter(|&i| d[i + 4..].starts_with(sig) && (le32(&d, i).unwrap_or(0) as i32) < 0)
                .nth(nth)
                .expect("cell")
        };
        let mut v = d.clone();
        v[find(b"vk", 0) + 4] = 0;
        assert_eq!(count(&v), (keys, values - 1, Damage { keys: 0, values: 1 }));
        let mut k = d.clone();
        k[find(b"nk", 1) + 4] = 0;
        let (n, _, damage) = count(&k);
        assert!(n < keys);
        assert_eq!(damage.keys, 1);
    }

    /// `walk_where` yields the same keys with the same values as `walk` with the filter in the
    /// consumer – but reads only their values. `current_control_set` still finds `Select`.
    #[test]
    fn walk_where_matches_filtered_walk() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../catalog/fixtures/Microsoft.Windows.Registry/seed");
        let mut keys = 0;
        for rel in [
            "Windows/System32/config/SYSTEM",
            "Windows/System32/config/SOFTWARE",
            "Users/quorvin/NTUSER.DAT",
        ] {
            let d = std::fs::read(dir.join(rel)).expect("fixture");
            let h = Hive::open(&d).expect("hive");
            let mut all = Vec::new();
            h.walk(&mut |k| all.push(k.clone()));
            assert!(!all.is_empty());
            for want in ["run", "control", "e", "no such key"] {
                let hit = |path: &str| path.to_lowercase().contains(want);
                let expected: Vec<&RegKey> = all.iter().filter(|k| hit(&k.path)).collect();
                let mut got = Vec::new();
                let mut asked = 0;
                h.walk_where(
                    &mut |p| {
                        asked += 1;
                        hit(p)
                    },
                    &mut |k| got.push(k.clone()),
                );
                assert_eq!(asked, all.len(), "{rel}: every key is asked");
                assert_eq!(got.iter().collect::<Vec<_>>(), expected, "{rel} {want}");
                keys += got.len();
            }
            // Determined over all keys as before.
            let mut cur = None;
            for k in &all {
                if k.path == "Select"
                    && let Some(RegValue {
                        data: RegData::Int(n),
                        ..
                    }) = k.values.iter().find(|v| v.name == "Current")
                {
                    cur = Some(*n as u32);
                }
            }
            assert_eq!(h.current_control_set(), cur, "{rel}");
            if rel.ends_with("SYSTEM") {
                assert!(cur.is_some(), "SYSTEM hive without Select");
            }
        }
        assert!(keys > 0);
    }

    /// Log entry with valid hashes but page count 0xFFFFFFFF: no memory blow-up, no crash.
    #[test]
    fn log_entry_with_absurd_page_count() {
        let mut log = vec![0u8; 512 + 512];
        let e = 512;
        log[e..e + 4].copy_from_slice(b"HvLE");
        log[e + 4..e + 8].copy_from_slice(&512u32.to_le_bytes());
        log[e + 12..e + 16].copy_from_slice(&7u32.to_le_bytes());
        log[e + 20..e + 24].copy_from_slice(&u32::MAX.to_le_bytes());
        let h1 = marvin32(&log[e + 40..e + 512]);
        log[e + 24..e + 32].copy_from_slice(&h1.to_le_bytes());
        let h2 = marvin32(&log[e..e + 32]);
        log[e + 32..e + 40].copy_from_slice(&h2.to_le_bytes());
        let entries = log_entries(&log);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].seq, 7);
        assert!(entries[0].pages.len() <= 64);
    }

    /// A valid log entry (`HvLE`, both hashes) with one page of `fill` at hive offset 0.
    fn log_entry(seq: u32, fill: u8) -> Vec<u8> {
        let size = 1024;
        let mut e = vec![0u8; size];
        e[..4].copy_from_slice(b"HvLE");
        e[4..8].copy_from_slice(&(size as u32).to_le_bytes());
        e[12..16].copy_from_slice(&seq.to_le_bytes());
        e[16..20].copy_from_slice(&4096u32.to_le_bytes());
        e[20..24].copy_from_slice(&1u32.to_le_bytes());
        e[40..44].copy_from_slice(&0u32.to_le_bytes());
        e[44..48].copy_from_slice(&512u32.to_le_bytes());
        e[48..560].fill(fill);
        let h1 = marvin32(&e[40..]);
        e[24..32].copy_from_slice(&h1.to_le_bytes());
        let h2 = marvin32(&e[..32]);
        e[32..40].copy_from_slice(&h2.to_le_bytes());
        e
    }

    fn dirty_hive(secondary: u32) -> Vec<u8> {
        let mut d = vec![0u8; BASE + 4096];
        d[..4].copy_from_slice(b"regf");
        d[4..8].copy_from_slice(&(secondary + 1).to_le_bytes());
        d[8..12].copy_from_slice(&secondary.to_le_bytes());
        d[40..44].copy_from_slice(&4096u32.to_le_bytes());
        d
    }

    fn log_of(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut log = vec![0u8; 512];
        for e in entries {
            log.extend_from_slice(e);
        }
        log
    }

    /// Replay starts exactly at the hive's secondary sequence number; a gap before the first
    /// entry replays nothing, a gap later stops there – each with a warning.
    #[test]
    fn sequence_gaps_stop_the_replay() {
        let hive = dirty_hive(4);
        // Contiguous: both entries replayed, the later one wins.
        let log = log_of(&[log_entry(4, 0xAA), log_entry(5, 0xBB)]);
        let rec = recover_checked(&hive, &[&log]);
        let (out, n) = rec.result.expect("replayed");
        assert_eq!(n, 2);
        assert!(rec.warnings.is_empty(), "{:?}", rec.warnings);
        assert_eq!(out[BASE], 0xBB);
        assert_eq!(le32(&out, 8), Some(5));

        // Entry 4 missing: nothing is applied.
        let log = log_of(&[log_entry(5, 0xBB), log_entry(6, 0xCC)]);
        let rec = recover_checked(&hive, &[&log]);
        assert!(rec.result.is_none());
        assert_eq!(rec.warnings.len(), 1);
        assert!(
            rec.warnings[0].contains("expected 4, found 5"),
            "{:?}",
            rec.warnings
        );
        assert!(recover(&hive, &[&log]).is_none());

        // Gap in the middle: entry 4 replayed, 6 not.
        let log = log_of(&[log_entry(4, 0xAA), log_entry(6, 0xCC)]);
        let rec = recover_checked(&hive, &[&log]);
        let (out, n) = rec.result.expect("replayed");
        assert_eq!(n, 1);
        assert_eq!(out[BASE], 0xAA);
        assert!(
            rec.warnings[0].contains("expected 5, found 6"),
            "{:?}",
            rec.warnings
        );
    }

    /// Self-referencing `ri` list and a value list with 60,000 references to the same
    /// 1 MiB value: bounded in time and memory.
    #[test]
    fn loops_and_amplification_are_bounded() {
        let mut d = vec![0u8; BASE + 0x50000 + (1 << 20) + 16];
        d[..4].copy_from_slice(b"regf");
        d[36..40].copy_from_slice(&0x20u32.to_le_bytes());
        let cell = |d: &mut Vec<u8>, off: usize, len: usize| {
            let o = BASE + off;
            d[o..o + 4].copy_from_slice(&(-(len as i32)).to_le_bytes());
            o + 4
        };
        let put =
            |d: &mut Vec<u8>, at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        // Root nk → ri list (1000 entries: one to an li list with the child, the rest to
        // itself) → child nk with 60,000 values.
        let nk = cell(&mut d, 0x20, 0x60);
        d[nk..nk + 2].copy_from_slice(b"nk");
        put(&mut d, nk + 20, 1);
        put(&mut d, nk + 28, 0x100);
        let ri = cell(&mut d, 0x100, 8 + 4 * 1000);
        d[ri..ri + 2].copy_from_slice(b"ri");
        d[ri + 2..ri + 4].copy_from_slice(&1000u16.to_le_bytes());
        put(&mut d, ri + 4, 0x1100);
        for i in 1..1000 {
            put(&mut d, ri + 4 + 4 * i, 0x100);
        }
        let li = cell(&mut d, 0x1100, 16);
        d[li..li + 2].copy_from_slice(b"li");
        d[li + 2..li + 4].copy_from_slice(&1u16.to_le_bytes());
        put(&mut d, li + 4, 0x1200);
        let child = cell(&mut d, 0x1200, 0x60);
        d[child..child + 2].copy_from_slice(b"nk");
        put(&mut d, child + 28, u32::MAX);
        put(&mut d, child + 36, 60_000);
        put(&mut d, child + 40, 0x10000);
        let vl = cell(&mut d, 0x10000, 4 + 4 * 60_000);
        for i in 0..60_000 {
            put(&mut d, vl + 4 * i, 0x48000);
        }
        let vk = cell(&mut d, 0x48000, 0x20);
        d[vk..vk + 2].copy_from_slice(b"vk");
        put(&mut d, vk + 4, 1 << 20);
        put(&mut d, vk + 8, 0x50000);
        put(&mut d, vk + 12, 3);
        cell(&mut d, 0x50000, (1 << 20) + 8);
        let t = std::time::Instant::now();
        let h = Hive::open(&d).expect("hive");
        let mut bytes = 0usize;
        h.walk(&mut |k| bytes += k.values.iter().map(|v| v.raw.len()).sum::<usize>());
        assert!(bytes > 0 && bytes < 256 << 20, "{bytes}");
        assert!(t.elapsed() < std::time::Duration::from_secs(20));
    }
}
