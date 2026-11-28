//! E01 writer: Expert Witness Format 1 (EWF1 variant with `header2`), own implementation based on
//! the public format description (libyal "Expert Witness Compression Format", GFDL-1.3-or-later,
//! format knowledge only; see THIRD_PARTY_LICENSES).
//!
//! First segment: file header, `header2` (twice), `header`, `volume`, then groups of `sectors`
//! (chunk data), `table` and `table2` (copy). Further segments start with `data` (copy of
//! `volume`) and end like the first one with `next`; the last one ends with `error2` (unreadable sectors),
//! `digest` (MD5 + SHA-1), `hash` (MD5) and `done`.
//!
//! Chunks (default 64 sectors = 32 KiB) are zlib-compressed if that makes them smaller, otherwise stored raw
//! with an appended Adler-32 checksum. Table entries are 31-bit offsets relative to the
//! base offset of the table (bit 31 = compressed, base offset = start of the `sectors` section, as
//! in the E01 format from version 6). A group holds at most [`MAX_TABLE`] chunks (< 2 GiB), so segments
//! themselves may be arbitrarily large (4, 8, 16, 64 GB or no segmentation at all).
//!
//! Resuming (ADR 0065): after every closed group (table written) and every new
//! segment the state is saved ([`EwfState`]). If the acquisition aborts (target full, disk
//! gone), the last segment is truncated to this state; [`EwfWriter::resume`] reads the
//! saved chunks back (hashes), checks them and continues writing in the same segment.

use crate::hash::adler32;
use crate::source::SourceInfo;
use crate::util::{ChunkPool, Finish, ImageWriter, Suspended, now_secs, utc, uuid, zlib};
use crate::{Compression, Metadata, TOOL};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const SIG: &[u8; 8] = b"EVF\x09\x0d\x0a\xff\x00";
const DESC: u64 = 76;
/// At most this many entries per table (limit of older EWF1 versions, accepted by all readers).
const MAX_TABLE: usize = 16_375;
/// A group is closed after this many chunks (64 MiB with 32 KiB chunks): every
/// closed group is a saved state for resuming (ADR 0065).
const GROUP_CHUNKS: usize = 2048;
/// Largest extent of a group (`sectors` section) in bytes: table entries are
/// 31-bit offsets from its start. Small in the module tests so that the split is tested.
#[cfg(not(test))]
const GROUP_LIMIT: u64 = 0x7fff_ffff;
#[cfg(test)]
const GROUP_LIMIT: u64 = 4 << 20;
/// Smallest segment size.
pub const MIN_SEGMENT: u64 = 16 << 20;

pub struct EwfOptions {
    pub compression: Compression,
    /// Size of a segment in bytes (at least [`MIN_SEGMENT`]); `0` = no segmentation.
    pub segment_size: u64,
    pub sector_size: u32,
    pub sectors_per_chunk: u32,
    /// Media size in bytes; a multiple of the sector size.
    pub media_size: u64,
}

struct Group {
    /// Start of the `sectors` section = base offset of the table.
    desc_off: u64,
    entries: Vec<u32>,
}

pub struct EwfWriter {
    first: PathBuf,
    files: Vec<PathBuf>,
    out: Option<BufWriter<File>>,
    pos: u64,
    group: Option<Group>,
    chunk: usize,
    compression: Compression,
    max_seg: u64,
    /// Start of a chunk that is not complete yet.
    pending: Vec<u8>,
    /// Compresses the chunks in parallel, in order (see [`ChunkPool`]).
    pool: ChunkPool<Encoded>,
    volume: Vec<u8>,
    header: Vec<u8>,
    header2: Vec<u8>,
    stored: u64,
    /// Raw data (bytes) in closed groups or in the open group.
    raw_closed: u64,
    raw_group: u64,
    chunks_closed: u64,
    /// Last saved state (for resuming).
    checkpoint: Option<EwfState>,
}

/// Saved state of an E01 for resuming: all data up to here is in complete
/// groups (data + table) of segments 1 … `segments`; the last one ends at `last_len`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EwfState {
    pub segments: usize,
    pub last_len: u64,
    /// Raw data (bytes from 0) in this state.
    pub raw: u64,
    pub chunks: u64,
    pub stored: u64,
    pub chunk: usize,
    pub compression: Compression,
    pub max_seg: u64,
    /// `volume` section (hex), for the `data` copy of further segments.
    pub volume: String,
}

/// Extension of segment `n` (1-based): E01..E99, EAA..EZZ, FAA.. (like libewf).
pub fn segment_ext(n: usize) -> Option<String> {
    if n == 0 {
        return None;
    }
    if n < 100 {
        return Some(format!("E{n:02}"));
    }
    let x = n - 100;
    let lead = b'E'.checked_add(u8::try_from(x / 676).ok()?)?;
    if lead > b'Z' {
        return None;
    }
    let s = [lead, b'A' + ((x / 26) % 26) as u8, b'A' + (x % 26) as u8];
    Some(String::from_utf8_lossy(&s).into_owned())
}

/// `fall` or `fall.E01` → `fall.E01`.
pub fn first_segment(path: &Path) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("e01") => path.with_extension("E01"),
        _ => {
            let mut s = path.as_os_str().to_os_string();
            s.push(".E01");
            PathBuf::from(s)
        }
    }
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ").trim().to_string()
}

fn os_name() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

/// `header`: ASCII, zlib (EWF1). Dates as "year month day hour minute second".
fn header_text(meta: &Metadata, when: i64, comp: Compression) -> Vec<u8> {
    let (y, mo, d, h, mi, s) = utc(when);
    let date = format!("{y} {mo} {d} {h} {mi} {s}");
    let r = match comp {
        Compression::None => "n",
        Compression::Best | Compression::Deflate => "b",
        _ => "f",
    };
    let text = format!(
        "1\r\nmain\r\nc\tn\ta\te\tt\tav\tov\tm\tu\tp\tr\r\n{}\t{}\t{}\t{}\t{}\t{}\t{}\t{date}\t{date}\t0\t{r}\r\n\r\n",
        clean(&meta.case_number),
        clean(&meta.evidence_number),
        clean(&meta.description),
        clean(&meta.examiner),
        clean(&meta.notes),
        TOOL,
        os_name(),
    );
    zlib(text.as_bytes(), Compression::Best)
}

/// `header2`: UTF-16LE with BOM, zlib (newer EWF1 variants). Dates as Unix time.
fn header2_text(meta: &Metadata, when: i64) -> Vec<u8> {
    let text = format!(
        "1\nmain\na\tc\tn\te\tt\tav\tov\tm\tu\tp\tdc\n{}\t{}\t{}\t{}\t{}\t{}\t{}\t{when}\t{when}\t0\t\n\n",
        clean(&meta.description),
        clean(&meta.case_number),
        clean(&meta.evidence_number),
        clean(&meta.examiner),
        clean(&meta.notes),
        TOOL,
        os_name(),
    );
    let mut b = vec![0xff, 0xfe];
    for u in text.encode_utf16() {
        b.extend_from_slice(&u.to_le_bytes());
    }
    zlib(&b, Compression::Best)
}

fn volume_data(o: &EwfOptions, src: &SourceInfo) -> Vec<u8> {
    let mut v = vec![0u8; 1052];
    let bps = u64::from(o.sector_size);
    let chunk = bps * u64::from(o.sectors_per_chunk);
    let sectors = o.media_size / bps;
    let chunks = o.media_size.div_ceil(chunk);
    v[0] = if src.removable { 0x00 } else { 0x01 };
    v[4..8].copy_from_slice(&(chunks.min(u64::from(u32::MAX)) as u32).to_le_bytes());
    v[8..12].copy_from_slice(&o.sectors_per_chunk.to_le_bytes());
    v[12..16].copy_from_slice(&o.sector_size.to_le_bytes());
    v[16..24].copy_from_slice(&sectors.to_le_bytes());
    // Media flags: image file, physical disk.
    v[36] = 0x01
        | if matches!(src.kind.as_str(), "disk") {
            0x02
        } else {
            0
        };
    v[52] = match o.compression {
        Compression::None => 0,
        Compression::Best | Compression::Deflate => 2,
        _ => 1,
    };
    v[56..60].copy_from_slice(&o.sectors_per_chunk.to_le_bytes());
    let guid = uuid(&src.path).replace('-', "");
    for i in 0..16 {
        v[64 + i] = u8::from_str_radix(&guid[2 * i..2 * i + 2], 16).unwrap_or(0);
    }
    let c = adler32(&v[..1048]);
    v[1048..1052].copy_from_slice(&c.to_le_bytes());
    v
}

fn descriptor(kind: &str, next: u64, size: u64) -> [u8; 76] {
    let mut d = [0u8; 76];
    let k = kind.as_bytes();
    d[..k.len().min(16)].copy_from_slice(&k[..k.len().min(16)]);
    d[16..24].copy_from_slice(&next.to_le_bytes());
    d[24..32].copy_from_slice(&size.to_le_bytes());
    let c = adler32(&d[..72]);
    d[72..76].copy_from_slice(&c.to_le_bytes());
    d
}

/// An encoded chunk: (bytes as stored, compressed, raw length).
type Encoded = (Vec<u8>, bool, usize);

/// Encode a chunk → (bytes, compressed).
fn encode(c: &[u8], comp: Compression) -> (Vec<u8>, bool) {
    let mut sum = None;
    if comp != Compression::None {
        let z = zlib(c, comp);
        if z.len() < c.len() {
            return (z, true);
        }
        // A zlib stream ends with the Adler-32 of its input (big endian): incompressible
        // chunks (media, encrypted data) do not need a second pass for the checksum.
        if let Some(t) = z.len().checked_sub(4).and_then(|n| z.get(n..)) {
            sum = t.try_into().ok().map(u32::from_be_bytes);
        }
    }
    let mut v = Vec::with_capacity(c.len() + 4);
    v.extend_from_slice(c);
    v.extend_from_slice(&sum.unwrap_or_else(|| adler32(c)).to_le_bytes());
    (v, false)
}

fn encoder(comp: Compression) -> ChunkPool<Encoded> {
    ChunkPool::new(move |c: &[u8]| {
        let (b, z) = encode(c, comp);
        (b, z, c.len())
    })
}

impl EwfWriter {
    pub fn create(
        path: &Path,
        o: EwfOptions,
        meta: &Metadata,
        src: &SourceInfo,
    ) -> io::Result<EwfWriter> {
        if o.sector_size == 0
            || o.sectors_per_chunk == 0
            || !o.media_size.is_multiple_of(u64::from(o.sector_size))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid EWF geometry",
            ));
        }
        let when = now_secs();
        let compression = o.compression.effective(crate::Format::E01);
        let mut w = EwfWriter {
            first: first_segment(path),
            files: Vec::new(),
            out: None,
            pos: 0,
            group: None,
            chunk: (o.sector_size * o.sectors_per_chunk) as usize,
            compression,
            max_seg: if o.segment_size == 0 {
                u64::MAX
            } else {
                o.segment_size.max(MIN_SEGMENT)
            },
            pending: Vec::new(),
            pool: encoder(compression),
            volume: volume_data(&o, src),
            header: header_text(meta, when, o.compression),
            header2: header2_text(meta, when),
            stored: 0,
            raw_closed: 0,
            raw_group: 0,
            chunks_closed: 0,
            checkpoint: None,
        };
        w.open_segment()?;
        Ok(w)
    }

    fn segment_path(&self, n: usize) -> io::Result<PathBuf> {
        let ext = segment_ext(n)
            .ok_or_else(|| io::Error::other("too many E01 segments – increase the segment size"))?;
        Ok(self.first.with_extension(ext))
    }

    fn out(&mut self) -> io::Result<&mut BufWriter<File>> {
        self.out
            .as_mut()
            .ok_or_else(|| io::Error::other("no open segment"))
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.out()?.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    /// Section with data; `next` points to what comes after it.
    fn section(&mut self, kind: &str, data: &[u8]) -> io::Result<()> {
        let size = DESC + data.len() as u64;
        let d = descriptor(kind, self.pos + size, size);
        self.put(&d)?;
        self.put(data)
    }

    /// `next` or `done`: points to itself.
    fn last_section(&mut self, kind: &str) -> io::Result<()> {
        let d = descriptor(kind, self.pos, DESC);
        self.put(&d)
    }

    fn open_segment(&mut self) -> io::Result<()> {
        let n = self.files.len() + 1;
        let p = self.segment_path(n)?;
        let f = File::options()
            .write(true)
            .create_new(true)
            .open(&p)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(e.kind(), format!("{} already exists", p.display()))
                } else {
                    e
                }
            })?;
        self.files.push(p);
        self.out = Some(BufWriter::with_capacity(4 << 20, f));
        self.pos = 0;
        let mut h = [0u8; 13];
        h[..8].copy_from_slice(SIG);
        h[8] = 1;
        h[9..11].copy_from_slice(&(n as u16).to_le_bytes());
        self.put(&h)?;
        if n == 1 {
            let h2 = self.header2.clone();
            self.section("header2", &h2)?;
            self.section("header2", &h2)?;
            let h1 = self.header.clone();
            self.section("header", &h1)?;
            let v = self.volume.clone();
            self.section("volume", &v)?;
        } else {
            let v = self.volume.clone();
            self.section("data", &v)?;
        }
        self.save_checkpoint()
    }

    /// Save state: everything written so far is in the file (not only in the buffer).
    fn save_checkpoint(&mut self) -> io::Result<()> {
        self.out()?.flush()?;
        self.checkpoint = Some(EwfState {
            segments: self.files.len(),
            last_len: self.pos,
            raw: self.raw_closed,
            chunks: self.chunks_closed,
            stored: self.stored,
            chunk: self.chunk,
            compression: self.compression,
            max_seg: self.max_seg,
            volume: crate::hash::hex(&self.volume),
        });
        Ok(())
    }

    fn reserve() -> u64 {
        2 * (DESC + 28 + 4 * MAX_TABLE as u64) + 8 * DESC + 4096
    }

    fn add_chunk(&mut self, bytes: &[u8], compressed: bool, raw: usize) -> io::Result<()> {
        let fits = self
            .pos
            .saturating_add(bytes.len() as u64 + Self::reserve())
            <= self.max_seg;
        if !fits
            && (self.group.as_ref().is_some_and(|g| !g.entries.is_empty())
                || self.files.len() > 1
                || self.pos > 4096)
        {
            self.close_group()?;
            self.last_section("next")?;
            self.close_file()?;
            self.open_segment()?;
        }
        // Table entries are 31-bit offsets from the group start. With large chunks (4Kn disks:
        // 64 × 4096 = 256 KiB) 2 GiB is reached long before MAX_TABLE entries: close the group
        // earlier, otherwise the acquisition would fail in the middle of the disk.
        if self
            .group
            .as_ref()
            .is_some_and(|g| self.pos - g.desc_off + bytes.len() as u64 > GROUP_LIMIT)
        {
            self.close_group()?;
        }
        if self.group.is_none() {
            let off = self.pos;
            self.put(&[0u8; 76])?;
            self.group = Some(Group {
                desc_off: off,
                entries: Vec::with_capacity(GROUP_CHUNKS),
            });
        }
        if let Some(g) = self.group.as_mut() {
            // Relative to the base offset; a group is at most MAX_TABLE × (chunk + 4) < 2 GiB.
            let rel = u32::try_from(self.pos - g.desc_off)
                .ok()
                .filter(|r| *r <= 0x7fff_ffff)
                .ok_or_else(|| io::Error::other("E01 table: chunk offset exceeds 31 bits"))?;
            g.entries
                .push(rel | if compressed { 0x8000_0000 } else { 0 });
        }
        self.put(bytes)?;
        self.stored += bytes.len() as u64;
        self.raw_group += raw as u64;
        if self
            .group
            .as_ref()
            .is_some_and(|g| g.entries.len() >= GROUP_CHUNKS.min(MAX_TABLE))
        {
            self.close_group()?;
        }
        Ok(())
    }

    fn close_group(&mut self) -> io::Result<()> {
        let Some(g) = self.group.take() else {
            return Ok(());
        };
        // Fill in the sectors descriptor.
        let end = self.pos;
        let d = descriptor("sectors", end, end - g.desc_off);
        {
            let out = self.out()?;
            out.flush()?;
            let f = out.get_mut();
            f.seek(SeekFrom::Start(g.desc_off))?;
            f.write_all(&d)?;
            f.seek(SeekFrom::Start(end))?;
        }
        let mut t = Vec::with_capacity(28 + 4 * g.entries.len());
        t.extend_from_slice(&(g.entries.len() as u32).to_le_bytes());
        t.extend_from_slice(&[0u8; 4]);
        t.extend_from_slice(&g.desc_off.to_le_bytes());
        t.extend_from_slice(&[0u8; 4]);
        let c = adler32(&t[..20]);
        t.extend_from_slice(&c.to_le_bytes());
        let start = t.len();
        for e in &g.entries {
            t.extend_from_slice(&e.to_le_bytes());
        }
        let c = adler32(&t[start..]);
        t.extend_from_slice(&c.to_le_bytes());
        self.section("table", &t)?;
        self.section("table2", &t)?;
        self.raw_closed += std::mem::take(&mut self.raw_group);
        self.chunks_closed += g.entries.len() as u64;
        self.save_checkpoint()
    }

    fn close_file(&mut self) -> io::Result<()> {
        if let Some(mut o) = self.out.take() {
            o.flush()?;
            o.get_ref().sync_all()?;
        }
        Ok(())
    }

    /// Queues a complete chunk for compression and writes the chunks that are done (in order).
    /// Waits only if the compression queue is full.
    fn queue(&mut self, c: Vec<u8>) -> io::Result<()> {
        while self.pool.full() {
            match self.pool.next(true)? {
                Some((b, z, raw)) => self.add_chunk(&b, z, raw)?,
                None => break,
            }
        }
        self.pool.submit(c)?;
        while let Some((b, z, raw)) = self.pool.next(false)? {
            self.add_chunk(&b, z, raw)?;
        }
        Ok(())
    }

    /// Writes all chunks still being compressed.
    fn drain(&mut self) -> io::Result<()> {
        while let Some((b, z, raw)) = self.pool.next(true)? {
            self.add_chunk(&b, z, raw)?;
        }
        Ok(())
    }

    /// Resumes an interrupted E01. `first`: first segment at the (possibly new) target; the
    /// segments 2 … are next to it. The saved chunks are read back, checked
    /// (Adler-32 or zlib) and passed to `hash`; only then is the last segment truncated to the
    /// state. If anything does not match, everything stays unchanged.
    pub fn resume(
        first: &Path,
        st: &EwfState,
        hash: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<EwfWriter> {
        let mut w = EwfWriter {
            first: first_segment(first),
            files: Vec::new(),
            out: None,
            pos: st.last_len,
            group: None,
            chunk: st.chunk,
            compression: st.compression,
            max_seg: st.max_seg,
            pending: Vec::new(),
            pool: encoder(st.compression),
            volume: unhex(&st.volume)
                .filter(|v| v.len() == 1052)
                .ok_or_else(|| invalid("Resume state: invalid volume section".into()))?,
            header: Vec::new(),
            header2: Vec::new(),
            stored: st.stored,
            raw_closed: st.raw,
            raw_group: 0,
            chunks_closed: st.chunks,
            checkpoint: Some(st.clone()),
        };
        if st.segments == 0 || st.chunk == 0 {
            return Err(invalid("Resume state without segments".into()));
        }
        for n in 1..=st.segments {
            let p = w.segment_path(n)?;
            if !p.is_file() {
                return Err(invalid(format!("Segment {} missing", p.display())));
            }
            w.files.push(p);
        }
        let mut open = |p: &Path| -> io::Result<(File, u64)> {
            let f = File::open(p)?;
            let len = f.metadata()?.len();
            Ok((f, len))
        };
        let (chunks, raw) = rehash(&w.files, Some(st.last_len), st.chunk, &mut open, hash)?;
        if chunks != st.chunks || raw != st.raw {
            return Err(invalid(format!(
                "Partial E01 does not match the resume state ({chunks} chunks/{raw} bytes read, {} chunks/{} bytes expected)",
                st.chunks, st.raw
            )));
        }
        // Remove further segments (started after the state was saved). Only files that are
        // EWF segments with exactly that segment number: anything else under such a name was
        // not written by this acquisition and is never deleted (the start refuses such names).
        for n in st.segments + 1.. {
            let Ok(p) = w.segment_path(n) else { break };
            if !p.exists() {
                break;
            }
            if !is_segment_no(&p, n) {
                return Err(invalid(format!(
                    "{} exists but is not a segment of this image – it is not removed; move it away and resume again",
                    p.display()
                )));
            }
            std::fs::remove_file(&p)?;
        }
        let last = w.files.last().cloned().unwrap_or_default();
        let mut f = File::options().write(true).open(&last)?;
        f.set_len(st.last_len)?;
        f.seek(SeekFrom::Start(st.last_len))?;
        w.out = Some(BufWriter::with_capacity(4 << 20, f));
        Ok(w)
    }
}

/// Whether `p` starts like an EWF segment file with segment number `n` (as this writer
/// writes them).
fn is_segment_no(p: &Path, n: usize) -> bool {
    let mut h = [0u8; 13];
    File::open(p)
        .and_then(|mut f| f.read_exact(&mut h))
        .is_ok_and(|()| &h[..8] == SIG && usize::from(u16::from_le_bytes([h[9], h[10]])) == n)
}

fn invalid(m: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    b.chunks(2)
        .map(|p| {
            let hi = (p[0] as char).to_digit(16)?;
            let lo = (p[1] as char).to_digit(16)?;
            Some((hi * 16 + lo) as u8)
        })
        .collect()
}

fn read_at<R: Read + Seek>(f: &mut R, off: u64, buf: &mut [u8]) -> io::Result<()> {
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(buf)
}

/// Reads the chunks of all complete groups (section chain up to `last_len` in the last
/// segment, or to its end) in order, checks them and passes the raw data to `hash`. Returns
/// (chunks, bytes).
fn rehash<R: Read + Seek>(
    files: &[PathBuf],
    last_len: Option<u64>,
    chunk: usize,
    open: &mut dyn FnMut(&Path) -> io::Result<(R, u64)>,
    hash: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<(u64, u64)> {
    let (mut chunks, mut raw) = (0u64, 0u64);
    let max = chunk as u64 + 4 + chunk as u64 / 8 + 1024;
    let mut data = Vec::new();
    let mut out = Vec::with_capacity(chunk);
    // One inflater for all chunks (reset per chunk) instead of a new one per chunk.
    let mut z = flate2::Decompress::new(true);
    for (i, p) in files.iter().enumerate() {
        let (mut f, flen) = open(p)?;
        let limit = match last_len {
            Some(l) if i + 1 == files.len() => l,
            _ => flen,
        };
        if limit > flen {
            return Err(invalid(format!(
                "{} is shorter than when interrupted ({flen} instead of at least {limit} bytes)",
                p.display()
            )));
        }
        let mut off = 13u64;
        let mut sectors_end = 0u64;
        while off + DESC <= limit {
            let mut d = [0u8; DESC as usize];
            read_at(&mut f, off, &mut d)?;
            let kind_len = d[..16].iter().position(|b| *b == 0).unwrap_or(16);
            let kind = std::str::from_utf8(&d[..kind_len]).unwrap_or("");
            let next = u64::from_le_bytes(d[16..24].try_into().unwrap_or_default());
            let size = u64::from_le_bytes(d[24..32].try_into().unwrap_or_default());
            match kind {
                "sectors" => sectors_end = off.saturating_add(size),
                "table" => {
                    let end = off.saturating_add(size);
                    if size < DESC + 24 || end > limit || size > 64 << 20 {
                        return Err(invalid(format!(
                            "{}: table at byte {off} incomplete",
                            p.display()
                        )));
                    }
                    let mut t = vec![0u8; (size - DESC) as usize];
                    read_at(&mut f, off + DESC, &mut t)?;
                    let count = u32::from_le_bytes(t[0..4].try_into().unwrap_or_default()) as usize;
                    let base = u64::from_le_bytes(t[8..16].try_into().unwrap_or_default());
                    if 24 + 4 * count > t.len() {
                        return Err(invalid(format!(
                            "{}: table at byte {off} too short",
                            p.display()
                        )));
                    }
                    let entry = |j: usize| {
                        let e = u32::from_le_bytes(
                            t[24 + 4 * j..28 + 4 * j].try_into().unwrap_or_default(),
                        );
                        (base + u64::from(e & 0x7fff_ffff), e & 0x8000_0000 != 0)
                    };
                    for j in 0..count {
                        let (start, compressed) = entry(j);
                        let stop = if j + 1 < count {
                            entry(j + 1).0
                        } else {
                            sectors_end
                        };
                        if stop <= start || stop - start > max || stop > limit {
                            return Err(invalid(format!(
                                "{}: Chunk {} unplausibel",
                                p.display(),
                                chunks + 1
                            )));
                        }
                        data.resize((stop - start) as usize, 0);
                        read_at(&mut f, start, &mut data)?;
                        out.clear();
                        if compressed {
                            z.reset(true);
                            out.reserve(chunk + 1);
                            let status = z
                                .decompress_vec(&data, &mut out, flate2::FlushDecompress::Finish)
                                .map_err(|e| {
                                    invalid(format!(
                                        "{}: chunk {} not decompressible: {e}",
                                        p.display(),
                                        chunks + 1
                                    ))
                                })?;
                            if status != flate2::Status::StreamEnd {
                                return Err(invalid(format!(
                                    "{}: chunk {} incomplete or larger than a chunk",
                                    p.display(),
                                    chunks + 1
                                )));
                            }
                        } else {
                            let n = data.len().saturating_sub(4);
                            let sum = u32::from_le_bytes(data[n..].try_into().unwrap_or_default());
                            if data.len() < 4 || adler32(&data[..n]) != sum {
                                return Err(invalid(format!(
                                    "{}: checksum of chunk {} wrong",
                                    p.display(),
                                    chunks + 1
                                )));
                            }
                            out.extend_from_slice(&data[..n]);
                        }
                        if out.is_empty() || out.len() > chunk {
                            return Err(invalid(format!(
                                "{}: chunk {} has {} bytes",
                                p.display(),
                                chunks + 1,
                                out.len()
                            )));
                        }
                        hash(&out)?;
                        chunks += 1;
                        raw += out.len() as u64;
                    }
                }
                "next" | "done" => break,
                _ => {}
            }
            if next <= off {
                break;
            }
            off = next;
        }
    }
    Ok((chunks, raw))
}

/// `error2` entries (first sector, sector count; both 32 bit in EWF1) and the number of
/// unreadable sectors they cannot express. Long ranges are split; ranges starting at sector
/// 2^32 or later cannot be listed in EWF1 – they are in the report and the map.
pub fn error2_entries(bad: &[(u64, u64)], bps: u64) -> (Vec<(u32, u32)>, u64) {
    let max = u64::from(u32::MAX);
    let bps = bps.max(1);
    let mut out = Vec::new();
    let mut unlisted = 0u64;
    for (off, len) in bad {
        let mut s = off / bps;
        let end = (off + len).div_ceil(bps);
        while s < end && s <= max {
            let n = (end - s).min(max);
            out.push((s as u32, n as u32));
            s += n;
        }
        unlisted += end.saturating_sub(s);
    }
    (out, unlisted)
}

impl EwfWriter {
    fn finish_inner(&mut self, fin: &Finish) -> io::Result<Vec<PathBuf>> {
        if !self.pending.is_empty() {
            let last = std::mem::take(&mut self.pending);
            self.queue(last)?;
        }
        self.drain()?;
        self.close_group()?;
        let bps = u64::from(u32::from_le_bytes(
            self.volume[12..16].try_into().unwrap_or([0, 2, 0, 0]),
        ))
        .max(1);
        if !fin.bad.is_empty() {
            let mut e2 = vec![0u8; 520];
            let (entries, _) = error2_entries(fin.bad, bps);
            e2[..4].copy_from_slice(&(entries.len() as u32).to_le_bytes());
            let c = adler32(&e2[..516]);
            e2[516..520].copy_from_slice(&c.to_le_bytes());
            let start = e2.len();
            for (s, n) in &entries {
                e2.extend_from_slice(&s.to_le_bytes());
                e2.extend_from_slice(&n.to_le_bytes());
            }
            let c = adler32(&e2[start..]);
            e2.extend_from_slice(&c.to_le_bytes());
            self.section("error2", &e2)?;
        }
        let md5 = fin.digests.md5_bytes().unwrap_or([0; 16]);
        let sha1 = fin.digests.sha1_bytes().unwrap_or([0; 20]);
        let mut dg = vec![0u8; 80];
        dg[..16].copy_from_slice(&md5);
        dg[16..36].copy_from_slice(&sha1);
        let c = adler32(&dg[..76]);
        dg[76..80].copy_from_slice(&c.to_le_bytes());
        self.section("digest", &dg)?;
        let mut hs = vec![0u8; 36];
        hs[..16].copy_from_slice(&md5);
        let c = adler32(&hs[..32]);
        hs[32..36].copy_from_slice(&c.to_le_bytes());
        self.section("hash", &hs)?;
        self.last_section("done")?;
        self.close_file()?;
        Ok(std::mem::take(&mut self.files))
    }
}

impl ImageWriter for EwfWriter {
    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        // Complete a chunk begun by the previous call first.
        if !self.pending.is_empty() {
            let take = (self.chunk - self.pending.len()).min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.pending.len() < self.chunk {
                return Ok(());
            }
            let c = std::mem::take(&mut self.pending);
            self.queue(c)?;
        }
        while data.len() >= self.chunk {
            let mut c = self.pool.buffer();
            c.extend_from_slice(&data[..self.chunk]);
            self.queue(c)?;
            data = &data[self.chunk..];
        }
        self.pending.extend_from_slice(data);
        Ok(())
    }

    fn finish(mut self: Box<Self>, fin: &Finish) -> io::Result<Vec<PathBuf>> {
        // If finalizing fails (e.g. target full), no half image is left behind.
        match self.finish_inner(fin) {
            Ok(files) => Ok(files),
            Err(e) => {
                self.abort();
                Err(e)
            }
        }
    }

    fn finish_or_suspend(
        mut self: Box<Self>,
        fin: &Finish,
    ) -> Result<Vec<PathBuf>, (io::Error, Option<Suspended>)> {
        match self.finish_inner(fin) {
            Ok(files) => Ok(files),
            Err(e) => Err((e, self.suspend())),
        }
    }

    fn abort(mut self: Box<Self>) {
        self.out = None;
        for f in &self.files {
            let _ = std::fs::remove_file(f);
        }
    }

    fn suspend(mut self: Box<Self>) -> Option<Suspended> {
        let Some(cp) = self.checkpoint.clone() else {
            self.abort();
            return None;
        };
        // Discard the buffer (whatever it still writes is dropped by the truncation).
        self.out = None;
        for f in self.files.iter().skip(cp.segments) {
            let _ = std::fs::remove_file(f);
        }
        let cut = self
            .files
            .get(cp.segments.wrapping_sub(1))
            .ok_or_else(|| io::Error::other("no segment"))
            .and_then(|last| {
                let f = File::options().write(true).open(last)?;
                f.set_len(cp.last_len)?;
                f.sync_all()
            });
        if cut.is_err() {
            self.abort();
            return None;
        }
        Some(Suspended {
            kept: cp.raw,
            state: serde_json::to_value(&cp).ok(),
        })
    }

    fn checkpoint(&mut self) -> io::Result<Option<Suspended>> {
        let Some(cp) = self.checkpoint.clone() else {
            return Ok(None);
        };
        // The state was flushed to the file when it was saved; earlier segments were
        // fsynced when they were closed. Only the open segment still needs it.
        if cp.segments == self.files.len()
            && let Some(o) = self.out.as_ref()
        {
            o.get_ref().sync_data()?;
        }
        Ok(serde_json::to_value(&cp).ok().map(|state| Suspended {
            kept: cp.raw,
            state: Some(state),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `error2` has 32-bit fields: long ranges are split, ranges beyond sector 2^32 are
    /// counted as not listable instead of vanishing silently.
    #[test]
    fn error2_splits_and_counts_unlisted() {
        let max = u64::from(u32::MAX);
        let (e, un) = error2_entries(&[(512, 1024)], 512);
        assert_eq!((e, un), (vec![(1, 2)], 0));
        // Longer than u32::MAX sectors: two entries.
        let (e, un) = error2_entries(&[(0, (max + 10) * 512)], 512);
        assert_eq!(e, vec![(0, u32::MAX), (u32::MAX, 10)]);
        assert_eq!(un, 0);
        // Starts beyond 2^32 sectors (> 2 TiB with 512-byte sectors): not listable.
        let (e, un) = error2_entries(&[((max + 1) * 512, 4096)], 512);
        assert!(e.is_empty());
        assert_eq!(un, 8);
    }

    /// Only a segment file of this writer with the right number counts as one (resume removes
    /// such files only).
    #[test]
    fn segment_identity() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("x.E02");
        let mut h = [0u8; 13];
        h[..8].copy_from_slice(SIG);
        h[8] = 1;
        h[9..11].copy_from_slice(&2u16.to_le_bytes());
        std::fs::write(&p, h).expect("w");
        assert!(is_segment_no(&p, 2));
        assert!(!is_segment_no(&p, 3));
        std::fs::write(&p, b"OLD\n").expect("w");
        assert!(!is_segment_no(&p, 2));
    }

    #[test]
    fn extensions() {
        assert_eq!(segment_ext(1).as_deref(), Some("E01"));
        assert_eq!(segment_ext(99).as_deref(), Some("E99"));
        assert_eq!(segment_ext(100).as_deref(), Some("EAA"));
        assert_eq!(segment_ext(100 + 676).as_deref(), Some("FAA"));
        assert_eq!(
            first_segment(Path::new("/x/fall")),
            PathBuf::from("/x/fall.E01")
        );
        assert_eq!(
            first_segment(Path::new("/x/fall.e01")),
            PathBuf::from("/x/fall.E01")
        );
    }

    /// A group is closed before its offsets exceed the 31 bits of the table entries
    /// (4Kn disks: 256 KiB chunks). In the test the limit is [`GROUP_LIMIT`].
    #[test]
    fn group_is_split_before_the_offset_limit() {
        let dir = tempfile::tempdir().expect("tmp");
        let first = dir.path().join("g.E01");
        let chunk = 64 * 4096usize;
        let size = 5 * GROUP_LIMIT as usize + chunk;
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let data: Vec<u8> = (0..size)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        let src = SourceInfo {
            path: "/dev/sim".into(),
            kind: "disk".into(),
            size: size as u64,
            sector_size: 4096,
            ..SourceInfo::default()
        };
        let mut w: Box<dyn ImageWriter> = Box::new(
            EwfWriter::create(
                &first,
                EwfOptions {
                    compression: Compression::None,
                    segment_size: 0,
                    sector_size: 4096,
                    sectors_per_chunk: 64,
                    media_size: size as u64,
                },
                &Metadata::default(),
                &src,
            )
            .expect("create"),
        );
        for part in data.chunks(1 << 20) {
            w.write(part).expect("write");
        }
        let mut h = crate::hash::MultiHasher::new(crate::hash::HashSet::default());
        h.update(&data);
        let digests = h.finish();
        let files = w
            .finish(&Finish {
                digests: &digests,
                bad: &[],
                meta: &Metadata::default(),
                source: &src,
                started: 0,
                finished: 0,
            })
            .expect("finish");
        assert_eq!(files.len(), 1);
        // Several groups: one `table` and one `table2` section per group.
        let raw = std::fs::read(&files[0]).expect("read");
        let tables = raw.windows(7).filter(|w| *w == b"table2\0").count();
        assert!(tables >= 5, "{tables} groups");
        let c = flown6_image::open_container(&files[0]).expect("open");
        let flown6_image::Container::Block { device, .. } = c else {
            panic!("no block image");
        };
        let mut back = vec![0u8; device.size() as usize];
        device.read_exact_at(0, &mut back).expect("read");
        assert!(back == data, "content differs");
    }
}
