//! Rescue map: which range of the disk is in which state. Stored in the mapfile
//! format of GNU ddrescue (text file, one line per range) so that it can also be read with its tools
//! (`ddrescuelog`, `ddrescueview`) and a rescue can be resumed.
//!
//! States: `?` not tried, `*` not trimmed (block with error), `/` not scraped,
//! `-` unreadable sector, `+` read.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum St {
    NonTried,
    NonTrimmed,
    NonScraped,
    Bad,
    Finished,
}

impl St {
    pub fn ch(self) -> char {
        match self {
            St::NonTried => '?',
            St::NonTrimmed => '*',
            St::NonScraped => '/',
            St::Bad => '-',
            St::Finished => '+',
        }
    }

    fn from_ch(c: char) -> Option<St> {
        Some(match c {
            '?' => St::NonTried,
            '*' => St::NonTrimmed,
            '/' => St::NonScraped,
            '-' => St::Bad,
            '+' => St::Finished,
            _ => return None,
        })
    }
}

/// Contiguous ranges over `[0, size)`: start → (length, state).
#[derive(Debug, Clone)]
pub struct RescueMap {
    size: u64,
    blocks: BTreeMap<u64, (u64, St)>,
}

impl RescueMap {
    pub fn new(size: u64) -> RescueMap {
        let mut blocks = BTreeMap::new();
        if size > 0 {
            blocks.insert(0, (size, St::NonTried));
        }
        RescueMap { size, blocks }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Sets `[start, start+len)` to `st` and merges equal neighbours.
    pub fn set(&mut self, start: u64, len: u64, st: St) {
        let end = start.saturating_add(len).min(self.size);
        if end <= start {
            return;
        }
        // Split the range containing `start`.
        if let Some((&s, &(l, old))) = self.blocks.range(..=start).next_back()
            && s < start
            && s + l > start
        {
            self.blocks.insert(s, (start - s, old));
            self.blocks.insert(start, (s + l - start, old));
        }
        // Split the range containing `end`.
        if let Some((&s, &(l, old))) = self.blocks.range(..end).next_back()
            && s + l > end
        {
            self.blocks.insert(s, (end - s, old));
            self.blocks.insert(end, (s + l - end, old));
        }
        let inside: Vec<u64> = self.blocks.range(start..end).map(|(k, _)| *k).collect();
        for k in inside {
            self.blocks.remove(&k);
        }
        self.blocks.insert(start, (end - start, st));
        self.merge_around(start);
    }

    fn merge_around(&mut self, start: u64) {
        // with the predecessor
        let mut key = start;
        if let Some((&ps, &(pl, pst))) = self.blocks.range(..start).next_back()
            && let Some(&(l, st)) = self.blocks.get(&start)
            && pst == st
            && ps + pl == start
        {
            self.blocks.remove(&start);
            self.blocks.insert(ps, (pl + l, st));
            key = ps;
        }
        // with the successor
        if let Some(&(l, st)) = self.blocks.get(&key) {
            let next = key + l;
            if let Some(&(nl, nst)) = self.blocks.get(&next)
                && nst == st
            {
                self.blocks.remove(&next);
                self.blocks.insert(key, (l + nl, st));
            }
        }
    }

    /// Ranges with state `st`, ascending.
    pub fn ranges(&self, st: St) -> Vec<(u64, u64)> {
        self.blocks
            .iter()
            .filter(|(_, (_, s))| *s == st)
            .map(|(k, (l, _))| (*k, *l))
            .collect()
    }

    /// Bytes with state `st`.
    pub fn bytes(&self, st: St) -> u64 {
        self.blocks
            .values()
            .filter(|(_, s)| *s == st)
            .map(|(l, _)| *l)
            .sum()
    }

    /// Everything not read (unreadable or never tried), as ranges.
    pub fn unread(&self) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (k, (l, s)) in &self.blocks {
            if *s == St::Finished {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.0 + last.1 == *k => last.1 += l,
                _ => out.push((*k, *l)),
            }
        }
        out
    }

    pub fn save(&self, path: &Path, pos: u64, pass: u32, comment: &str) -> io::Result<()> {
        use std::fmt::Write;
        let mut s = String::new();
        let _ = writeln!(s, "# Mapfile. Created by {}", crate::TOOL);
        let _ = writeln!(s, "# {comment}");
        let _ = writeln!(s, "# current_pos  current_status  current_pass");
        let _ = writeln!(s, "0x{pos:08X}     ?               {pass}");
        let _ = writeln!(s, "#      pos        size  status");
        for (k, (l, st)) in &self.blocks {
            let _ = writeln!(s, "0x{k:08X}  0x{l:08X}  {}", st.ch());
        }
        // First write completely and durably, then rename: after a crash or
        // power failure either the old or the new map exists, never a half one.
        let tmp = path.with_extension("map.tmp");
        {
            use std::io::Write as _;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(s.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }

    pub fn load(path: &Path, size: u64) -> io::Result<RescueMap> {
        let text = std::fs::read_to_string(path)?;
        let mut m = RescueMap::new(size);
        let mut status_line_seen = false;
        let mut covered: Option<u64> = None;
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = l.split_whitespace().collect();
            if !status_line_seen {
                status_line_seen = true;
                continue;
            }
            let bad = || {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid map line: {line}"),
                )
            };
            if parts.len() < 3 {
                return Err(bad());
            }
            let num = |s: &str| {
                let s = s.trim_start_matches("0x").trim_start_matches("0X");
                u64::from_str_radix(s, 16).map_err(|_| bad())
            };
            let st = parts[2]
                .chars()
                .next()
                .and_then(St::from_ch)
                .ok_or_else(bad)?;
            let (pos, len) = (num(parts[0])?, num(parts[1])?);
            covered = Some(covered.unwrap_or(0).max(pos.saturating_add(len)));
            m.set(pos, len, st);
        }
        // A map describes exactly its disk. With the map of another source, ranges
        // would count as read that were never read from this one.
        if let Some(end) = covered.filter(|end| *end != size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Map file {} does not match the source: it describes {end} bytes, the source has {size}",
                    path.display()
                ),
            ));
        }
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_split_merge() {
        let mut m = RescueMap::new(100);
        m.set(10, 20, St::Finished);
        m.set(30, 10, St::Finished);
        assert_eq!(m.ranges(St::Finished), vec![(10, 30)]);
        m.set(15, 5, St::Bad);
        assert_eq!(m.ranges(St::Finished), vec![(10, 5), (20, 20)]);
        assert_eq!(m.ranges(St::Bad), vec![(15, 5)]);
        assert_eq!(m.ranges(St::NonTried), vec![(0, 10), (40, 60)]);
        m.set(0, 100, St::Finished);
        assert_eq!(m.ranges(St::Finished), vec![(0, 100)]);
        assert_eq!(m.unread(), vec![]);
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("x.map");
        let mut m = RescueMap::new(1 << 20);
        m.set(0, 4096, St::Finished);
        m.set(4096, 512, St::Bad);
        m.set(8192, 1024, St::NonTrimmed);
        m.save(&p, 4096, 2, "test").expect("save");
        let l = RescueMap::load(&p, 1 << 20).expect("load");
        assert_eq!(l.ranges(St::Bad), vec![(4096, 512)]);
        assert_eq!(l.ranges(St::NonTrimmed), vec![(8192, 1024)]);
        assert_eq!(l.unread(), vec![(4096, (1 << 20) - 4096)]);
    }
}
