//! AFF4 writer following the AFF4 Standard v1.0 (own implementation, ADR 0002).
//!
//! A volume is a zip (Zip64) with:
//! * `aff4:ImageStream`: bevies `<stream>/00000000` (chunks one after another) and
//!   `<stream>/00000000.index` (per chunk u64 offset + u32 length). A chunk is stored raw
//!   if compression does not make it smaller (then the length equals the chunk size).
//! * `aff4:Map`: `<map>/map` (28-byte entries: target offset in the image, length, offset in the target,
//!   target number) and `<map>/idx` (target URNs); unreadable ranges point to `aff4:Zero` (the
//!   image hash covers them as zeros, as in E01/raw; ADR 0021 addendum 2026-11-26).
//! * `information.turtle` with `aff4:DiskImage`, map, stream, hashes, disk and case data;
//!   `version.txt`; zip comment = volume URN.
//!
//! The writer writes the zip itself (Zip64, entries `Stored`, `information.turtle`
//! `Deflated`): this way a state is saved after every completed bevy (data + index). If
//! the acquisition aborts (target full, disk gone), the file is truncated to this state and closed
//! with a central directory (a valid zip with the bevies up to then, ADR 0065);
//! [`Aff4Writer::resume`] reads the bevies back (hashes), removes the directory again and
//! continues writing.

use crate::util::{ChunkPool, Finish, ImageWriter, Suspended, iso, now_secs, utc, uuid};
use crate::{Compression, TOOL};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub struct Aff4Options {
    pub compression: Compression,
    pub chunk_size: u32,
    pub chunks_per_segment: u32,
    pub media_size: u64,
    pub sector_size: u32,
}

/// An entry in the self-written zip.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ZipEntry {
    pub name: String,
    /// Start of the local header.
    pub offset: u64,
    /// Start of the data.
    pub data: u64,
    pub method: u16,
    pub crc: u32,
    pub csize: u64,
    pub usize: u64,
}

/// Saved state of an AFF4 for resuming: the first `entries` are complete in the
/// file that ends at `len`; `raw` bytes from 0 are stored in `bevy` bevies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Aff4State {
    pub len: u64,
    pub entries: Vec<ZipEntry>,
    pub raw: u64,
    pub bevy: u64,
    pub stored: u64,
    pub vol: String,
    pub img: String,
    pub map: String,
    pub stream: String,
    pub case: String,
    pub chunk: usize,
    pub per_bevy: u64,
    pub comp: Compression,
    pub media_size: u64,
    pub sector_size: u32,
    pub started: i64,
}

/// In-memory state: number of entries, file length, raw data, bevies, stored bytes.
#[derive(Debug, Clone, Copy)]
struct Checkpoint {
    entries: usize,
    len: u64,
    raw: u64,
    bevy: u64,
    stored: u64,
}

pub struct Aff4Writer {
    path: PathBuf,
    out: Option<BufWriter<File>>,
    pos: u64,
    entries: Vec<ZipEntry>,
    /// Open entry (bevy data): index in `entries` and running CRC.
    open: Option<(usize, flate2::Crc)>,
    raw: u64,
    checkpoint: Option<Checkpoint>,
    vol: String,
    img: String,
    map: String,
    stream: String,
    case: String,
    chunk: usize,
    per_bevy: u64,
    comp: Compression,
    media_size: u64,
    sector_size: u32,
    /// Start of a chunk that is not complete yet.
    pending: Vec<u8>,
    /// Compresses the chunks in parallel, in order: (bytes as stored, raw length).
    pool: ChunkPool<(Vec<u8>, usize)>,
    bevy: u64,
    in_bevy: u64,
    bevy_off: u64,
    index: Vec<u8>,
    stored: u64,
    started: i64,
}

/// `fall` or `fall.aff4` → `fall.aff4`.
pub fn target_file(path: &Path) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("aff4") => path.to_path_buf(),
        _ => {
            let mut s = path.as_os_str().to_os_string();
            s.push(".aff4");
            PathBuf::from(s)
        }
    }
}

/// Name of a zip member for a URN as in the standard (`aff4://` percent-encoded).
fn member(urn: &str, suffix: &str) -> String {
    let name = urn.replacen("aff4://", "aff4%3A%2F%2F", 1);
    format!("{name}/{suffix}")
}

fn method_uri(c: Compression) -> &'static str {
    match c {
        Compression::None => "http://aff4.org/Schema#NullCompressor",
        Compression::Lz4 => "https://code.google.com/p/lz4/",
        Compression::Deflate => "https://www.ietf.org/rfc/rfc1951.txt",
        _ => "http://code.google.com/p/snappy/",
    }
}

/// Turtle string literal (also used by the AFF4-L writer).
pub(crate) fn lit(s: &str) -> String {
    let e = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{e}\"")
}

/// Encodes a chunk of an `aff4:ImageStream` whose full chunk size is `chunk_size`.
///
/// Readers decide by the stored length alone: a chunk stored with exactly the expected length
/// is raw, anything else is decompressed. Standard readers compare with the chunk size, ours
/// with the expected length (smaller for the last chunk). A full chunk is therefore stored raw
/// unless compression makes it smaller. The last, shorter chunk keeps its compressed form even
/// if that is not smaller: stored raw, readers that compare with the chunk size would try to
/// decompress it.
pub(crate) fn encode(c: &[u8], comp: Compression, chunk_size: usize) -> Vec<u8> {
    let z = match comp {
        Compression::None => return c.to_vec(),
        Compression::Lz4 => lz4_flex::block::compress(c),
        Compression::Deflate => {
            use flate2::write::DeflateEncoder;
            let mut e = DeflateEncoder::new(Vec::new(), flate2::Compression::best());
            let _ = e.write_all(c);
            e.finish().unwrap_or_default()
        }
        Compression::Fast | Compression::Snappy | Compression::Best => snap::raw::Encoder::new()
            .compress_vec(c)
            .unwrap_or_default(),
    };
    let partial = c.len() < chunk_size;
    if z.is_empty() || z.len() == c.len() || (!partial && z.len() > c.len()) {
        c.to_vec()
    } else {
        z
    }
}

/// Compression of the image stream for the chosen compression (`fast`/`best` → snappy/deflate).
pub fn stream_compression(c: Compression) -> Compression {
    match c {
        Compression::Fast => Compression::Snappy,
        Compression::Best => Compression::Deflate,
        c => c,
    }
}

/// Compression pool for an image stream with chunks of `chunk` bytes.
fn encoder(comp: Compression, chunk: usize) -> ChunkPool<(Vec<u8>, usize)> {
    ChunkPool::new(move |c: &[u8]| (encode(c, comp, chunk), c.len()))
}

/// Counterpart to [`encode`] for a compressed chunk of `want` bytes.
fn decode(c: &[u8], comp: Compression, want: usize) -> io::Result<Vec<u8>> {
    match comp {
        Compression::None => Ok(c.to_vec()),
        Compression::Lz4 => lz4_flex::block::decompress(c, want).map_err(io::Error::other),
        Compression::Deflate => {
            let mut v = Vec::with_capacity(want);
            flate2::read::DeflateDecoder::new(c)
                .take(want as u64 + 1)
                .read_to_end(&mut v)?;
            Ok(v)
        }
        Compression::Fast | Compression::Snappy | Compression::Best => snap::raw::Decoder::new()
            .decompress_vec(c)
            .map_err(io::Error::other),
    }
}

const STORED: u16 = 0;
const DEFLATED: u16 = 8;
/// Length of the Zip64 extra field in the local header (ID, length, two sizes).
const LOCAL_EXTRA: usize = 20;

/// DOS time and date (UTC) for the zip headers.
fn dos_time(secs: i64) -> (u16, u16) {
    let (y, mo, d, h, mi, s) = utc(secs);
    let time = ((h << 11) | (mi << 5) | (s / 2)) as u16;
    let date = ((((y.clamp(1980, 2107) - 1980) as u32) << 9) | (mo << 5) | d) as u16;
    (time, date)
}

fn local_header(e: &ZipEntry, dos: (u16, u16)) -> Vec<u8> {
    let mut h = Vec::with_capacity(30 + e.name.len() + LOCAL_EXTRA);
    h.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    h.extend_from_slice(&45u16.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes());
    h.extend_from_slice(&e.method.to_le_bytes());
    h.extend_from_slice(&dos.0.to_le_bytes());
    h.extend_from_slice(&dos.1.to_le_bytes());
    h.extend_from_slice(&e.crc.to_le_bytes());
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
    h.extend_from_slice(&(LOCAL_EXTRA as u16).to_le_bytes());
    h.extend_from_slice(e.name.as_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(&e.usize.to_le_bytes());
    h.extend_from_slice(&e.csize.to_le_bytes());
    h
}

/// Central directory with Zip64 end for `entries`, starting at `cd_offset`.
fn central(entries: &[ZipEntry], cd_offset: u64, comment: &str, dos: (u16, u16)) -> Vec<u8> {
    let mut b = Vec::with_capacity(entries.len() * 110 + 200);
    for e in entries {
        b.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&e.method.to_le_bytes());
        b.extend_from_slice(&dos.0.to_le_bytes());
        b.extend_from_slice(&dos.1.to_le_bytes());
        b.extend_from_slice(&e.crc.to_le_bytes());
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        b.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        b.extend_from_slice(&28u16.to_le_bytes());
        b.extend_from_slice(&[0u8; 6]); // comment length, disk number, internal attributes
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        b.extend_from_slice(e.name.as_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&e.usize.to_le_bytes());
        b.extend_from_slice(&e.csize.to_le_bytes());
        b.extend_from_slice(&e.offset.to_le_bytes());
    }
    let cd_size = b.len() as u64;
    let n = entries.len() as u64;
    let z64 = cd_offset + cd_size;
    b.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
    b.extend_from_slice(&44u64.to_le_bytes());
    b.extend_from_slice(&45u16.to_le_bytes());
    b.extend_from_slice(&45u16.to_le_bytes());
    b.extend_from_slice(&[0u8; 8]);
    b.extend_from_slice(&n.to_le_bytes());
    b.extend_from_slice(&n.to_le_bytes());
    b.extend_from_slice(&cd_size.to_le_bytes());
    b.extend_from_slice(&cd_offset.to_le_bytes());
    b.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&z64.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes());
    let n16 = n.min(0xffff) as u16;
    let c = comment.as_bytes();
    let c = &c[..c.len().min(0xffff)];
    b.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    b.extend_from_slice(&[0u8; 4]);
    b.extend_from_slice(&n16.to_le_bytes());
    b.extend_from_slice(&n16.to_le_bytes());
    b.extend_from_slice(&(cd_size.min(0xffff_ffff) as u32).to_le_bytes());
    b.extend_from_slice(&(cd_offset.min(0xffff_ffff) as u32).to_le_bytes());
    b.extend_from_slice(&(c.len() as u16).to_le_bytes());
    b.extend_from_slice(c);
    b
}

fn invalid(m: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m)
}

impl Aff4Writer {
    pub fn create(path: &Path, o: Aff4Options) -> io::Result<Aff4Writer> {
        let path = target_file(path);
        let f = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(e.kind(), format!("{} already exists", path.display()))
                } else {
                    e
                }
            })?;
        let salt = path.display().to_string();
        let vol = format!("aff4://{}", uuid(&salt));
        let comp = stream_compression(o.compression);
        let mut w = Aff4Writer {
            path,
            out: Some(BufWriter::with_capacity(4 << 20, f)),
            pos: 0,
            entries: Vec::new(),
            open: None,
            raw: 0,
            checkpoint: None,
            img: format!("aff4://{}", uuid(&salt)),
            map: format!("aff4://{}", uuid(&salt)),
            stream: format!("aff4://{}", uuid(&salt)),
            case: format!("aff4://{}", uuid(&salt)),
            vol,
            chunk: o.chunk_size.max(512) as usize,
            per_bevy: u64::from(o.chunks_per_segment.max(1)),
            comp,
            media_size: o.media_size,
            sector_size: o.sector_size,
            pending: Vec::new(),
            pool: encoder(comp, o.chunk_size.max(512) as usize),
            bevy: 0,
            in_bevy: 0,
            bevy_off: 0,
            index: Vec::new(),
            stored: 0,
            started: now_secs(),
        };
        let v = format!("major=1\nminor=0\ntool={TOOL}\n");
        w.add_member("version.txt", STORED, v.as_bytes(), v.len() as u64)?;
        w.save_checkpoint()?;
        Ok(w)
    }

    fn out(&mut self) -> io::Result<&mut BufWriter<File>> {
        self.out
            .as_mut()
            .ok_or_else(|| io::Error::other("AFF4 volume already closed"))
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.out()?.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    fn dos(&self) -> (u16, u16) {
        dos_time(self.started)
    }

    /// Whole entry in one go (`data` already encoded, `usize` uncompressed length).
    fn add_member(&mut self, name: &str, method: u16, data: &[u8], usize: u64) -> io::Result<()> {
        let crc = if method == STORED {
            let mut c = flate2::Crc::new();
            c.update(data);
            c.sum()
        } else {
            return Err(io::Error::other("add_member: CRC of the raw data required"));
        };
        self.add_member_crc(name, method, data, usize, crc)
    }

    fn add_member_crc(
        &mut self,
        name: &str,
        method: u16,
        data: &[u8],
        usize: u64,
        crc: u32,
    ) -> io::Result<()> {
        let e = ZipEntry {
            name: name.to_string(),
            offset: self.pos,
            data: self.pos + (30 + name.len() + LOCAL_EXTRA) as u64,
            method,
            crc,
            csize: data.len() as u64,
            usize,
        };
        let h = local_header(&e, self.dos());
        self.put(&h)?;
        self.put(data)?;
        self.entries.push(e);
        Ok(())
    }

    /// Starts an entry whose data follows in pieces (bevy).
    fn begin_member(&mut self, name: String) -> io::Result<()> {
        let e = ZipEntry {
            offset: self.pos,
            data: self.pos + (30 + name.len() + LOCAL_EXTRA) as u64,
            name,
            method: STORED,
            crc: 0,
            csize: 0,
            usize: 0,
        };
        let h = local_header(&e, self.dos());
        self.put(&h)?;
        self.entries.push(e);
        self.open = Some((self.entries.len() - 1, flate2::Crc::new()));
        Ok(())
    }

    fn member_data(&mut self, b: &[u8]) -> io::Result<()> {
        self.put(b)?;
        if let Some((i, crc)) = self.open.as_mut() {
            crc.update(b);
            if let Some(e) = self.entries.get_mut(*i) {
                e.csize += b.len() as u64;
                e.usize += b.len() as u64;
            }
        }
        Ok(())
    }

    /// Closes the open entry: fill in CRC and sizes in the local header.
    fn end_member(&mut self) -> io::Result<()> {
        let Some((i, crc)) = self.open.take() else {
            return Ok(());
        };
        let Some(e) = self.entries.get_mut(i) else {
            return Ok(());
        };
        e.crc = crc.sum();
        let e = e.clone();
        let end = self.pos;
        let out = self.out()?;
        out.flush()?;
        let f = out.get_mut();
        f.seek(SeekFrom::Start(e.offset + 14))?;
        f.write_all(&e.crc.to_le_bytes())?;
        f.seek(SeekFrom::Start(e.offset + 30 + e.name.len() as u64 + 4))?;
        f.write_all(&e.usize.to_le_bytes())?;
        f.write_all(&e.csize.to_le_bytes())?;
        f.seek(SeekFrom::Start(end))?;
        Ok(())
    }

    fn save_checkpoint(&mut self) -> io::Result<()> {
        self.out()?.flush()?;
        self.checkpoint = Some(Checkpoint {
            entries: self.entries.len(),
            len: self.pos,
            raw: self.raw,
            bevy: self.bevy,
            stored: self.stored,
        });
        Ok(())
    }

    fn state(&self, cp: &Checkpoint) -> Aff4State {
        Aff4State {
            len: cp.len,
            entries: self.entries[..cp.entries.min(self.entries.len())].to_vec(),
            raw: cp.raw,
            bevy: cp.bevy,
            stored: cp.stored,
            vol: self.vol.clone(),
            img: self.img.clone(),
            map: self.map.clone(),
            stream: self.stream.clone(),
            case: self.case.clone(),
            chunk: self.chunk,
            per_bevy: self.per_bevy,
            comp: self.comp,
            media_size: self.media_size,
            sector_size: self.sector_size,
            started: self.started,
        }
    }

    fn add_chunk(&mut self, bytes: &[u8], raw: usize) -> io::Result<()> {
        if self.in_bevy == 0 {
            let name = member(&self.stream, &format!("{:08}", self.bevy));
            self.begin_member(name)?;
            self.bevy_off = 0;
            self.index.clear();
        }
        self.member_data(bytes)?;
        self.raw += raw as u64;
        self.index.extend_from_slice(&self.bevy_off.to_le_bytes());
        self.index
            .extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.bevy_off += bytes.len() as u64;
        self.stored += bytes.len() as u64;
        self.in_bevy += 1;
        if self.in_bevy == self.per_bevy {
            self.close_bevy()?;
        }
        Ok(())
    }

    fn close_bevy(&mut self) -> io::Result<()> {
        if self.in_bevy == 0 {
            return Ok(());
        }
        self.end_member()?;
        let name = member(&self.stream, &format!("{:08}.index", self.bevy));
        let idx = std::mem::take(&mut self.index);
        self.add_member(&name, STORED, &idx, idx.len() as u64)?;
        self.bevy += 1;
        self.in_bevy = 0;
        self.save_checkpoint()
    }

    /// Queues a complete chunk for compression and writes the chunks that are done (in order).
    /// Waits only if the compression queue is full.
    fn queue(&mut self, c: Vec<u8>) -> io::Result<()> {
        while self.pool.full() {
            match self.pool.next(true)? {
                Some((b, raw)) => self.add_chunk(&b, raw)?,
                None => break,
            }
        }
        self.pool.submit(c)?;
        while let Some((b, raw)) = self.pool.next(false)? {
            self.add_chunk(&b, raw)?;
        }
        Ok(())
    }

    /// Writes all chunks still being compressed.
    fn drain(&mut self) -> io::Result<()> {
        while let Some((b, raw)) = self.pool.next(true)? {
            self.add_chunk(&b, raw)?;
        }
        Ok(())
    }

    /// Resumes an interrupted AFF4. `path`: volume at the (possibly new) target. The chunks of the
    /// saved bevies are read back, decompressed and passed to `hash`; only then
    /// is the file truncated to the state (the central directory of the partial volume is dropped).
    pub fn resume(
        path: &Path,
        st: &Aff4State,
        hash: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<Aff4Writer> {
        let path = target_file(path);
        let mut f = File::options().read(true).write(true).open(&path)?;
        let flen = f.metadata()?.len();
        if flen < st.len || st.chunk == 0 {
            return Err(invalid(format!(
                "{} is shorter than when interrupted ({flen} instead of at least {} bytes)",
                path.display(),
                st.len
            )));
        }
        let by_name: std::collections::HashMap<&str, &ZipEntry> =
            st.entries.iter().map(|e| (e.name.as_str(), e)).collect();
        let mut raw = 0u64;
        let mut data = Vec::new();
        for b in 0..st.bevy {
            let name = member(&st.stream, &format!("{b:08}"));
            let (Some(d), Some(ix)) = (
                by_name.get(name.as_str()),
                by_name.get(format!("{name}.index").as_str()),
            ) else {
                return Err(invalid(format!("Bevy {b} missing in the resume state")));
            };
            if ix.csize > 64 << 20 || d.data + d.csize > st.len || ix.data + ix.csize > st.len {
                return Err(invalid(format!("Bevy {b} unplausibel")));
            }
            let mut idx = vec![0u8; ix.csize as usize];
            f.seek(SeekFrom::Start(ix.data))?;
            f.read_exact(&mut idx)?;
            for rec in idx.as_chunks::<12>().0 {
                let off = u64::from_le_bytes(rec[..8].try_into().unwrap_or_default());
                let len = u32::from_le_bytes(rec[8..12].try_into().unwrap_or_default()) as usize;
                let want = (st.chunk as u64).min(st.raw.saturating_sub(raw)) as usize;
                if want == 0 || len > st.chunk + st.chunk / 8 + 1024 || off + len as u64 > d.csize {
                    return Err(invalid(format!("Bevy {b}: chunk at {off} implausible")));
                }
                data.resize(len, 0);
                f.seek(SeekFrom::Start(d.data + off))?;
                f.read_exact(&mut data)?;
                let decoded;
                let out: &[u8] = if len == want {
                    &data
                } else {
                    decoded = decode(&data, st.comp, want)?;
                    &decoded
                };
                if out.len() != want {
                    return Err(invalid(format!(
                        "Bevy {b}: chunk at {off} has {} instead of {want} bytes",
                        out.len()
                    )));
                }
                hash(out)?;
                raw += want as u64;
            }
        }
        if raw != st.raw {
            return Err(invalid(format!(
                "Partial AFF4 does not match the resume state ({raw} instead of {} bytes)",
                st.raw
            )));
        }
        f.set_len(st.len)?;
        f.seek(SeekFrom::Start(st.len))?;
        let cp = Checkpoint {
            entries: st.entries.len(),
            len: st.len,
            raw: st.raw,
            bevy: st.bevy,
            stored: st.stored,
        };
        Ok(Aff4Writer {
            path,
            out: Some(BufWriter::with_capacity(4 << 20, f)),
            pos: st.len,
            entries: st.entries.clone(),
            open: None,
            raw: st.raw,
            checkpoint: Some(cp),
            vol: st.vol.clone(),
            img: st.img.clone(),
            map: st.map.clone(),
            stream: st.stream.clone(),
            case: st.case.clone(),
            chunk: st.chunk,
            per_bevy: st.per_bevy.max(1),
            comp: st.comp,
            media_size: st.media_size,
            sector_size: st.sector_size,
            pending: Vec::new(),
            pool: encoder(st.comp, st.chunk),
            bevy: st.bevy,
            in_bevy: 0,
            bevy_off: 0,
            index: Vec::new(),
            stored: st.stored,
            started: st.started,
        })
    }

    fn turtle(&self, fin: &Finish) -> String {
        let d = fin.digests;
        let mut hashes = Vec::new();
        if let Some(m) = &d.md5 {
            hashes.push(format!("{}^^aff4:MD5", lit(m)));
        }
        if let Some(s) = &d.sha1 {
            hashes.push(format!("{}^^aff4:SHA1", lit(s)));
        }
        hashes.push(format!("{}^^aff4:SHA256", lit(&d.sha256)));
        let src = fin.source;
        let mut device = String::new();
        for (k, v) in [
            ("diskDeviceName", Some(&src.path)),
            ("diskMake", src.vendor.as_ref()),
            ("diskModel", src.model.as_ref()),
            ("diskSerial", src.serial.as_ref()),
        ] {
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                device.push_str(&format!("    aff4:{k} {} ;\n", lit(v)));
            }
        }
        let state = if fin.bad.is_empty() {
            "aff4:Completed"
        } else {
            "aff4:PartialRecovery"
        };
        let m = fin.meta;
        format!(
            "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
@prefix aff4: <http://aff4.org/Schema#> .\n\n\
<{img}>\n    a aff4:DiskImage, aff4:Image ;\n    aff4:size \"{size}\"^^xsd:long ;\n    aff4:sectorSize \"{sector}\"^^xsd:int ;\n    aff4:dataStream <{map}> ;\n{device}    aff4:acquisitionCompletionState {state} ;\n    aff4:hash {hashes} ;\n    aff4:stored <{vol}> .\n\n\
<{map}>\n    a aff4:Map ;\n    aff4:size \"{size}\"^^xsd:long ;\n    aff4:dependentStream <{stream}> ;\n    aff4:target <{img}> ;\n    aff4:stored <{vol}> .\n\n\
<{stream}>\n    a aff4:ImageStream ;\n    aff4:size \"{size}\"^^xsd:long ;\n    aff4:chunkSize \"{chunk}\"^^xsd:int ;\n    aff4:chunksInSegment \"{per}\"^^xsd:int ;\n    aff4:compressionMethod <{method}> ;\n    aff4:version \"1\"^^xsd:int ;\n    aff4:target <{map}> ;\n    aff4:stored <{vol}> .\n\n\
<{case}>\n    a aff4:CaseDetails ;\n    aff4:caseNumber {cn} ;\n    aff4:evidenceNumber {en} ;\n    aff4:examiner {ex} ;\n    aff4:caseDescription {de} ;\n    aff4:caseNotes {no} ;\n    aff4:target <{img}> ;\n    aff4:stored <{vol}> .\n\n\
<{vol}>\n    a aff4:ZipVolume ;\n    aff4:contains <{img}>, <{map}>, <{stream}>, <{case}> ;\n    aff4:creationTime \"{created}\"^^xsd:dateTime ;\n    aff4:startTime \"{started}\"^^xsd:dateTime ;\n    aff4:endTime \"{ended}\"^^xsd:dateTime ;\n    aff4:tool {tool} .\n",
            img = self.img,
            map = self.map,
            stream = self.stream,
            vol = self.vol,
            case = self.case,
            size = self.media_size,
            sector = self.sector_size,
            chunk = self.chunk,
            per = self.per_bevy,
            method = method_uri(self.comp),
            hashes = hashes.join(", "),
            cn = lit(&m.case_number),
            en = lit(&m.evidence_number),
            ex = lit(&m.examiner),
            de = lit(&m.description),
            no = lit(&m.notes),
            created = iso(self.started),
            started = iso(fin.started),
            ended = iso(fin.finished),
            tool = lit(TOOL),
        )
    }
}

/// Map entries: good ranges → stream (target 0), unreadable → `aff4:Zero` (target 1).
///
/// Not `aff4:UnreadableData`: by the AFF4 Standard (4.4) a reader returns the repeated ASCII string
/// `UNREADABLEDATA` for it, while the acquisition hash (`aff4:hash`, the report, E01/raw of the
/// same source) covers unreadable sectors as zeros. With `aff4:Zero` every standard reader returns
/// exactly the hashed bytes; the ranges stay recognisable as the map entries with target 1, by
/// `aff4:acquisitionCompletionState aff4:PartialRecovery`, in the report and in the `.map` file.
fn map_entries(size: u64, bad: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut push = |mapped: u64, len: u64, target: u32| {
        if len == 0 {
            return;
        }
        out.extend_from_slice(&mapped.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&mapped.to_le_bytes());
        out.extend_from_slice(&target.to_le_bytes());
    };
    let mut pos = 0u64;
    let mut bad: Vec<(u64, u64)> = bad.to_vec();
    bad.sort_unstable();
    for (off, len) in bad {
        let off = off.max(pos).min(size);
        let end = (off + len).min(size);
        if end <= off {
            continue;
        }
        push(pos, off - pos, 0);
        push(off, end - off, 1);
        pos = end;
    }
    push(pos, size - pos, 0);
    out
}

impl Aff4Writer {
    fn finish_inner(&mut self, fin: &Finish) -> io::Result<Vec<PathBuf>> {
        if !self.pending.is_empty() {
            let last = std::mem::take(&mut self.pending);
            self.queue(last)?;
        }
        self.drain()?;
        self.close_bevy()?;
        let map = map_entries(self.media_size, fin.bad);
        let idx = format!("{}\nhttp://aff4.org/Schema#Zero\n", self.stream);
        let ttl = self.turtle(fin);
        let (map_name, idx_name) = (member(&self.map, "map"), member(&self.map, "idx"));
        self.add_member(&map_name, STORED, &map, map.len() as u64)?;
        self.add_member(&idx_name, STORED, idx.as_bytes(), idx.len() as u64)?;
        let mut crc = flate2::Crc::new();
        crc.update(ttl.as_bytes());
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(ttl.as_bytes())?;
        let z = z.finish()?;
        self.add_member_crc(
            "information.turtle",
            DEFLATED,
            &z,
            ttl.len() as u64,
            crc.sum(),
        )?;
        let cd = central(&self.entries, self.pos, &self.vol, self.dos());
        self.put(&cd)?;
        let mut out = self
            .out
            .take()
            .ok_or_else(|| io::Error::other("AFF4 volume already closed"))?;
        out.flush()?;
        out.get_ref().sync_all()?;
        Ok(vec![self.path.clone()])
    }
}

impl ImageWriter for Aff4Writer {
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
        let _ = std::fs::remove_file(&self.path);
    }

    fn suspend(mut self: Box<Self>) -> Option<Suspended> {
        let Some(cp) = self.checkpoint else {
            self.abort();
            return None;
        };
        self.out = None;
        let st = self.state(&cp);
        let cut = File::options()
            .write(true)
            .open(&self.path)
            .and_then(|mut f| {
                f.set_len(cp.len)?;
                // A valid zip with the bevies up to here; if that fails (no space),
                // the file stays at that state – resuming still works.
                let cd = central(&st.entries, cp.len, &self.vol, self.dos());
                f.seek(SeekFrom::Start(cp.len))?;
                if f.write_all(&cd).is_err() {
                    f.set_len(cp.len)?;
                }
                f.sync_all()
            });
        if cut.is_err() {
            self.abort();
            return None;
        }
        Some(Suspended {
            kept: cp.raw,
            state: serde_json::to_value(&st).ok(),
        })
    }

    fn checkpoint(&mut self) -> io::Result<Option<Suspended>> {
        let Some(cp) = self.checkpoint else {
            return Ok(None);
        };
        // The state was flushed to the file when it was saved (completed bevy).
        if let Some(o) = self.out.as_ref() {
            o.get_ref().sync_data()?;
        }
        Ok(serde_json::to_value(self.state(&cp))
            .ok()
            .map(|state| Suspended {
                kept: cp.raw,
                state: Some(state),
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_with_holes() {
        let m = map_entries(1000, &[(100, 50), (900, 200)]);
        assert_eq!(m.len(), 28 * 4);
        let e = |i: usize| -> (u64, u64, u32) {
            let b = &m[i * 28..];
            (
                u64::from_le_bytes(b[0..8].try_into().expect("8")),
                u64::from_le_bytes(b[8..16].try_into().expect("8")),
                u32::from_le_bytes(b[24..28].try_into().expect("4")),
            )
        };
        assert_eq!(e(0), (0, 100, 0));
        assert_eq!(e(1), (100, 50, 1));
        assert_eq!(e(2), (150, 750, 0));
        assert_eq!(e(3), (900, 100, 1));
    }

    /// The last, shorter chunk is never stored raw when it is compressed: readers that take
    /// "stored length == chunk size" as raw would otherwise decompress raw bytes.
    #[test]
    fn partial_last_chunk_stays_compressed() {
        // Incompressible bytes: compressed output is slightly larger than the input.
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        let noise: Vec<u8> = (0..1000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        for comp in [Compression::Snappy, Compression::Lz4, Compression::Deflate] {
            let e = encode(&noise, comp, 32 * 1024);
            assert_ne!(e.len(), noise.len(), "{comp:?}");
            assert_eq!(
                decode(&e, comp, noise.len()).expect("decode"),
                noise,
                "{comp:?}"
            );
            // A full chunk that does not get smaller stays raw (length == chunk size).
            assert_eq!(encode(&noise, comp, noise.len()), noise, "{comp:?}");
        }
        assert_eq!(encode(&noise, Compression::None, 32 * 1024), noise);
    }

    #[test]
    fn names() {
        assert_eq!(
            member("aff4://abc", "00000000"),
            "aff4%3A%2F%2Fabc/00000000"
        );
        assert_eq!(target_file(Path::new("/x/f")), PathBuf::from("/x/f.aff4"));
    }
}
