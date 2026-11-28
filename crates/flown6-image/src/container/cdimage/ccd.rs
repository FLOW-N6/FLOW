//! CloneCD `.ccd` (INI text) + `.img` (raw 2352-byte sectors) + optional `.sub`
//! (96 bytes of subchannel per sector, only for the hash).
//!
//! Sections: `[CloneCD]`, `[Disc]` (`Sessions`, `DataTracksScrambled`), `[Entry n]` (Q channel
//! of the table of contents: `Session`, `Point` – 1–99 track, 0xA2 lead-out –, `Control`
//! (bit 2 = data), `PLBA`), `[TRACK n]` (`MODE` 0 = audio, 1/2, `INDEX 0`/`INDEX 1`).
//!
//! The `.img` contains the tracks back to back without gaps, each from the start of its pregap
//! to the start of the next track or to the session's lead-out; lead-out/lead-in between
//! sessions are missing. Whether the pregap of the first track of a following session is stored
//! is checked for data tracks against the sector address in the header (±150 sectors).

use super::{CdDevice, Track, add_file, desc_text, header_lba, read_desc, sibling_ext};
use crate::{ImageError, Result};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

const FMT: &str = "ccd";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

pub(crate) fn is_ccd(head: &[u8]) -> bool {
    let h = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = h
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(h.len());
    h[start..]
        .get(..9)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"[CloneCD]"))
}

/// Number (decimal or `0x…`); values outside ±2^30 count as invalid (keeps all
/// address calculations far away from overflows).
fn num(v: &str) -> Option<i64> {
    let v = v.trim();
    let n = if let Some(h) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()?
    } else {
        v.parse().ok()?
    };
    (n.unsigned_abs() <= 1 << 30).then_some(n)
}

type Ini = BTreeMap<String, BTreeMap<String, String>>;

fn parse_ini(text: &str) -> Result<Ini> {
    let mut ini: Ini = BTreeMap::new();
    let mut cur = String::new();
    let mut count = 0usize;
    for line in text.lines() {
        count += 1;
        if count > 200_000 {
            return Err(corrupt("too many lines"));
        }
        let l = line.trim();
        if let Some(s) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            cur = s.trim().to_ascii_lowercase();
            ini.entry(cur.clone()).or_default();
        } else if let Some((k, v)) = l.split_once('=') {
            ini.entry(cur.clone())
                .or_default()
                .insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Ok(ini)
}

struct Entry {
    session: u32,
    point: u8,
    control: i64,
    plba: i64,
}

/// Checks whether the raw sector at `pos` (sector index in the .img) carries the address `lba`.
fn header_matches(img: &File, pos: i64, lba: i64) -> bool {
    pos >= 0 && header_lba(img, pos as u64 * 2352) == Some(lba)
}

pub(crate) fn open(path: &Path) -> Result<CdDevice> {
    let ini = parse_ini(&desc_text(&read_desc(path, FMT)?))?;
    let get = |sec: &str, key: &str| ini.get(sec).and_then(|s| s.get(key)).and_then(|v| num(v));
    if get("disc", "datatracksscrambled").unwrap_or(0) != 0 {
        return Err(ImageError::Unsupported(
            "CloneCD with scrambled data tracks (DataTracksScrambled=1)".into(),
        ));
    }
    let mut entries = Vec::new();
    for (name, sec) in &ini {
        if !name.starts_with("entry ") {
            continue;
        }
        let g = |k: &str| sec.get(k).and_then(|v| num(v));
        let (Some(session), Some(point), Some(plba)) = (g("session"), g("point"), g("plba")) else {
            return Err(corrupt(format!("[{name}] incomplete")));
        };
        let session = u32::try_from(session)
            .ok()
            .filter(|s| (1..=99).contains(s))
            .ok_or_else(|| corrupt(format!("[{name}] invalid session")))?;
        entries.push(Entry {
            session,
            point: u8::try_from(point).map_err(|_| corrupt("invalid point"))?,
            control: g("control").unwrap_or(0),
            plba,
        });
    }
    if entries.len() > 10_000 {
        return Err(corrupt("too many entries"));
    }
    let img_path = sibling_ext(path, "img")
        .ok_or_else(|| ImageError::NotFound(path.with_extension("img").display().to_string()))?;
    let mut paths = vec![path.to_path_buf()];
    let mut files = vec![File::open(path)?];
    let img = add_file(&mut paths, &mut files, img_path)?;
    if let Some(sub) = sibling_ext(path, "sub") {
        add_file(&mut paths, &mut files, sub)?;
    }
    let img_file = files
        .get(img)
        .ok_or_else(|| corrupt("img missing"))?
        .try_clone()?;
    let img_len = img_file.metadata()?.len() / 2352;

    let mut sessions: Vec<u32> = entries.iter().map(|e| e.session).collect();
    sessions.sort_unstable();
    sessions.dedup();
    let mut tracks = Vec::new();
    let mut counter: i64 = 0;
    for s in sessions {
        let mut ts: Vec<&Entry> = entries
            .iter()
            .filter(|e| e.session == s && (1..=99).contains(&e.point))
            .collect();
        ts.sort_by_key(|e| e.point);
        let leadout = entries
            .iter()
            .find(|e| e.session == s && e.point == 0xA2)
            .map(|e| e.plba);
        for (k, e) in ts.iter().enumerate() {
            let sec = format!("track {}", e.point);
            let idx0 = get(&sec, "index 0");
            let idx1 = get(&sec, "index 1").unwrap_or(e.plba);
            let pregap = idx0.map_or(0, |i0| (idx1 - i0).max(0));
            let start = e.plba - pregap;
            let next = match ts.get(k + 1) {
                Some(n) => {
                    let nsec = format!("track {}", n.point);
                    let n1 = get(&nsec, "index 1").unwrap_or(n.plba);
                    get(&nsec, "index 0").map_or(n.plba, |n0| n.plba - (n1 - n0).max(0))
                }
                None => leadout.unwrap_or(e.plba + (img_len as i64 - counter - pregap).max(0)),
            };
            if next < e.plba
                || e.plba.unsigned_abs() > super::MAX_LBA as u64
                || next > super::MAX_LBA
            {
                return Err(corrupt(format!("track {}: implausible addresses", e.point)));
            }
            let mode = get(&sec, "mode").unwrap_or(if e.control & 4 != 0 { 1 } else { 0 });
            let audio = e.control & 4 == 0 && mode == 0;
            let mut pos = counter + pregap;
            if !audio && !header_matches(&img_file, pos, e.plba) {
                for d in [150, -150] {
                    if header_matches(&img_file, pos + d, e.plba) {
                        pos += d;
                        counter += d;
                        break;
                    }
                }
            }
            tracks.push(Track {
                session: s,
                audio,
                lba: e.plba,
                sectors: (next - e.plba) as u64,
                file: img,
                offset: pos.max(0) as u64 * 2352,
                sector_size: 2352,
                mode2: mode == 2,
            });
            counter += next - start;
        }
    }
    if tracks.is_empty() {
        return Err(corrupt("no tracks"));
    }
    CdDevice::build(FMT, files, paths, &tracks)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn hostile_numbers() {
        assert_eq!(num("0x7fffffffffffffff"), None);
        assert_eq!(num("-9223372036854775808"), None);
        assert_eq!(num(" 0xA2 "), Some(0xA2));
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x.img"), vec![0u8; 2352 * 4]).unwrap();
        for body in [
            "[Entry 0]\nSession=1\nPoint=1\nControl=4\nPLBA=1073741824\n[TRACK 1]\nINDEX 0=-1073741824\n",
            "[Entry 0]\nSession=0\nPoint=1\nPLBA=0\n",
            "[Disc]\nDataTracksScrambled=1\n",
        ] {
            let p = d.path().join("x.ccd");
            std::fs::write(&p, format!("[CloneCD]\n{body}")).unwrap();
            assert!(open(&p).is_err(), "{body}");
        }
    }
}
