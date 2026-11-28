//! CUE sheet (text) with BIN files. Commands: `FILE "name" BINARY|MOTOROLA|WAVE|…`,
//! `TRACK nn AUDIO|CDG|MODE1/2048|MODE1/2352|MODE2/2336|MODE2/2352|CDI/2336|CDI/2352`
//! (also `…/2448`), `INDEX nn mm:ss:ff`, `PREGAP`, `POSTGAP`, `REM SESSION nn`,
//! `REM LEAD-OUT`, `REM LEAD-IN`, `REM PREGAP` (Redump/ImgBurn). Other commands are ignored.
//!
//! Addresses: INDEX times count sectors from the start of the file; the first track with INDEX 01
//! is at LBA 0. Each further file continues at the end of the previous one. PREGAP/POSTGAP
//! (not in the file) and session changes shift all following addresses; without
//! `REM LEAD-OUT`/`REM LEAD-IN` the standard gap applies (lead-out 6750 after session 1, otherwise
//! 2250; lead-in 4500; pregap 150, unless present in the file as INDEX 00).

use super::{CdDevice, Track, add_file, desc_text, find_sibling, parse_msf, read_desc};
use crate::container::util::{le32, pread};
use crate::{ImageError, Result};
use std::fs::File;
use std::path::{Path, PathBuf};

const FMT: &str = "cue";
const MAX_LINES: usize = 200_000;

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

/// Text with `FILE` and `TRACK` lines; without a `.cue` extension the first command line must be a
/// typical cue command.
pub(crate) fn is_cue(head: &[u8], ext: &str) -> bool {
    if head.is_empty() || head.contains(&0) {
        return false;
    }
    let text = desc_text(head);
    let mut file = false;
    let mut track = false;
    let mut first: Option<String> = None;
    for line in text.lines().take(500) {
        let w = line
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if w.is_empty() {
            continue;
        }
        if first.is_none() {
            first = Some(w.clone());
        }
        file |= w == "FILE";
        track |= w == "TRACK";
    }
    let typical = matches!(
        first.as_deref(),
        Some("FILE" | "REM" | "CATALOG" | "TITLE" | "PERFORMER" | "CDTEXTFILE" | "SONGWRITER")
    );
    file && track && (ext == "cue" || typical)
}

/// Splits a line into words; `"…"` forms one word.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

#[derive(Default)]
struct CueTrack {
    file: usize,
    number: u32,
    audio: bool,
    sector_size: u32,
    mode2: bool,
    idx0: Option<u64>,
    idx1: Option<u64>,
    pregap: u64,
    postgap: u64,
    session: u32,
    /// REM LEAD-OUT/LEAD-IN/PREGAP before this track.
    rem_leadout: Option<u64>,
    rem_leadin: Option<u64>,
    rem_pregap: Option<u64>,
}

struct CueFile {
    path: PathBuf,
    /// Data range in the file (WAVE: data chunk).
    start: u64,
    len: Option<u64>,
}

fn track_type(t: &str) -> Option<(bool, u32, bool)> {
    let t = t.to_ascii_uppercase();
    Some(match t.as_str() {
        "AUDIO" => (true, 2352, false),
        "CDG" => (true, 2448, false),
        "MODE1/2048" => (false, 2048, false),
        "MODE1/2352" => (false, 2352, false),
        "MODE1/2448" => (false, 2448, false),
        "MODE2/2048" | "MODE2/FORM1" => (false, 2048, true),
        "MODE2/2324" | "MODE2/FORM2" => return None,
        "MODE2/2336" | "CDI/2336" | "MODE2/FORM_MIX" => (false, 2336, true),
        "MODE2/2352" | "CDI/2352" => (false, 2352, true),
        "MODE2/2448" => (false, 2448, true),
        _ => return None,
    })
}

/// Data range of a WAVE file (RIFF, `data` chunk).
fn wave_data(path: &Path) -> Option<(u64, u64)> {
    let f = File::open(path).ok()?;
    let flen = f.metadata().ok()?.len();
    let mut h = [0u8; 12];
    if pread(&f, 0, &mut h).ok()? != 12 || &h[..4] != b"RIFF" || &h[8..] != b"WAVE" {
        return None;
    }
    let mut off = 12u64;
    for _ in 0..1000 {
        let mut c = [0u8; 8];
        if pread(&f, off, &mut c).ok()? != 8 {
            return None;
        }
        let len = u64::from(le32(&c, 4)?);
        if &c[..4] == b"data" {
            return Some((off + 8, len.min(flen.saturating_sub(off + 8))));
        }
        off = off.checked_add(8 + len + (len & 1))?;
    }
    None
}

pub(crate) fn open(path: &Path) -> Result<CdDevice> {
    let text = desc_text(&read_desc(path, FMT)?);
    let mut files: Vec<CueFile> = Vec::new();
    let mut tracks: Vec<CueTrack> = Vec::new();
    let mut session = 1u32;
    let mut leadout = None;
    let mut leadin = None;
    let mut rem_pregap = None;
    let msf = |w: Option<&String>| -> Result<u64> {
        w.and_then(|s| parse_msf(s))
            .ok_or_else(|| corrupt(format!("invalid time {:?}", w.map(|s| s.as_str()))))
    };
    for (no, line) in text.lines().enumerate() {
        if no >= MAX_LINES {
            return Err(corrupt("too many lines"));
        }
        let w = words(line);
        let Some(cmd) = w.first().map(|c| c.to_ascii_uppercase()) else {
            continue;
        };
        match cmd.as_str() {
            "FILE" => {
                let name = w.get(1).ok_or_else(|| corrupt("FILE without name"))?;
                let typ = w.get(2).map(|t| t.to_ascii_uppercase()).unwrap_or_default();
                let p = find_sibling(path, name, FMT)?;
                let (start, len) = match typ.as_str() {
                    "BINARY" | "MOTOROLA" | "" => (0, Some(std::fs::metadata(&p)?.len())),
                    "WAVE" => match wave_data(&p) {
                        Some((s, l)) => (s, Some(l)),
                        None => (0, None),
                    },
                    _ => (0, None),
                };
                if files.len() >= 1000 {
                    return Err(corrupt("too many FILE lines"));
                }
                files.push(CueFile {
                    path: p,
                    start,
                    len,
                });
            }
            "TRACK" => {
                if files.is_empty() {
                    return Err(corrupt("TRACK before FILE"));
                }
                if tracks.len() >= super::MAX_TRACKS {
                    return Err(corrupt("too many tracks"));
                }
                let number: u32 = w
                    .get(1)
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| corrupt("TRACK without number"))?;
                let typ = w.get(2).map(String::as_str).unwrap_or("");
                let (audio, sector_size, mode2) = track_type(typ).ok_or_else(|| {
                    ImageError::Unsupported(format!("cue track type {typ:?} not supported"))
                })?;
                tracks.push(CueTrack {
                    file: files.len() - 1,
                    number,
                    audio,
                    sector_size,
                    mode2,
                    session,
                    rem_leadout: leadout.take(),
                    rem_leadin: leadin.take(),
                    rem_pregap: rem_pregap.take(),
                    ..CueTrack::default()
                });
            }
            "INDEX" => {
                let t = tracks
                    .last_mut()
                    .ok_or_else(|| corrupt("INDEX before TRACK"))?;
                let n: u32 = w
                    .get(1)
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| corrupt("INDEX without number"))?;
                let at = msf(w.get(2))?;
                match n {
                    0 => t.idx0 = Some(at),
                    1 => t.idx1 = Some(at),
                    _ => {}
                }
            }
            "PREGAP" => {
                let t = tracks
                    .last_mut()
                    .ok_or_else(|| corrupt("PREGAP before TRACK"))?;
                t.pregap = msf(w.get(1))?;
            }
            "POSTGAP" => {
                let t = tracks
                    .last_mut()
                    .ok_or_else(|| corrupt("POSTGAP before TRACK"))?;
                t.postgap = msf(w.get(1))?;
            }
            "REM" => {
                let sub = w.get(1).map(|s| s.to_ascii_uppercase()).unwrap_or_default();
                match sub.as_str() {
                    "SESSION" => {
                        let n: u32 = w
                            .get(2)
                            .and_then(|n| n.parse().ok())
                            .filter(|n| (1..=99).contains(n))
                            .ok_or_else(|| corrupt("invalid session number"))?;
                        if n < session {
                            return Err(corrupt("sessions not ascending"));
                        }
                        session = n;
                    }
                    "LEAD-OUT" => leadout = Some(msf(w.get(2))?),
                    "LEAD-IN" => leadin = Some(msf(w.get(2))?),
                    "PREGAP" => rem_pregap = Some(msf(w.get(2))?),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if tracks.is_empty() {
        return Err(corrupt("no track"));
    }
    layout(path, files, tracks)
}

/// Computes file offsets and absolute addresses.
fn layout(path: &Path, files: Vec<CueFile>, tracks: Vec<CueTrack>) -> Result<CdDevice> {
    // Per track: byte position of the data start (INDEX 00 or 01) and length from INDEX 01.
    let n = tracks.len();
    let mut pos = vec![0u64; n]; // byte offset of INDEX 01
    let mut len = vec![0u64; n]; // sectors from INDEX 01
    let mut end_frame = vec![0u64; n]; // end of file in sectors (for the file's last track)
    let mut i = 0;
    while i < n {
        let f = tracks[i].file;
        let j = (i..n).find(|&k| tracks[k].file != f).unwrap_or(n);
        let cf = &files[f];
        let mut start_byte = cf.start; // byte position of idx_start of the current track
        for k in i..j {
            let t = &tracks[k];
            let idx1 = t
                .idx1
                .ok_or_else(|| corrupt(format!("track {} without INDEX 01", t.number)))?;
            let idx_start = t.idx0.unwrap_or(idx1);
            if idx_start > idx1 {
                return Err(corrupt(format!(
                    "track {}: INDEX 00 after INDEX 01",
                    t.number
                )));
            }
            let ss = u64::from(t.sector_size);
            if k == i {
                start_byte = idx_start
                    .checked_mul(ss)
                    .and_then(|b| b.checked_add(cf.start))
                    .ok_or_else(|| corrupt("offset overflows"))?;
            } else {
                let p = &tracks[k - 1];
                let p_start = p.idx0.unwrap_or(p.idx1.unwrap_or(0));
                let d = idx_start
                    .checked_sub(p_start)
                    .ok_or_else(|| corrupt(format!("track {}: indexes not ascending", t.number)))?;
                start_byte = d
                    .checked_mul(u64::from(p.sector_size))
                    .and_then(|b| b.checked_add(start_byte))
                    .ok_or_else(|| corrupt("offset overflows"))?;
            }
            pos[k] = (idx1 - idx_start)
                .checked_mul(ss)
                .and_then(|b| b.checked_add(start_byte))
                .ok_or_else(|| corrupt("offset overflows"))?;
        }
        for k in i..j {
            let ss = u64::from(tracks[k].sector_size);
            let end_byte = if k + 1 < j {
                let nt = &tracks[k + 1];
                let nstart = nt.idx0.unwrap_or(nt.idx1.unwrap_or(0));
                let cur = &tracks[k];
                let cstart = cur.idx0.unwrap_or(cur.idx1.unwrap_or(0));
                // Start of the next track = own start + difference in own sector size
                let own = pos[k] - (cur.idx1.unwrap_or(0) - cstart) * ss;
                own.checked_add((nstart - cstart).saturating_mul(ss))
                    .ok_or_else(|| corrupt("offset overflows"))?
            } else {
                match cf.len {
                    Some(l) => cf.start.saturating_add(l),
                    None if f + 1 == files.len() && tracks[k].audio => pos[k],
                    None => {
                        return Err(ImageError::Unsupported(format!(
                            "length of file {} unknown (only BINARY/MOTOROLA/WAVE)",
                            cf.path.display()
                        )));
                    }
                }
            };
            if end_byte < pos[k] {
                return Err(corrupt(format!(
                    "track {}: starts beyond the end of the data",
                    tracks[k].number
                )));
            }
            len[k] = (end_byte - pos[k]) / ss;
            end_frame[k] = tracks[k].idx1.unwrap_or(0).saturating_add(len[k]);
        }
        i = j;
    }

    // Absolute addresses.
    let mut out = Vec::with_capacity(n);
    let mut file_base: i64 = 0;
    let mut extra: i64 = 0;
    let mut session = tracks[0].session;
    let mut sessions_seen = 1u32;
    let as_i = |v: u64| i64::try_from(v).map_err(|_| corrupt("number too large"));
    for k in 0..n {
        let t = &tracks[k];
        if k > 0 && t.file != tracks[k - 1].file {
            file_base = file_base
                .checked_add(as_i(end_frame[k - 1])?)
                .ok_or_else(|| corrupt("address overflows"))?;
        }
        let idx1 = t.idx1.unwrap_or(0);
        let infile_pregap = idx1 - t.idx0.unwrap_or(idx1);
        if k == 0 {
            extra = -as_i(idx1)?;
        } else {
            if t.session != session {
                let leadout = t
                    .rem_leadout
                    .unwrap_or(if sessions_seen == 1 { 6750 } else { 2250 });
                let leadin = t.rem_leadin.unwrap_or(4500);
                let gap = match t.rem_pregap {
                    Some(p) => p,
                    None if t.pregap > 0 => 0,
                    None => 150u64.saturating_sub(infile_pregap),
                };
                extra = extra
                    .checked_add(as_i(leadout)? + as_i(leadin)? + as_i(gap)?)
                    .ok_or_else(|| corrupt("address overflows"))?;
                session = t.session;
                sessions_seen += 1;
            }
            extra = extra
                .checked_add(as_i(t.pregap)?)
                .ok_or_else(|| corrupt("address overflows"))?;
        }
        let lba = file_base
            .checked_add(as_i(idx1)?)
            .and_then(|v| v.checked_add(extra))
            .ok_or_else(|| corrupt("address overflows"))?;
        out.push(Track {
            session: t.session,
            audio: t.audio,
            lba,
            sectors: len[k],
            file: t.file,
            offset: pos[k],
            sector_size: t.sector_size,
            mode2: t.mode2,
        });
        extra = extra
            .checked_add(as_i(t.postgap)?)
            .ok_or_else(|| corrupt("address overflows"))?;
        if extra.unsigned_abs() > super::MAX_LBA as u64 * 4
            || file_base.unsigned_abs() > super::MAX_LBA as u64 * 4
        {
            return Err(corrupt("implausible addresses"));
        }
    }

    let mut paths = vec![path.to_path_buf()];
    let mut handles = vec![File::open(path)?];
    let mut map = Vec::with_capacity(files.len());
    for f in &files {
        map.push(add_file(&mut paths, &mut handles, f.path.clone())?);
    }
    for t in &mut out {
        t.file = map[t.file];
    }
    CdDevice::build(FMT, handles, paths, &out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::BlockDevice;

    fn dev(dir: &Path, cue: &str) -> Result<CdDevice> {
        let p = dir.join("t.cue");
        std::fs::write(&p, cue).unwrap();
        open(&p)
    }

    #[test]
    fn detection() {
        assert!(is_cue(
            b"FILE \"a.bin\" BINARY\n  TRACK 01 MODE1/2352\n",
            "txt"
        ));
        assert!(is_cue(
            b"\xEF\xBB\xBFREM x\nFILE a.bin BINARY\nTRACK 1 AUDIO\n",
            "cue"
        ));
        assert!(!is_cue(b"hello FILE\nTRACK\n", "txt"));
        assert!(!is_cue(b"FILE a\0", "cue"));
    }

    #[test]
    fn words_quotes() {
        assert_eq!(
            words(r#"FILE "a b.bin" BINARY"#),
            vec!["FILE", "a b.bin", "BINARY"]
        );
        assert_eq!(words(r#"FILE "" X"#), vec!["FILE", "", "X"]);
    }

    #[test]
    fn mixed_sizes_and_gaps() {
        let d = tempfile::tempdir().unwrap();
        // Track 1: 4 sectors 2048, track 2: audio 2352 × 3 (INDEX 00 1 sector), track 3: 2048 × 2
        let mut bin = vec![1u8; 4 * 2048];
        bin.extend(vec![9u8; 3 * 2352]);
        bin.extend(vec![3u8; 2 * 2048]);
        std::fs::write(d.path().join("A.BIN"), &bin).unwrap();
        let cue = "FILE \"a.bin\" BINARY\n TRACK 01 MODE1/2048\n  INDEX 01 00:00:00\n\
                   TRACK 02 AUDIO\n  INDEX 00 00:00:04\n  INDEX 01 00:00:05\n\
                   TRACK 03 MODE1/2048\n  PREGAP 00:00:10\n  INDEX 01 00:00:07\n";
        let dv = dev(d.path(), cue).unwrap();
        // Track 3: file sector 7 + 10 pregap = LBA 17
        assert_eq!(dv.size(), 19 * 2048);
        let mut b = vec![0u8; 19 * 2048];
        dv.read_exact_at(0, &mut b).unwrap();
        assert!(b[..4 * 2048].iter().all(|x| *x == 1));
        assert!(b[4 * 2048..17 * 2048].iter().all(|x| *x == 0));
        assert!(b[17 * 2048..].iter().all(|x| *x == 3));
    }

    #[test]
    fn hostile_cues() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.bin"), vec![0u8; 4096]).unwrap();
        for cue in [
            "TRACK 01 MODE1/2048\n",
            "FILE a.bin BINARY\nTRACK 01 MODE1/2048\n",
            "FILE a.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 01 99999999:00:00\n",
            "FILE a.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:09\n",
            "FILE a.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:01\nTRACK 02 MODE1/2048\nINDEX 01 00:00:00\n",
            "FILE a.bin BINARY\nTRACK 01 FOO/1\nINDEX 01 00:00:00\n",
            "FILE ../x.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
            "FILE a.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\nREM SESSION 200\n",
            "FILE a.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 00 00:00:01\nINDEX 01 00:00:00\n",
            "FILE a.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        ] {
            assert!(dev(d.path(), cue).is_err(), "{cue}");
        }
        assert!(
            dev(
                d.path(),
                "FILE a.bin BINARY\nTRACK 1 MODE1/2048\nINDEX 1 0:0:0\n"
            )
            .is_ok()
        );
    }
}
