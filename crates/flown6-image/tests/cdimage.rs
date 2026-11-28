//! CD/DVD raw formats (cue/bin, bin, nrg, mds/mdf, cdi, ccd) against real ISO images from
//! `genisoimage` (`tests/data/optical/`, generation see `README.md` there).
//!
//! The containers are created here following the format descriptions (sectors with sync/header,
//! descriptor files). Check: the device matches the expected layout byte for byte
//! (ISO sectors at their absolute LBA, zeros elsewhere), session starts are correct.
//! With `CDIMAGE_EXPORT=<directory>`, `export_for_cross_check` writes the generated files
//! for cross-checking with bchunk/nrg2iso/mdf2iso/iat (`tests/data/optical/cross_check.sh`).

#![allow(clippy::unwrap_used)]

use flown6_image::{BlockDevice, Container, ImageError, open_container};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ------------------------------------------------------------------ Helpers

fn data(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/optical")
        .join(p)
}

fn gunzip(p: &Path) -> Vec<u8> {
    let mut v = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut v)
        .unwrap();
    v
}

fn iso1() -> Vec<u8> {
    gunzip(&data("s1.iso.gz"))
}
fn iso2() -> Vec<u8> {
    gunzip(&data("s2.iso.gz"))
}

/// First LBA of the second session (genisoimage `-C 0,11588`: 188 + 6750 + 4500 + 150).
const S2: u64 = 11588;

fn block(path: &Path) -> (Arc<dyn BlockDevice>, String, Vec<PathBuf>) {
    match open_container(path) {
        Ok(Container::Block {
            device,
            kind,
            files,
        }) => (device, kind, files),
        Ok(Container::Files(s)) => panic!("{}: Dateicontainer {}", path.display(), s.kind()),
        Err(e) => panic!("{}: {e}", path.display()),
    }
}

/// Reads the whole device in odd-sized pieces (checks sector and batch boundaries).
fn read_dev(dev: &dyn BlockDevice) -> Vec<u8> {
    let mut out = vec![0u8; dev.size() as usize];
    let mut off = 0usize;
    while off < out.len() {
        let end = (off + 77_777).min(out.len());
        dev.read_exact_at(off as u64, &mut out[off..end]).unwrap();
        off = end;
    }
    out
}

/// Expected layout: (LBA, bytes) at absolute address, zeros elsewhere.
fn expect(path: &Path, kind: &str, parts: &[(u64, &[u8])], sessions: &[u64], nfiles: usize) {
    let (dev, k, files) = block(path);
    assert_eq!(k, kind, "{}", path.display());
    assert_eq!(files.len(), nfiles, "{}: {files:?}", path.display());
    assert_eq!(dev.session_starts(), sessions, "{}", path.display());
    let got = read_dev(dev.as_ref());
    let mut want = vec![0u8; got.len()];
    for (lba, bytes) in parts {
        let at = (*lba * 2048) as usize;
        assert!(
            at + bytes.len() <= want.len(),
            "{}: device too small",
            path.display()
        );
        want[at..at + bytes.len()].copy_from_slice(bytes);
    }
    let end = parts
        .iter()
        .map(|(l, b)| *l as usize * 2048 + b.len())
        .max()
        .unwrap();
    assert!(got.len() >= end, "{}: device too small", path.display());
    if got != want {
        let first = got.iter().zip(&want).position(|(a, b)| a != b).unwrap();
        panic!(
            "{}: bytes differ from {first} (LBA {})",
            path.display(),
            first / 2048
        );
    }
    let mut b = [0u8; 4];
    assert_eq!(dev.read_at(dev.size(), &mut b).unwrap(), 0);
}

// ------------------------------------------------------------------ Sector generators

const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];

fn bcd(v: u64) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

fn header(s: &mut [u8], lba: i64, mode: u8) {
    s[..12].copy_from_slice(&SYNC);
    let a = (lba + 150) as u64;
    s[12] = bcd(a / 75 / 60);
    s[13] = bcd(a / 75 % 60);
    s[14] = bcd(a % 75);
    s[15] = mode;
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fmt {
    /// User data only.
    Cooked,
    /// Mode 1 raw, 2352.
    Mode1,
    /// Mode 2 Form 1 raw, 2352.
    Mode2,
    /// Mode 2 without sync/header, 2336.
    Mode2_2336,
    /// Mode 1 raw with 96 bytes subchannel, 2448.
    Mode1Sub,
}

impl Fmt {
    fn size(self) -> usize {
        match self {
            Fmt::Cooked => 2048,
            Fmt::Mode1 | Fmt::Mode2 => 2352,
            Fmt::Mode2_2336 => 2336,
            Fmt::Mode1Sub => 2448,
        }
    }
}

/// Encodes 2048-byte user data as a sector in format `f` with address `lba`.
fn sector(f: Fmt, lba: i64, d: &[u8]) -> Vec<u8> {
    let mut s = vec![0u8; f.size()];
    match f {
        Fmt::Cooked => s.copy_from_slice(d),
        Fmt::Mode1 | Fmt::Mode1Sub => {
            header(&mut s, lba, 1);
            s[16..2064].copy_from_slice(d);
            // EDC/ECC stay zero (not checked); fill the subchannel with garbage.
            for (i, b) in s[2352..].iter_mut().enumerate() {
                *b = (i as u8) ^ 0x5A;
            }
        }
        Fmt::Mode2 => {
            header(&mut s, lba, 2);
            s[16..24].copy_from_slice(&[0, 0, 8, 0, 0, 0, 8, 0]);
            s[24..2072].copy_from_slice(d);
        }
        Fmt::Mode2_2336 => {
            s[..8].copy_from_slice(&[0, 0, 8, 0, 0, 0, 8, 0]);
            s[8..2056].copy_from_slice(d);
        }
    }
    s
}

/// Encodes an ISO from `lba` as a sequence of sectors.
fn encode(f: Fmt, lba: i64, iso: &[u8]) -> Vec<u8> {
    iso.chunks(2048)
        .enumerate()
        .flat_map(|(i, d)| sector(f, lba + i as i64, d))
        .collect()
}

/// `n` pregap sectors before `lba` (empty data with header).
fn pregap(f: Fmt, lba: i64, n: usize) -> Vec<u8> {
    (0..n)
        .flat_map(|i| sector(f, lba - (n - i) as i64, &[0u8; 2048]))
        .collect()
}

fn audio(n: usize) -> Vec<u8> {
    (0..n * 2352).map(|i| (i * 7 % 251) as u8 | 1).collect()
}

fn sectors(iso: &[u8]) -> u64 {
    (iso.len() / 2048) as u64
}

fn msf(frames: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        frames / 75 / 60,
        frames / 75 % 60,
        frames % 75
    )
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

// ------------------------------------------------------------------ Generators per format

/// cue+bin, one session, one data track (Mode 1/2352).
fn gen_cue_single(dir: &Path) -> PathBuf {
    write(dir, "single.bin", &encode(Fmt::Mode1, 0, &iso1()));
    write(
        dir,
        "single.cue",
        b"FILE \"single.bin\" BINARY\r\n  TRACK 01 MODE1/2352\r\n    INDEX 01 00:00:00\r\n",
    )
}

/// cue with two files and two sessions (Redump style, pregap not in the file).
fn gen_cue_multi(dir: &Path) -> PathBuf {
    write(dir, "multi (Track 1).bin", &encode(Fmt::Mode1, 0, &iso1()));
    write(
        dir,
        "multi (Track 2).bin",
        &encode(Fmt::Mode2, S2 as i64, &iso2()),
    );
    write(
        dir,
        "multi.cue",
        b"REM SESSION 01\nFILE \"multi (Track 1).bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n\
          REM LEAD-OUT 01:30:00\nREM SESSION 02\nREM LEAD-IN 01:00:00\nREM PREGAP 00:02:00\n\
          FILE \"MULTI (TRACK 2).BIN\" BINARY\n  TRACK 02 MODE2/2352\n    INDEX 01 00:00:00\n",
    )
}

/// cue with one file, two sessions, pregap as INDEX 00 in the file, without REM LEAD-*.
fn gen_cue_multi_onefile(dir: &Path) -> PathBuf {
    let n1 = sectors(&iso1());
    let mut bin = encode(Fmt::Mode1, 0, &iso1());
    bin.extend(pregap(Fmt::Mode2, S2 as i64, 150));
    bin.extend(encode(Fmt::Mode2, S2 as i64, &iso2()));
    write(dir, "one.bin", &bin);
    let cue = format!(
        "REM SESSION 01\nFILE \"one.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n\
         REM SESSION 02\n  TRACK 02 MODE2/2352\n    INDEX 00 {}\n    INDEX 01 {}\n",
        msf(n1),
        msf(n1 + 150)
    );
    write(dir, "one.cue", cue.as_bytes())
}

/// CD-Extra-like: data track Mode 2/2336, then audio with PREGAP, audio in a WAVE file.
fn gen_cue_mixed(dir: &Path) -> PathBuf {
    write(dir, "mixed.bin", &encode(Fmt::Mode2_2336, 0, &iso1()));
    let pcm = audio(10);
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
    wav.extend([1, 0, 2, 0, 0x44, 0xAC, 0, 0, 0x10, 0xB1, 2, 0, 4, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend((pcm.len() as u32).to_le_bytes());
    wav.extend(&pcm);
    write(dir, "mixed.wav", &wav);
    write(
        dir,
        "mixed2.bin",
        &encode(Fmt::Cooked, 0, &iso2()[..2048 * 4]),
    );
    write(
        dir,
        "mixed.cue",
        b"CATALOG 0000000000000\nFILE \"mixed.bin\" BINARY\n  TRACK 01 MODE2/2336\n    FLAGS DCP\n    INDEX 01 00:00:00\n\
          FILE \"mixed.wav\" WAVE\n  TRACK 02 AUDIO\n    PREGAP 00:02:00\n    INDEX 01 00:00:00\n\
          FILE \"mixed2.bin\" BINARY\n  TRACK 03 MODE1/2048\n    INDEX 01 00:00:00\n",
    )
}

/// NRG version 2 (CUEX/DAOX/NER5), two sessions, Mode 1/2352 and Mode 2/2352.
fn gen_nrg_v2(dir: &Path) -> PathBuf {
    let (i1, i2) = (iso1(), iso2());
    let mut f = Vec::new();
    let t1 = f.len() as u64;
    f.extend(encode(Fmt::Mode1, 0, &i1));
    let t1e = f.len() as u64;
    let t2p = f.len() as u64;
    f.extend(pregap(Fmt::Mode2, S2 as i64, 150));
    let t2 = f.len() as u64;
    f.extend(encode(Fmt::Mode2, S2 as i64, &i2));
    let t2e = f.len() as u64;
    let desc_at = f.len() as u64;
    let chunk = |f: &mut Vec<u8>, id: &[u8], body: &[u8]| {
        f.extend(id);
        f.extend((body.len() as u32).to_be_bytes());
        f.extend(body);
    };
    let cuex = |entries: &[(u8, u8, u8, i32)]| -> Vec<u8> {
        entries
            .iter()
            .flat_map(|(ctl, t, i, lba)| {
                let mut e = vec![*ctl, *t, *i, 0];
                e.extend(lba.to_be_bytes());
                e
            })
            .collect()
    };
    let daox = |tno: u8, code: u8, ss: u16, pre: u64, start: u64, end: u64| -> Vec<u8> {
        let mut d = vec![0u8; 22];
        d[20] = tno;
        d[21] = tno;
        d.extend([0u8; 12]);
        d.extend(ss.to_be_bytes());
        d.extend([code, 0, 0, 0]);
        d.extend(pre.to_be_bytes());
        d.extend(start.to_be_bytes());
        d.extend(end.to_be_bytes());
        d
    };
    let n1 = sectors(&i1) as i32;
    let n2 = sectors(&i2) as i32;
    chunk(
        &mut f,
        b"CUEX",
        &cuex(&[
            (0x41, 0, 0, -150),
            (0x41, 1, 0, -150),
            (0x41, 1, 1, 0),
            (0x41, 0xAA, 1, n1),
        ]),
    );
    chunk(&mut f, b"DAOX", &daox(1, 0x05, 2352, t1, t1, t1e));
    let s2 = S2 as i32;
    chunk(
        &mut f,
        b"CUEX",
        &cuex(&[
            (0x41, 0, 0, s2 - 150 - 4500),
            (0x41, 2, 0, s2 - 150),
            (0x41, 2, 1, s2),
            (0x41, 0xAA, 1, s2 + n2),
        ]),
    );
    chunk(&mut f, b"DAOX", &daox(2, 0x06, 2352, t2p, t2, t2e));
    chunk(&mut f, b"SINF", &1u32.to_be_bytes());
    chunk(&mut f, b"SINF", &1u32.to_be_bytes());
    chunk(&mut f, b"MTYP", &1u32.to_be_bytes());
    chunk(&mut f, b"END!", &[]);
    f.extend(b"NER5");
    f.extend(desc_at.to_be_bytes());
    write(dir, "v2.nrg", &f)
}

/// NRG version 1 (CUES/DAOI/NERO), one session, Mode 1/2048, with the 300 KiB lead-in usual for Nero.
fn gen_nrg_v1(dir: &Path) -> PathBuf {
    let i1 = iso1();
    let mut f = vec![0u8; 307_200];
    let t1 = f.len() as u32;
    f.extend(&i1);
    let t1e = f.len() as u32;
    let desc_at = f.len() as u32;
    let n1 = sectors(&i1);
    let mut cues = Vec::new();
    for (t, i, lba) in [
        (0u8, 0u8, 0u64),
        (1, 0, 0),
        (1, 1, 150),
        (0xAA, 1, n1 + 150),
    ] {
        let (m, s, fr) = (lba / 75 / 60, lba / 75 % 60, lba % 75);
        cues.extend([0x41, t, i, 0, 0, m as u8, s as u8, fr as u8]);
    }
    f.extend(b"CUES");
    f.extend((cues.len() as u32).to_be_bytes());
    f.extend(&cues);
    let mut dao = vec![0u8; 22];
    dao[20] = 1;
    dao[21] = 1;
    dao.extend([0u8; 12]);
    dao.extend(2048u16.to_be_bytes());
    dao.extend([0x00, 0, 0, 0]);
    for v in [t1, t1, t1e] {
        dao.extend(v.to_be_bytes());
    }
    f.extend(b"DAOI");
    f.extend((dao.len() as u32).to_be_bytes());
    f.extend(&dao);
    f.extend(b"END!\0\0\0\0");
    f.extend(b"NERO");
    f.extend(desc_at.to_be_bytes());
    write(dir, "v1.nrg", &f)
}

/// NRG version 1 TAO (ETNF), Mode 2/2336.
fn gen_nrg_tao(dir: &Path) -> PathBuf {
    let i1 = iso1();
    let mut f = encode(Fmt::Mode2_2336, 0, &i1);
    let desc_at = f.len() as u32;
    let mut e = Vec::new();
    e.extend(0u32.to_be_bytes());
    e.extend((desc_at).to_be_bytes());
    e.extend([0, 0, 0, 0x03]);
    e.extend(0u32.to_be_bytes());
    e.extend(0u32.to_be_bytes());
    f.extend(b"ETNF");
    f.extend((e.len() as u32).to_be_bytes());
    f.extend(&e);
    f.extend(b"END!\0\0\0\0");
    f.extend(b"NERO");
    f.extend(desc_at.to_be_bytes());
    write(dir, "tao.nrg", &f)
}

/// MDS+MDF, two sessions, 2448 bytes per sector (subchannel), pregap not in the MDF.
fn gen_mds(dir: &Path) -> PathBuf {
    let (i1, i2) = (iso1(), iso2());
    let mut mdf = encode(Fmt::Mode1Sub, 0, &i1);
    let off2 = mdf.len() as u64;
    mdf.extend(encode(Fmt::Mode1Sub, S2 as i64, &i2));
    write(dir, "alc.mdf", &mdf);
    let (n1, n2) = (sectors(&i1), sectors(&i2));
    // Layout: header 88, 2 session blocks, per session 3 non-track blocks + 1 track block,
    // 2 extra blocks, 1 file name block, name.
    let sess_off = 88usize;
    let tb_off = sess_off + 2 * 24;
    let extra_off = tb_off + 8 * 80;
    let foot_off = extra_off + 2 * 8;
    let name_off = foot_off + 16;
    let mut b = vec![0u8; name_off];
    b[..16].copy_from_slice(b"MEDIA DESCRIPTOR");
    b[16] = 1;
    b[17] = 3;
    b[0x14..0x16].copy_from_slice(&2u16.to_le_bytes());
    b[0x50..0x54].copy_from_slice(&(sess_off as u32).to_le_bytes());
    let tracks = [(1u8, 0u64, n1, 0u64), (2, S2, n2, off2)];
    for (s, (tno, lba, n, off)) in tracks.iter().enumerate() {
        let sb = sess_off + s * 24;
        let start = if s == 0 { -150i32 } else { *lba as i32 - 150 };
        b[sb..sb + 4].copy_from_slice(&start.to_le_bytes());
        b[sb + 4..sb + 8].copy_from_slice(&((lba + n) as i32).to_le_bytes());
        b[sb + 8..sb + 10].copy_from_slice(&(s as u16 + 1).to_le_bytes());
        b[sb + 10] = 4;
        b[sb + 11] = 3;
        b[sb + 12..sb + 14].copy_from_slice(&(*tno as u16).to_le_bytes());
        b[sb + 14..sb + 16].copy_from_slice(&(*tno as u16).to_le_bytes());
        let blocks = tb_off + s * 4 * 80;
        b[sb + 20..sb + 24].copy_from_slice(&(blocks as u32).to_le_bytes());
        for (k, point) in [0xA0u8, 0xA1, 0xA2].iter().enumerate() {
            let t = blocks + k * 80;
            b[t + 2] = 0x14;
            b[t + 4] = *point;
        }
        let t = blocks + 3 * 80;
        b[t] = 0xAA;
        b[t + 1] = 0x08;
        b[t + 2] = 0x14;
        b[t + 4] = *tno;
        let ex = extra_off + s * 8;
        b[t + 12..t + 16].copy_from_slice(&(ex as u32).to_le_bytes());
        b[t + 16..t + 18].copy_from_slice(&2448u16.to_le_bytes());
        b[t + 36..t + 40].copy_from_slice(&(*lba as u32).to_le_bytes());
        b[t + 40..t + 48].copy_from_slice(&off.to_le_bytes());
        b[t + 48..t + 52].copy_from_slice(&1u32.to_le_bytes());
        b[t + 52..t + 56].copy_from_slice(&(foot_off as u32).to_le_bytes());
        b[ex..ex + 4].copy_from_slice(&150u32.to_le_bytes());
        b[ex + 4..ex + 8].copy_from_slice(&(*n as u32).to_le_bytes());
    }
    b[foot_off..foot_off + 4].copy_from_slice(&(name_off as u32).to_le_bytes());
    b.extend(b"*.mdf\0");
    write(dir, "alc.mds", &b)
}

/// DiscJuggler track block (layout see `cdi.rs`).
#[allow(clippy::too_many_arguments)]
fn cdi_track(
    v35: bool,
    total_tracks: u8,
    session: u32,
    track: u32,
    mode: u32,
    lba: i64,
    pregap: u32,
    length: u32,
    read_mode: u32,
) -> Vec<u8> {
    let mut t = Vec::new();
    if v35 {
        t.extend([0u8; 4]);
    }
    t.extend([0, 0, 1, 0, 0, 0, 255, 255, 255, 255]);
    t.extend([0, 0, 1, 0, 0, 0, 255, 255, 255, 255]);
    t.extend([0, 0, 0, total_tracks]);
    let name = b"C:\\image.cdi";
    t.push(name.len() as u8);
    t.extend(name);
    t.extend([0u8; 19]);
    t.extend(0x8000_0000u32.to_le_bytes());
    t.extend([0u8; 8]);
    t.extend(2u16.to_le_bytes());
    t.extend(pregap.to_le_bytes());
    t.extend(length.to_le_bytes());
    t.extend(0u32.to_le_bytes());
    t.extend([0u8; 2]);
    t.extend(mode.to_le_bytes());
    t.extend([0u8; 4]);
    t.extend(session.to_le_bytes());
    t.extend(track.to_le_bytes());
    t.extend((lba as i32).to_le_bytes());
    t.extend((pregap + length).to_le_bytes());
    t.extend([0u8; 16]);
    t.extend(read_mode.to_le_bytes());
    t.extend([0u8; 29]);
    if v35 {
        t.extend([0u8; 5]);
        t.extend(0xFFFF_FFFFu32.to_le_bytes());
        t.extend([0u8; 78]);
    }
    t
}

/// DiscJuggler 3.5 (offset from the end) or 2.0 (absolute), two sessions, 2352 or 2048.
fn gen_cdi(dir: &Path, v35: bool) -> PathBuf {
    let (i1, i2) = (iso1(), iso2());
    let (n1, n2) = (sectors(&i1) as u32, sectors(&i2) as u32);
    let (fmt, rm) = if v35 {
        (Fmt::Mode1, 2)
    } else {
        (Fmt::Cooked, 0)
    };
    let mut f = pregap(fmt, 0, 150);
    f.extend(encode(fmt, 0, &i1));
    f.extend(pregap(fmt, S2 as i64, 150));
    f.extend(encode(fmt, S2 as i64, &i2));
    let desc_at = f.len() as u64;
    let mut d = Vec::new();
    d.extend(2u16.to_le_bytes());
    for (s, (lba, n)) in [(0i64, n1), (S2 as i64, n2)].iter().enumerate() {
        d.extend(1u16.to_le_bytes());
        d.extend(cdi_track(v35, 2, s as u32, s as u32, 1, *lba, 150, *n, rm));
        d.extend([0u8; 12]);
        if v35 {
            d.push(0);
        }
    }
    // Disc block with the same start marker (must not count as a track).
    d.extend([
        0, 0, 1, 0, 0, 0, 255, 255, 255, 255, 0, 0, 1, 0, 0, 0, 255, 255, 255, 255,
    ]);
    d.extend([0u8; 64]);
    f.extend(&d);
    let version: u32 = if v35 { 0x8000_0006 } else { 0x8000_0004 };
    f.extend(version.to_le_bytes());
    let off = if v35 {
        (f.len() as u64 + 4 - desc_at) as u32
    } else {
        desc_at as u32
    };
    f.extend(off.to_le_bytes());
    write(dir, if v35 { "dj35.cdi" } else { "dj2.cdi" }, &f)
}

/// CloneCD, two sessions; pregap of the second session in the .img (`stored`) or not.
fn gen_ccd(dir: &Path, name: &str, stored: bool) -> PathBuf {
    let (i1, i2) = (iso1(), iso2());
    let (n1, n2) = (sectors(&i1), sectors(&i2));
    let mut img = encode(Fmt::Mode1, 0, &i1);
    if stored {
        img.extend(pregap(Fmt::Mode2, S2 as i64, 150));
    }
    img.extend(encode(Fmt::Mode2, S2 as i64, &i2));
    write(dir, &format!("{name}.img"), &img);
    write(
        dir,
        &format!("{name}.sub"),
        &vec![0u8; (img.len() / 2352) * 96],
    );
    let mut c = String::from(
        "[CloneCD]\r\nVersion=3\r\n[Disc]\r\nTocEntries=8\r\nSessions=2\r\nDataTracksScrambled=0\r\nCDTextLength=0\r\n\
         [Session 1]\r\nPreGapMode=1\r\nPreGapSubC=0\r\n[Session 2]\r\nPreGapMode=2\r\nPreGapSubC=0\r\n",
    );
    let entries = [
        (1, "0xa0", 0x04, 1u64),
        (1, "0xa1", 0x04, 1),
        (1, "0xa2", 0x04, n1),
        (1, "0x01", 0x04, 0),
        (2, "0xa0", 0x04, 2),
        (2, "0xa1", 0x04, 2),
        (2, "0xa2", 0x04, S2 + n2),
        (2, "0x02", 0x04, S2),
    ];
    for (i, (s, p, ctl, plba)) in entries.iter().enumerate() {
        c += &format!(
            "[Entry {i}]\r\nSession={s}\r\nPoint={p}\r\nADR=0x01\r\nControl=0x{ctl:02x}\r\nTrackNo=0\r\nAMin=0\r\nASec=0\r\nAFrame=0\r\nALBA=-150\r\nZero=0\r\nPMin=0\r\nPSec=0\r\nPFrame=0\r\nPLBA={plba}\r\n"
        );
    }
    c += &format!("[TRACK 1]\r\nMODE=1\r\nINDEX 1=0\r\n[TRACK 2]\r\nMODE=2\r\nINDEX 1={S2}\r\n");
    write(dir, &format!("{name}.ccd"), c.as_bytes())
}

/// Bare .bin with 2448-byte sectors.
fn gen_bin_bare(dir: &Path) -> PathBuf {
    write(dir, "bare.img", &encode(Fmt::Mode1Sub, 0, &iso1()))
}

// ------------------------------------------------------------------ Tests

#[test]
fn cue_single_session() {
    let d = tempfile::tempdir().unwrap();
    let p = gen_cue_single(d.path());
    expect(&p, "cue", &[(0, &iso1())], &[0], 2);
    // Specifying the .bin with a .cue next to it → also via the cue sheet.
    expect(
        &d.path().join("single.bin"),
        "cue",
        &[(0, &iso1())],
        &[0],
        2,
    );
}

#[test]
fn cue_multisession_files_and_gaps() {
    let d = tempfile::tempdir().unwrap();
    let (i1, i2) = (iso1(), iso2());
    let p = gen_cue_multi(d.path());
    expect(&p, "cue", &[(0, &i1), (S2, &i2)], &[0, S2], 3);
    let p = gen_cue_multi_onefile(d.path());
    expect(&p, "cue", &[(0, &i1), (S2, &i2)], &[0, S2], 2);
    // ISO header of the second session at the absolute address: PVD at S2+16, root behind it.
    let (dev, _, _) = block(&p);
    let mut pvd = [0u8; 2048];
    dev.read_exact_at((S2 + 16) * 2048, &mut pvd).unwrap();
    assert_eq!(&pvd[1..6], b"CD001");
    let root = u32::from_le_bytes(pvd[158..162].try_into().unwrap()) as u64;
    assert!(root >= S2 && root < dev.size() / 2048);
}

#[test]
fn cue_mixed_mode_wave_audio_zero() {
    let d = tempfile::tempdir().unwrap();
    let p = gen_cue_mixed(d.path());
    let i1 = iso1();
    let n1 = sectors(&i1);
    // Track 2: audio, 150 pregap + 10 sectors; track 3 after it.
    let t3 = n1 + 150 + 10;
    expect(&p, "cue", &[(0, &i1), (t3, &iso2()[..2048 * 4])], &[0], 4);
}

#[test]
fn bare_bin_with_subchannel() {
    let d = tempfile::tempdir().unwrap();
    let p = gen_bin_bare(d.path());
    expect(&p, "bin", &[(0, &iso1())], &[0], 1);
}

#[test]
fn nrg_versions() {
    let d = tempfile::tempdir().unwrap();
    let (i1, i2) = (iso1(), iso2());
    expect(
        &gen_nrg_v2(d.path()),
        "nrg",
        &[(0, &i1), (S2, &i2)],
        &[0, S2],
        1,
    );
    expect(&gen_nrg_v1(d.path()), "nrg", &[(0, &i1)], &[0], 1);
    expect(&gen_nrg_tao(d.path()), "nrg", &[(0, &i1)], &[0], 1);
}

#[test]
fn mds_mdf_both_entry_points() {
    let d = tempfile::tempdir().unwrap();
    let (i1, i2) = (iso1(), iso2());
    let p = gen_mds(d.path());
    expect(&p, "mds", &[(0, &i1), (S2, &i2)], &[0, S2], 2);
    expect(
        &d.path().join("alc.mdf"),
        "mds",
        &[(0, &i1), (S2, &i2)],
        &[0, S2],
        2,
    );
    // MDF alone (without MDS) like a bare .bin; second session not addressable.
    std::fs::remove_file(&p).unwrap();
    let (dev, kind, _) = block(&d.path().join("alc.mdf"));
    assert_eq!(kind, "bin");
    let mut b = vec![0u8; i1.len()];
    dev.read_exact_at(0, &mut b).unwrap();
    assert_eq!(b, i1);
}

#[test]
fn cdi_versions() {
    let d = tempfile::tempdir().unwrap();
    let (i1, i2) = (iso1(), iso2());
    for v35 in [true, false] {
        let p = gen_cdi(d.path(), v35);
        expect(&p, "cdi", &[(0, &i1), (S2, &i2)], &[0, S2], 1);
    }
}

#[test]
fn ccd_pregap_stored_or_not() {
    let d = tempfile::tempdir().unwrap();
    let (i1, i2) = (iso1(), iso2());
    for (name, stored) in [("with", true), ("without", false)] {
        let p = gen_ccd(d.path(), name, stored);
        expect(&p, "ccd", &[(0, &i1), (S2, &i2)], &[0, S2], 3);
        expect(
            &d.path().join(format!("{name}.img")),
            "ccd",
            &[(0, &i1), (S2, &i2)],
            &[0, S2],
            3,
        );
    }
}

#[test]
fn plain_iso_stays_raw() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "plain.iso", &iso1());
    let (_, kind, _) = block(&p);
    assert_eq!(kind, "raw");
}

#[test]
fn cue_cannot_escape_directory() {
    let d = tempfile::tempdir().unwrap();
    let sub = d.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    write(d.path(), "secret.bin", &encode(Fmt::Mode1, 0, &iso1()));
    let p = write(
        &sub,
        "x.cue",
        b"FILE \"../secret.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
    );
    assert!(matches!(open_container(&p), Err(ImageError::NotFound(_))));
}

#[test]
fn audio_only_rejected() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "a.bin", &audio(20));
    let p = write(
        d.path(),
        "a.cue",
        b"FILE \"a.bin\" BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
    );
    assert!(matches!(
        open_container(&p),
        Err(ImageError::Unsupported(_))
    ));
}

// ------------------------------------------------------------------ Robustness

fn exercise(p: &Path) {
    if let Ok(Container::Block { device, .. }) = open_container(p) {
        // Read the start, every session and the end (corrupted sizes can be huge).
        let mut at = vec![0u64, device.size().saturating_sub(1 << 16)];
        at.extend(
            device
                .session_starts()
                .iter()
                .map(|s| s.saturating_mul(2048)),
        );
        let mut buf = vec![0u8; 1 << 20];
        for start in at {
            let n = device.size().saturating_sub(start).min(1 << 20) as usize;
            let _ = device.read_exact_at(start, &mut buf[..n]);
        }
    }
}

/// All generators; returns (directory, entry file, file to corrupt).
fn corpus(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let p = |f: PathBuf, g: &str| (f.clone(), dir.join(g));
    vec![
        p(gen_cue_multi(dir), "multi.cue"),
        p(gen_cue_mixed(dir), "mixed.cue"),
        p(gen_nrg_v2(dir), "v2.nrg"),
        p(gen_nrg_v1(dir), "v1.nrg"),
        p(gen_nrg_tao(dir), "tao.nrg"),
        p(gen_mds(dir), "alc.mds"),
        p(gen_cdi(dir, true), "dj35.cdi"),
        p(gen_cdi(dir, false), "dj2.cdi"),
        p(gen_ccd(dir, "fz", true), "fz.ccd"),
        p(gen_bin_bare(dir), "bare.img"),
    ]
}

#[test]
fn hostile_descriptors_never_panic() {
    let d = tempfile::tempdir().unwrap();
    let mut seed = 0x9E37_79B9u64;
    for (entry, target) in corpus(d.path()) {
        let orig = std::fs::read(&target).unwrap();
        // For large files with the description at the end (nrg, cdi), the end counts.
        let tail = orig.len().saturating_sub(4096);
        let region =
            if tail > 0 && !matches!(target.extension().and_then(|e| e.to_str()), Some("img")) {
                tail..orig.len()
            } else {
                0..orig.len().min(8192)
            };
        let mut cuts: Vec<usize> = (0..24).map(|i| orig.len() * i / 24).collect();
        cuts.extend([
            1,
            7,
            64,
            orig.len().saturating_sub(1),
            orig.len().saturating_sub(13),
        ]);
        cuts.extend((0..16).map(|i| region.start + (region.end - region.start) * i / 16));
        for cut in cuts {
            std::fs::write(&target, &orig[..cut.min(orig.len())]).unwrap();
            exercise(&entry);
        }
        for round in 0..40 {
            let mut b = orig.clone();
            for _ in 0..(1 + round % 8) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = region.start + (seed as usize) % (region.end - region.start).max(1);
                if let Some(x) = b.get_mut(i) {
                    *x = if round % 3 == 0 {
                        0xFF
                    } else {
                        *x ^ ((seed >> 32) as u8 | 1)
                    };
                }
            }
            std::fs::write(&target, &b).unwrap();
            exercise(&entry);
        }
        std::fs::write(&target, &orig).unwrap();
    }
}

/// Writes the generated containers for cross-checking with third-party tools.
#[test]
fn export_for_cross_check() {
    let Some(dir) = std::env::var_os("CDIMAGE_EXPORT") else {
        return;
    };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    gen_cue_single(&dir);
    gen_cue_multi(&dir);
    gen_cue_mixed(&dir);
    gen_nrg_v1(&dir);
    gen_nrg_v2(&dir);
    gen_mds(&dir);
    gen_cdi(&dir, true);
    gen_ccd(&dir, "with", true);
    gen_bin_bare(&dir);
    write(&dir, "s1.iso", &iso1());
    write(&dir, "s2.iso", &iso2());
}

/// Full chain (ADR 0026): raw format → session starts → ISO 9660 reads the last session.
#[test]
fn whole_chain_reads_last_session() {
    let d = tempfile::tempdir().unwrap();
    for (p, kind) in [
        (gen_cue_multi(d.path()), "cue"),
        (gen_nrg_v2(d.path()), "nrg"),
        (gen_mds(d.path()), "mds"),
        (gen_cdi(d.path(), true), "cdi"),
    ] {
        let src = flown6_image::open_image(&p).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert!(src.kind().starts_with(kind), "{}", src.kind());
        assert!(src.kind().ends_with("iso9660"), "{}", src.kind());
        let paths: Vec<&str> = src.entries().iter().map(|e| e.path.as_str()).collect();
        for want in ["hallo.txt", "docs/b.txt", "docs/a.bin", "neu.txt"] {
            assert!(paths.contains(&want), "{kind}: {paths:?}");
        }
        let mut v = Vec::new();
        src.open("docs/a.bin").unwrap().read_to_end(&mut v).unwrap();
        assert_eq!(v, vec![b'A'; 5000], "{kind}");
    }
}
