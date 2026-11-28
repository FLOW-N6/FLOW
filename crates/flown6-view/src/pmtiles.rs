//! PMTiles v3 (single-file tile archive) for the offline detail map (ADR 0070).
//!
//! Reading: header, root and leaf directories, tiles by z/x/y. Writing: an extract with the
//! tiles of a bounding box, for the map that travels with a portable case. Only the parts of
//! the format the viewer needs: directories uncompressed or gzip, tiles passed on as stored.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const HEADER_LEN: usize = 127;
/// Largest zoom level a z/x/y request may ask for (tile ids stay well inside u64).
pub const MAX_ZOOM: u8 = 24;
/// Directories larger than this are not read (a damaged or foreign file).
const MAX_DIR: u64 = 64 * 1024 * 1024;
/// Tiles larger than this are not read.
const MAX_TILE: u64 = 32 * 1024 * 1024;
const MAX_METADATA: u64 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum PmError {
    #[error("Not a PMTiles v3 file")]
    NotPmtiles,
    #[error("Unsupported compression of the map file (only none and gzip)")]
    Compression,
    #[error("Damaged map file: {0}")]
    Damaged(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, PmError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Unknown,
    None,
    Gzip,
    Brotli,
    Zstd,
}

impl Compression {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::None,
            2 => Self::Gzip,
            3 => Self::Brotli,
            4 => Self::Zstd,
            _ => Self::Unknown,
        }
    }
    fn to_u8(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::None => 1,
            Self::Gzip => 2,
            Self::Brotli => 3,
            Self::Zstd => 4,
        }
    }
    /// Value of `Content-Encoding` for tiles stored this way.
    pub fn content_encoding(self) -> Option<&'static str> {
        match self {
            Self::Gzip => Some("gzip"),
            Self::Brotli => Some("br"),
            Self::Zstd => Some("zstd"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub root_offset: u64,
    pub root_length: u64,
    pub metadata_offset: u64,
    pub metadata_length: u64,
    pub leaf_offset: u64,
    pub leaf_length: u64,
    pub data_offset: u64,
    pub data_length: u64,
    pub addressed_tiles: u64,
    pub tile_entries: u64,
    pub tile_contents: u64,
    pub clustered: bool,
    pub internal_compression: Compression,
    pub tile_compression: Compression,
    /// 0 unknown, 1 MVT, 2 PNG, 3 JPEG, 4 WebP, 5 AVIF, 6 MLT.
    pub tile_type: u8,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub min_lon_e7: i32,
    pub min_lat_e7: i32,
    pub max_lon_e7: i32,
    pub max_lat_e7: i32,
    pub center_zoom: u8,
    pub center_lon_e7: i32,
    pub center_lat_e7: i32,
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default())
}
fn i32_at(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}

impl Header {
    pub fn parse(b: &[u8]) -> Result<Header> {
        if b.len() < HEADER_LEN || &b[..7] != b"PMTiles" || b[7] != 3 {
            return Err(PmError::NotPmtiles);
        }
        Ok(Header {
            root_offset: u64_at(b, 8),
            root_length: u64_at(b, 16),
            metadata_offset: u64_at(b, 24),
            metadata_length: u64_at(b, 32),
            leaf_offset: u64_at(b, 40),
            leaf_length: u64_at(b, 48),
            data_offset: u64_at(b, 56),
            data_length: u64_at(b, 64),
            addressed_tiles: u64_at(b, 72),
            tile_entries: u64_at(b, 80),
            tile_contents: u64_at(b, 88),
            clustered: b[96] == 1,
            internal_compression: Compression::from_u8(b[97]),
            tile_compression: Compression::from_u8(b[98]),
            tile_type: b[99],
            min_zoom: b[100],
            max_zoom: b[101],
            min_lon_e7: i32_at(b, 102),
            min_lat_e7: i32_at(b, 106),
            max_lon_e7: i32_at(b, 110),
            max_lat_e7: i32_at(b, 114),
            center_zoom: b[118],
            center_lon_e7: i32_at(b, 119),
            center_lat_e7: i32_at(b, 123),
        })
    }

    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[..7].copy_from_slice(b"PMTiles");
        b[7] = 3;
        for (o, v) in [
            (8, self.root_offset),
            (16, self.root_length),
            (24, self.metadata_offset),
            (32, self.metadata_length),
            (40, self.leaf_offset),
            (48, self.leaf_length),
            (56, self.data_offset),
            (64, self.data_length),
            (72, self.addressed_tiles),
            (80, self.tile_entries),
            (88, self.tile_contents),
        ] {
            b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        }
        b[96] = u8::from(self.clustered);
        b[97] = self.internal_compression.to_u8();
        b[98] = self.tile_compression.to_u8();
        b[99] = self.tile_type;
        b[100] = self.min_zoom;
        b[101] = self.max_zoom;
        for (o, v) in [
            (102, self.min_lon_e7),
            (106, self.min_lat_e7),
            (110, self.max_lon_e7),
            (114, self.max_lat_e7),
        ] {
            b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[118] = self.center_zoom;
        b[119..123].copy_from_slice(&self.center_lon_e7.to_le_bytes());
        b[123..127].copy_from_slice(&self.center_lat_e7.to_le_bytes());
        b
    }

    /// `vector`, `raster` or `unknown`.
    pub fn kind(&self) -> &'static str {
        match self.tile_type {
            1 | 6 => "vector",
            2..=5 => "raster",
            _ => "unknown",
        }
    }

    pub fn format(&self) -> &'static str {
        match self.tile_type {
            1 => "mvt",
            2 => "png",
            3 => "jpg",
            4 => "webp",
            5 => "avif",
            6 => "mlt",
            _ => "unknown",
        }
    }

    pub fn mime(&self) -> &'static str {
        match self.tile_type {
            1 => "application/vnd.mapbox-vector-tile",
            2 => "image/png",
            3 => "image/jpeg",
            4 => "image/webp",
            5 => "image/avif",
            _ => "application/octet-stream",
        }
    }

    /// West, south, east, north in degrees.
    pub fn bounds(&self) -> [f64; 4] {
        [
            f64::from(self.min_lon_e7) / 1e7,
            f64::from(self.min_lat_e7) / 1e7,
            f64::from(self.max_lon_e7) / 1e7,
            f64::from(self.max_lat_e7) / 1e7,
        ]
    }
}

// ------------------------------------------------------------------ tile ids

/// Tile id along the Hilbert curve, counted over all lower zoom levels (PMTiles v3).
pub fn tile_id(z: u8, x: u32, y: u32) -> u64 {
    let z = u32::from(z);
    let base = ((1u128 << (2 * z)) - 1) / 3;
    let n: u64 = 1 << z;
    let (mut x, mut y) = (u64::from(x), u64::from(y));
    let mut d: u64 = 0;
    let mut s = n / 2;
    while s > 0 {
        let rx = u64::from(x & s > 0);
        let ry = u64::from(y & s > 0);
        d += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = n - 1 - x;
                y = n - 1 - y;
            }
            std::mem::swap(&mut x, &mut y);
        }
        s /= 2;
    }
    base as u64 + d
}

// ------------------------------------------------------------------ directories

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub tile_id: u64,
    pub offset: u64,
    pub length: u32,
    /// 0 = pointer to a leaf directory.
    pub run_length: u32,
}

fn read_varint(b: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v: u64 = 0;
    let mut shift = 0;
    loop {
        let Some(&byte) = b.get(*pos) else {
            return Err(PmError::Damaged("directory ends early".into()));
        };
        *pos += 1;
        if shift >= 64 {
            return Err(PmError::Damaged("varint too long".into()));
        }
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
    }
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn parse_directory(b: &[u8]) -> Result<Vec<Entry>> {
    let mut pos = 0;
    let n = read_varint(b, &mut pos)?;
    // Each entry needs at least four bytes; a larger count is a damaged file.
    if n > (b.len() as u64) {
        return Err(PmError::Damaged("entry count".into()));
    }
    let n = n as usize;
    let mut e = vec![
        Entry {
            tile_id: 0,
            offset: 0,
            length: 0,
            run_length: 0
        };
        n
    ];
    let mut last = 0u64;
    for x in e.iter_mut() {
        last = last
            .checked_add(read_varint(b, &mut pos)?)
            .ok_or_else(|| PmError::Damaged("tile id".into()))?;
        x.tile_id = last;
    }
    for x in e.iter_mut() {
        x.run_length = u32::try_from(read_varint(b, &mut pos)?)
            .map_err(|_| PmError::Damaged("run length".into()))?;
    }
    for x in e.iter_mut() {
        x.length = u32::try_from(read_varint(b, &mut pos)?)
            .map_err(|_| PmError::Damaged("length".into()))?;
    }
    for i in 0..n {
        let v = read_varint(b, &mut pos)?;
        e[i].offset = if v == 0 && i > 0 {
            e[i - 1]
                .offset
                .checked_add(u64::from(e[i - 1].length))
                .ok_or_else(|| PmError::Damaged("offset".into()))?
        } else {
            v.checked_sub(1)
                .ok_or_else(|| PmError::Damaged("offset".into()))?
        };
    }
    Ok(e)
}

pub fn serialize_directory(e: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(e.len() * 6 + 8);
    write_varint(&mut out, e.len() as u64);
    let mut last = 0;
    for x in e {
        write_varint(&mut out, x.tile_id - last);
        last = x.tile_id;
    }
    for x in e {
        write_varint(&mut out, u64::from(x.run_length));
    }
    for x in e {
        write_varint(&mut out, u64::from(x.length));
    }
    for (i, x) in e.iter().enumerate() {
        if i > 0 && x.offset == e[i - 1].offset + u64::from(e[i - 1].length) {
            write_varint(&mut out, 0);
        } else {
            write_varint(&mut out, x.offset + 1);
        }
    }
    out
}

/// Entry for `id`: the last one with `tile_id <= id`, as long as it covers `id` (or is a leaf).
fn find(entries: &[Entry], id: u64) -> Option<Entry> {
    let i = entries.partition_point(|e| e.tile_id <= id);
    let e = *entries.get(i.checked_sub(1)?)?;
    if e.run_length == 0 || id - e.tile_id < u64::from(e.run_length) {
        Some(e)
    } else {
        None
    }
}

fn decompress(c: Compression, b: Vec<u8>, limit: u64) -> Result<Vec<u8>> {
    match c {
        Compression::None | Compression::Unknown => Ok(b),
        Compression::Gzip => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&b[..])
                .take(limit)
                .read_to_end(&mut out)
                .map_err(|e| PmError::Damaged(format!("gzip: {e}")))?;
            Ok(out)
        }
        Compression::Brotli | Compression::Zstd => Err(PmError::Compression),
    }
}

fn gzip(b: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing into a Vec does not fail.
    let _ = enc.write_all(b);
    enc.finish().unwrap_or_default()
}

// ------------------------------------------------------------------ reader

fn read_at(f: &File, off: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len as usize];
    let mut done = 0usize;
    while done < buf.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(f, &mut buf[done..], off + done as u64)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(f, &mut buf[done..], off + done as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "map file ends early",
            ));
        }
        done += n;
    }
    Ok(buf)
}

pub struct Reader {
    pub path: PathBuf,
    pub header: Header,
    pub size: u64,
    file: File,
    /// Shared, not copied per tile request (a root directory has up to ~16,000 entries).
    root: Arc<Vec<Entry>>,
    /// Recently read leaf directories (offset → entries), least recently used first.
    leaves: Mutex<Vec<(u64, Arc<Vec<Entry>>)>>,
}

const LEAF_CACHE: usize = 64;
/// Upper limit of all cached leaf entries together (24 bytes each, ~100 MB): a damaged or crafted
/// file can have leaves of millions of entries, 64 of those would not fit in memory.
const LEAF_CACHE_ENTRIES: usize = 4 << 20;

impl Reader {
    pub fn open(path: &Path) -> Result<Reader> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        if size < HEADER_LEN as u64 {
            return Err(PmError::NotPmtiles);
        }
        let header = Header::parse(&read_at(&file, 0, HEADER_LEN as u64)?)?;
        let in_file = |o: u64, l: u64| o.checked_add(l).is_some_and(|end| end <= size);
        if !in_file(header.root_offset, header.root_length)
            || !in_file(header.metadata_offset, header.metadata_length)
            || header.root_length > MAX_DIR
        {
            return Err(PmError::Damaged("sections outside the file".into()));
        }
        let root = parse_directory(&decompress(
            header.internal_compression,
            read_at(&file, header.root_offset, header.root_length)?,
            MAX_DIR,
        )?)?;
        Ok(Reader {
            path: path.to_path_buf(),
            header,
            size,
            file,
            root: Arc::new(root),
            leaves: Mutex::new(Vec::new()),
        })
    }

    /// The JSON metadata (vector layers, attribution, name …).
    pub fn metadata(&self) -> Result<serde_json::Value> {
        let h = &self.header;
        if h.metadata_length == 0 || h.metadata_length > MAX_METADATA {
            return Ok(serde_json::Value::Null);
        }
        let raw = decompress(
            h.internal_compression,
            read_at(&self.file, h.metadata_offset, h.metadata_length)?,
            MAX_METADATA,
        )?;
        Ok(serde_json::from_slice(&raw).unwrap_or(serde_json::Value::Null))
    }

    fn leaf(&self, offset: u64, length: u64) -> Result<Arc<Vec<Entry>>> {
        let h = &self.header;
        {
            let mut c = self.leaves.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = c.iter().position(|(o, _)| *o == offset) {
                // Move to the back: the leaves of the area being viewed stay cached.
                let hit = c.remove(i);
                let e = hit.1.clone();
                c.push(hit);
                return Ok(e);
            }
        }
        let abs = h
            .leaf_offset
            .checked_add(offset)
            .filter(|o| length <= MAX_DIR && o.saturating_add(length) <= self.size)
            .ok_or_else(|| PmError::Damaged("leaf directory outside the file".into()))?;
        let e = Arc::new(parse_directory(&decompress(
            h.internal_compression,
            read_at(&self.file, abs, length)?,
            MAX_DIR,
        )?)?);
        if e.len() > LEAF_CACHE_ENTRIES {
            return Ok(e);
        }
        let mut c = self.leaves.lock().unwrap_or_else(|e| e.into_inner());
        if c.iter().any(|(o, _)| *o == offset) {
            // Read at the same time by another request.
            return Ok(e);
        }
        let mut total: usize = c.iter().map(|(_, l)| l.len()).sum::<usize>() + e.len();
        while !c.is_empty() && (c.len() >= LEAF_CACHE || total > LEAF_CACHE_ENTRIES) {
            total -= c.remove(0).1.len();
        }
        c.push((offset, e.clone()));
        Ok(e)
    }

    /// Where the tile lies: (absolute offset, length), `None` = no tile there.
    fn locate(&self, id: u64) -> Result<Option<(u64, u64)>> {
        let mut dir: Arc<Vec<Entry>> = self.root.clone();
        // Root + at most a few levels of leaves; more is a loop in a damaged file.
        for _ in 0..4 {
            let Some(e) = find(&dir, id) else {
                return Ok(None);
            };
            if e.run_length > 0 {
                let abs = self.header.data_offset.saturating_add(e.offset);
                return Ok(Some((abs, u64::from(e.length))));
            }
            dir = self.leaf(e.offset, u64::from(e.length))?;
        }
        Err(PmError::Damaged("directory nesting too deep".into()))
    }

    /// The tile bytes as stored (still compressed with `header.tile_compression`).
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>> {
        if z > MAX_ZOOM || z < self.header.min_zoom || z > self.header.max_zoom {
            return Ok(None);
        }
        let n = 1u64 << z;
        if u64::from(x) >= n || u64::from(y) >= n {
            return Ok(None);
        }
        let Some((off, len)) = self.locate(tile_id(z, x, y))? else {
            return Ok(None);
        };
        if len > MAX_TILE || off.saturating_add(len) > self.size {
            return Err(PmError::Damaged("tile outside the file".into()));
        }
        Ok(Some(read_at(&self.file, off, len)?))
    }
}

// ------------------------------------------------------------------ extract

/// Tile range of a bounding box at zoom `z` (Web Mercator, y downwards).
pub fn tile_range(bounds: [f64; 4], z: u8) -> (u32, u32, u32, u32) {
    let n = f64::from(1u32 << z);
    let clamp_lat = |l: f64| l.clamp(-85.051_128, 85.051_128);
    let tx = |lon: f64| (((lon + 180.0) / 360.0 * n).floor()).clamp(0.0, n - 1.0) as u32;
    let ty = |lat: f64| {
        let r = clamp_lat(lat).to_radians();
        ((1.0 - (r.tan() + 1.0 / r.cos()).ln() / std::f64::consts::PI) / 2.0 * n)
            .floor()
            .clamp(0.0, n - 1.0) as u32
    };
    (tx(bounds[0]), ty(bounds[3]), tx(bounds[2]), ty(bounds[1]))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractReport {
    pub tiles: u64,
    pub bytes: u64,
    pub max_zoom: u8,
}

/// Writes the tiles of the areas `boxes` (west, south, east, north) from `src` into a new file
/// `out`: zoom level by zoom level, as long as the tile data stays within `budget` bytes (a level
/// that would exceed it is left out entirely, so a level is never half present). The world
/// overview (zoom ≤ 5) is always included in full where the source has it, so the map is not
/// empty around the areas.
pub fn extract(
    src: &Reader,
    boxes: &[[f64; 4]],
    max_zoom: u8,
    budget: u64,
    out: &Path,
    cancel: &dyn Fn() -> bool,
) -> Result<ExtractReport> {
    let h = &src.header;
    let top = max_zoom.min(h.max_zoom).min(MAX_ZOOM);
    let interrupted = || {
        PmError::Io(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "cancelled",
        ))
    };
    // Tiles per level: (tile id, source offset, length).
    let mut chosen: Vec<(u64, u64, u32)> = Vec::new();
    let mut total: u64 = 0;
    let mut last_zoom = h.min_zoom;
    for z in h.min_zoom..=top {
        let mut cells: std::collections::BTreeSet<(u32, u32)> = std::collections::BTreeSet::new();
        if z <= 5 {
            for x in 0..(1u32 << z) {
                for y in 0..(1u32 << z) {
                    cells.insert((x, y));
                }
            }
        } else {
            for b in boxes {
                let (x0, y0, x1, y1) = tile_range(*b, z);
                // West greater than east or south greater than north (e.g. a box across the antimeridian): no
                // tiles from this box.
                if x1 < x0 || y1 < y0 {
                    continue;
                }
                // A level whose tile count alone exceeds what the budget could hold ends the
                // extract (guards against a world-sized box at high zoom).
                let n = u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1);
                if n > 4_000_000 || cells.len() as u64 + n > 4_000_000 {
                    cells.clear();
                    break;
                }
                for x in x0..=x1 {
                    for y in y0..=y1 {
                        cells.insert((x, y));
                    }
                }
            }
            if cells.is_empty() {
                break;
            }
        }
        let mut level: Vec<(u64, u64, u32)> = Vec::new();
        let mut level_bytes = 0u64;
        for (i, (x, y)) in cells.iter().enumerate() {
            if i % 1024 == 0 && cancel() {
                return Err(interrupted());
            }
            let id = tile_id(z, *x, *y);
            if let Some((off, len)) = src.locate(id)? {
                // Same checks as [`Reader::tile`]: a damaged directory must not make the copy
                // read (and allocate) beyond the file.
                if len > MAX_TILE || off.saturating_add(len) > src.size {
                    return Err(PmError::Damaged("tile outside the file".into()));
                }
                level.push((id, off, len as u32));
                level_bytes += len;
            }
            if total + level_bytes > budget && z > 5 {
                break;
            }
        }
        if total + level_bytes > budget && z > 5 {
            break;
        }
        total += level_bytes;
        chosen.extend(level);
        last_zoom = z;
    }
    chosen.sort_by_key(|t| t.0);

    // Tile data: identical tiles (same source offset) are stored once. They go to a temp file
    // first; the header and directories in front of them are only known at the end.
    let tmp = out.with_extension("pmtiles.part");
    let tmp_data = out.with_extension("pmtiles.data");
    // Removes both temp files on every way out, errors included; after the final rename only
    // the data file is left to remove.
    let _cleanup = RemoveOnDrop(vec![tmp.clone(), tmp_data.clone()]);
    let mut entries: Vec<Entry> = Vec::with_capacity(chosen.len());
    let mut written: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
    let mut data_len = 0u64;
    {
        let mut d = std::io::BufWriter::new(File::create(&tmp_data)?);
        for (i, (id, off, len)) in chosen.iter().enumerate() {
            if i % 4096 == 0 && cancel() {
                return Err(interrupted());
            }
            let at = match written.get(off) {
                Some(at) => *at,
                None => {
                    let b = read_at(&src.file, *off, u64::from(*len))?;
                    d.write_all(&b)?;
                    let at = data_len;
                    data_len += u64::from(*len);
                    written.insert(*off, at);
                    at
                }
            };
            // Consecutive ids with the same content: one entry with a run length.
            if let Some(last) = entries.last_mut()
                && last.offset == at
                && last.tile_id + u64::from(last.run_length) == *id
            {
                last.run_length += 1;
                continue;
            }
            entries.push(Entry {
                tile_id: *id,
                offset: at,
                length: *len,
                run_length: 1,
            });
        }
        d.flush()?;
    }

    let (root, leaves) = build_directories(&entries);
    let metadata = gzip(&serde_json::to_vec(&src.metadata()?).unwrap_or_default());
    let root_offset = HEADER_LEN as u64;
    let metadata_offset = root_offset + root.len() as u64;
    let leaf_offset = metadata_offset + metadata.len() as u64;
    let data_offset = leaf_offset + leaves.len() as u64;
    let first = boxes.first().copied().unwrap_or([0.0, 0.0, 0.0, 0.0]);
    let w = first[0].max(f64::from(h.min_lon_e7) / 1e7);
    let s = first[1].max(f64::from(h.min_lat_e7) / 1e7);
    let e = first[2].min(f64::from(h.max_lon_e7) / 1e7);
    let n = first[3].min(f64::from(h.max_lat_e7) / 1e7);
    let header = Header {
        root_offset,
        root_length: root.len() as u64,
        metadata_offset,
        metadata_length: metadata.len() as u64,
        leaf_offset,
        leaf_length: leaves.len() as u64,
        data_offset,
        data_length: data_len,
        addressed_tiles: chosen.len() as u64,
        tile_entries: entries.len() as u64,
        tile_contents: written.len() as u64,
        clustered: true,
        internal_compression: Compression::Gzip,
        tile_compression: h.tile_compression,
        tile_type: h.tile_type,
        min_zoom: h.min_zoom,
        max_zoom: last_zoom,
        // The world overview is included, so the archive covers the source's bounds.
        min_lon_e7: h.min_lon_e7,
        min_lat_e7: h.min_lat_e7,
        max_lon_e7: h.max_lon_e7,
        max_lat_e7: h.max_lat_e7,
        center_zoom: last_zoom.min(14),
        center_lon_e7: ((w + e) / 2.0 * 1e7) as i32,
        center_lat_e7: ((s + n) / 2.0 * 1e7) as i32,
    };
    {
        let mut f = std::io::BufWriter::new(File::create(&tmp)?);
        f.write_all(&header.to_bytes())?;
        f.write_all(&root)?;
        f.write_all(&metadata)?;
        f.write_all(&leaves)?;
        std::io::copy(&mut File::open(&tmp_data)?, &mut f)?;
        f.flush()?;
    }
    std::fs::rename(&tmp, out)?;
    Ok(ExtractReport {
        tiles: chosen.len() as u64,
        bytes: data_offset + data_len,
        max_zoom: last_zoom,
    })
}

/// Removes the files when dropped (missing ones are ignored).
struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Root directory (gzip, at most 16 KiB) and the leaf directories behind it.
fn build_directories(entries: &[Entry]) -> (Vec<u8>, Vec<u8>) {
    let root = gzip(&serialize_directory(entries));
    if root.len() <= 16_384 - HEADER_LEN {
        return (root, Vec::new());
    }
    let mut leaf_size = 4096usize;
    loop {
        let mut leaves = Vec::new();
        let mut root_entries = Vec::new();
        for chunk in entries.chunks(leaf_size) {
            let b = gzip(&serialize_directory(chunk));
            root_entries.push(Entry {
                tile_id: chunk[0].tile_id,
                offset: leaves.len() as u64,
                length: b.len() as u32,
                run_length: 0,
            });
            leaves.extend_from_slice(&b);
        }
        let root = gzip(&serialize_directory(&root_entries));
        if root.len() <= 16_384 - HEADER_LEN {
            return (root, leaves);
        }
        leaf_size *= 2;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn tile_ids() {
        assert_eq!(tile_id(0, 0, 0), 0);
        assert_eq!(tile_id(1, 0, 0), 1);
        assert_eq!(tile_id(1, 0, 1), 2);
        assert_eq!(tile_id(1, 1, 1), 3);
        assert_eq!(tile_id(1, 1, 0), 4);
        assert_eq!(tile_id(2, 0, 0), 5);
        assert_eq!(tile_id(12, 3423, 1763), 19_078_479);
    }

    #[test]
    fn directory_roundtrip() {
        let e = vec![
            Entry {
                tile_id: 0,
                offset: 0,
                length: 10,
                run_length: 1,
            },
            Entry {
                tile_id: 1,
                offset: 10,
                length: 20,
                run_length: 2,
            },
            Entry {
                tile_id: 9,
                offset: 5,
                length: 5,
                run_length: 1,
            },
            Entry {
                tile_id: 300,
                offset: 30,
                length: 7,
                run_length: 0,
            },
        ];
        assert_eq!(parse_directory(&serialize_directory(&e)).unwrap(), e);
        assert!(parse_directory(&[0xff]).is_err());
        assert!(parse_directory(&[200, 1]).is_err());
    }

    /// A small source archive: all tiles of z0–7, the tile content is "z/x/y".
    fn source(dir: &Path) -> PathBuf {
        let mut tiles: Vec<(u64, Vec<u8>)> = Vec::new();
        for z in 0..=7u8 {
            for x in 0..(1u32 << z) {
                for y in 0..(1u32 << z) {
                    tiles.push((tile_id(z, x, y), format!("{z}/{x}/{y}").into_bytes()));
                }
            }
        }
        tiles.sort_by_key(|t| t.0);
        let mut data = Vec::new();
        let mut entries = Vec::new();
        for (id, b) in &tiles {
            entries.push(Entry {
                tile_id: *id,
                offset: data.len() as u64,
                length: b.len() as u32,
                run_length: 1,
            });
            data.extend_from_slice(b);
        }
        let (root, leaves) = build_directories(&entries);
        let meta = gzip(br#"{"name":"test","vector_layers":[{"id":"earth"}]}"#);
        let h = Header {
            root_offset: 127,
            root_length: root.len() as u64,
            metadata_offset: 127 + root.len() as u64,
            metadata_length: meta.len() as u64,
            leaf_offset: 127 + (root.len() + meta.len()) as u64,
            leaf_length: leaves.len() as u64,
            data_offset: 127 + (root.len() + meta.len() + leaves.len()) as u64,
            data_length: data.len() as u64,
            addressed_tiles: tiles.len() as u64,
            tile_entries: entries.len() as u64,
            tile_contents: tiles.len() as u64,
            clustered: true,
            internal_compression: Compression::Gzip,
            tile_compression: Compression::None,
            tile_type: 1,
            min_zoom: 0,
            max_zoom: 7,
            min_lon_e7: -1_800_000_000,
            min_lat_e7: -850_000_000,
            max_lon_e7: 1_800_000_000,
            max_lat_e7: 850_000_000,
            center_zoom: 0,
            center_lon_e7: 0,
            center_lat_e7: 0,
        };
        let p = dir.join("src.pmtiles");
        let mut f = File::create(&p).unwrap();
        for part in [&h.to_bytes()[..], &root, &meta, &leaves, &data] {
            f.write_all(part).unwrap();
        }
        p
    }

    #[test]
    fn read_and_extract() {
        let dir = tempfile::tempdir().unwrap();
        let p = source(dir.path());
        let r = Reader::open(&p).unwrap();
        assert_eq!(Header::parse(&r.header.to_bytes()).unwrap(), r.header);
        assert_eq!(r.tile(5, 17, 11).unwrap().unwrap(), b"5/17/11");
        assert_eq!(r.tile(7, 127, 0).unwrap().unwrap(), b"7/127/0");
        assert!(r.tile(8, 0, 0).unwrap().is_none());
        assert!(r.tile(3, 8, 0).unwrap().is_none());
        assert_eq!(r.metadata().unwrap()["name"], "test");

        // Extract around Zurich: overview z0–5 complete, z6–7 only the box.
        let out = dir.path().join("out.pmtiles");
        let bounds = [8.4, 47.3, 8.6, 47.45];
        let rep = extract(&r, &[bounds], 14, u64::MAX, &out, &|| false).unwrap();
        assert_eq!(rep.max_zoom, 7);
        let e = Reader::open(&out).unwrap();
        assert_eq!(e.metadata().unwrap()["name"], "test");
        assert_eq!(e.tile(2, 3, 1).unwrap().unwrap(), b"2/3/1");
        let (x, y, _, _) = tile_range(bounds, 7);
        assert_eq!(
            e.tile(7, x, y).unwrap().unwrap(),
            format!("7/{x}/{y}").into_bytes()
        );
        assert!(e.tile(7, 0, 0).unwrap().is_none());
        // Budget: only the overview fits.
        let small = dir.path().join("small.pmtiles");
        let rep = extract(&r, &[bounds], 14, 1, &small, &|| false).unwrap();
        assert_eq!(rep.max_zoom, 5);
        assert!(
            Reader::open(&small)
                .unwrap()
                .tile(6, 33, 22)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rejects_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.pmtiles");
        std::fs::write(&p, vec![0u8; 200]).unwrap();
        assert!(matches!(Reader::open(&p), Err(PmError::NotPmtiles)));
    }

    /// Regression: a box with west > east (across the antimeridian) underflowed the tile count.
    #[test]
    fn extract_skips_inverted_boxes() {
        let dir = tempfile::tempdir().unwrap();
        let r = Reader::open(&source(dir.path())).unwrap();
        let out = dir.path().join("inv.pmtiles");
        let rep = extract(
            &r,
            &[[170.0, -10.0, -170.0, 10.0]],
            14,
            u64::MAX,
            &out,
            &|| false,
        )
        .unwrap();
        // Only the world overview: no level above 5 has cells.
        assert_eq!(rep.max_zoom, 5);
        assert!(!out.with_extension("pmtiles.data").exists());
        assert!(!out.with_extension("pmtiles.part").exists());
    }

    /// A directory whose offsets add up beyond `u64` is damaged, not a panic.
    #[test]
    fn directory_offset_overflow_is_damage() {
        let mut b = vec![];
        write_varint(&mut b, 2);
        write_varint(&mut b, 0);
        write_varint(&mut b, 1);
        write_varint(&mut b, 1);
        write_varint(&mut b, 1);
        write_varint(&mut b, 10);
        write_varint(&mut b, 1);
        write_varint(&mut b, u64::MAX);
        write_varint(&mut b, 0);
        assert!(matches!(parse_directory(&b), Err(PmError::Damaged(_))));
    }
}
