//! AFF4 (Advanced Forensic Format 4), pure Rust following the open AFF4 standard v1.0.
//!
//! An AFF4 volume is a zip with `information.turtle` (RDF/Turtle). What is read is the
//! disk image (`aff4:Image`/`aff4:DiskImage` → `aff4:dataStream`), either an
//! `aff4:Map` (segments `<map>/map` with 28-byte entries and `<map>/idx` with the
//! target URNs; targets `aff4:Zero`, `aff4:UnknownData`, `aff4:SymbolicStreamXX` or an
//! `aff4:ImageStream`) or directly an `aff4:ImageStream`. An ImageStream consists of
//! bevies `<stream>/00000000` with index `<stream>/00000000.index` (per chunk offset u64
//! and length u32). Compression: none, deflate, zlib, snappy, lz4. If a stored
//! chunk is as long as uncompressed, it is stored uncompressed.
//!
//! Encrypted streams (`aff4:EncryptedStream`) are rejected.
//!
//! Logical images (AFF4-L, ADR 0061) are read by [`Aff4LogicalSource`]: per `aff4:FileImage` one
//! file with `aff4:originalFileName`, size and timestamps; the data lies in a zip member
//! (`aff4:ZipSegment`) or in an `aff4:ImageStream`.

use crate::container::ewf::StoredHashes;
use crate::container::util::{
    CHUNK_CACHE_SLOTS, ChunkCache, Damage, FileRange, META_CACHE_SLOTS, SharedBytes, Window,
    inflate_raw, inflate_zlib, invalid, le32, le64, pread_vec, read_chunked_in,
};
use crate::{BlockDevice, Entry, ImageError, ImageSource, ReadSeek, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const FMT: &str = "aff4";
const AFF4: &str = "http://aff4.org/Schema#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const MAX_CHUNK: u64 = 64 << 20;
const MAX_MEMBER: u64 = 1 << 30;
/// `information.turtle` is split as a whole into characters and tokens (a multiple of its
/// size in memory); for disk images it is a few KiB in size.
const MAX_TURTLE: u64 = 64 << 20;
/// Logical images carry a few hundred bytes of metadata per file.
const MAX_TURTLE_LOGICAL: u64 = 2 << 30;
/// Namespace of FLOW's own properties in AFF4-L (deleted, attributes).
const FLOWN6: &str = "https://flow-n6.github.io/ns/flow#";

fn corrupt(d: impl Into<String>) -> ImageError {
    ImageError::corrupt(FMT, d)
}

// ---------------------------------------------------------------- Turtle

/// Subject → (predicate, object); predicates are shared between triples.
type Triples = HashMap<String, Vec<(Arc<str>, String)>>;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Iri(String),
    Name(String),
    /// Literal with its data type as written (`aff4:MD5`, `<http://…>`), if any.
    Lit(String, Option<String>),
    Punct(char),
}

/// Decodes the escape sequence starting with the backslash at `c[i]` into `v` and returns the
/// number of bytes it took: Turtle `ECHAR` (`\t \b \n \r \f \" \' \\`) and `UCHAR` (`\uXXXX`,
/// `\UXXXXXXXX`, written as UTF-8). Anything else keeps the escaped byte (lenient, as before).
fn unescape(c: &[u8], i: usize, v: &mut Vec<u8>) -> usize {
    let e = c[i + 1];
    let simple = match e {
        b't' => Some(b'\t'),
        b'b' => Some(0x08),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b'f' => Some(0x0c),
        _ => None,
    };
    if let Some(b) = simple {
        v.push(b);
        return 2;
    }
    let digits = match e {
        b'u' => 4,
        b'U' => 8,
        _ => 0,
    };
    if digits > 0
        && let Some(hex) = c.get(i + 2..i + 2 + digits)
        && let Some(ch) = std::str::from_utf8(hex)
            .ok()
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .and_then(char::from_u32)
    {
        let mut buf = [0u8; 4];
        v.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        return 2 + digits;
    }
    v.push(e);
    2
}

/// Splits Turtle text into tokens, one at a time (a logical image's `information.turtle` has
/// tens of millions of tokens: they are never all held at once). Works on bytes: all delimiters
/// are ASCII, so UTF-8 sequences are never split, and a multi-GiB `information.turtle` is not
/// expanded into 4-byte `char`s first.
struct Lexer<'a> {
    c: &'a [u8],
    i: usize,
    /// The next token, once looked at.
    peeked: Option<Tok>,
}

impl<'a> Lexer<'a> {
    fn new(s: &'a str) -> Lexer<'a> {
        Lexer {
            c: s.as_bytes(),
            i: 0,
            peeked: None,
        }
    }

    fn peek(&mut self) -> Option<&Tok> {
        if self.peeked.is_none() {
            self.peeked = self.scan();
        }
        self.peeked.as_ref()
    }

    fn peek_is(&mut self, t: &Tok) -> bool {
        self.peek() == Some(t)
    }

    fn take(&mut self) -> Option<Tok> {
        self.peeked.take().or_else(|| self.scan())
    }

    /// Consumes a blank node or collection from its opening bracket to the matching close.
    fn skip_blank(&mut self) {
        let mut depth = 0i32;
        while let Some(t) = self.take() {
            match t {
                Tok::Punct('[') | Tok::Punct('(') => depth += 1,
                Tok::Punct(']') | Tok::Punct(')') => {
                    depth -= 1;
                    if depth <= 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Consumes everything up to and including the next statement end.
    fn skip_statement(&mut self) {
        while let Some(t) = self.take() {
            if t == Tok::Punct('.') {
                return;
            }
        }
    }

    fn scan(&mut self) -> Option<Tok> {
        let c = self.c;
        let text = |a: usize, b: usize| {
            c.get(a..b.min(c.len()))
                .map_or_else(String::new, |t| String::from_utf8_lossy(t).into_owned())
        };
        // Turtle white space is ASCII only (`WS ::= #x20 | #x9 | #xD | #xA`).
        let ws = |b: u8| b.is_ascii_whitespace();
        // A `.` ends a statement only before white space, a comment or the end of the text.
        let stmt_end = |i: usize| c.get(i + 1).is_none_or(|n| ws(*n) || *n == b'#');
        let mut i = self.i;
        let mut out = None;
        while out.is_none() && i < c.len() {
            let ch = c[i];
            if ws(ch) {
                i += 1;
            } else if ch == b'#' {
                while i < c.len() && c[i] != b'\n' {
                    i += 1;
                }
            } else if ch == b'<' {
                let start = i + 1;
                while i < c.len() && c[i] != b'>' {
                    i += 1;
                }
                out = Some(Tok::Iri(text(start, i)));
                i += 1;
            } else if ch == b'"' || ch == b'\'' {
                let triple = i + 2 < c.len() && c[i + 1] == ch && c[i + 2] == ch;
                let mut v = Vec::new();
                i += if triple { 3 } else { 1 };
                while i < c.len() {
                    if c[i] == b'\\' && i + 1 < c.len() {
                        i += unescape(c, i, &mut v);
                        continue;
                    }
                    if c[i] == ch
                        && (!triple || (i + 2 < c.len() && c[i + 1] == ch && c[i + 2] == ch))
                    {
                        i += if triple { 3 } else { 1 };
                        break;
                    }
                    v.push(c[i]);
                    i += 1;
                }
                // Data type (kept for `aff4:hash`) or language (discarded).
                let mut dtype = None;
                if i + 1 < c.len() && c[i] == b'^' && c[i + 1] == b'^' {
                    i += 2;
                    let start = i;
                    if i < c.len() && c[i] == b'<' {
                        while i < c.len() && c[i] != b'>' {
                            i += 1;
                        }
                        i += 1;
                    } else {
                        while i < c.len()
                            && !ws(c[i])
                            && !matches!(c[i], b';' | b',' | b']')
                            && !(c[i] == b'.' && c.get(i + 1).is_none_or(|n| ws(*n)))
                        {
                            i += 1;
                        }
                    }
                    dtype = Some(text(start, i));
                } else if i < c.len() && c[i] == b'@' {
                    while i < c.len() && !ws(c[i]) && !matches!(c[i], b';' | b',' | b'.') {
                        i += 1;
                    }
                }
                out = Some(Tok::Lit(String::from_utf8_lossy(&v).into_owned(), dtype));
            } else if matches!(ch, b';' | b',' | b'[' | b']' | b'(' | b')') {
                out = Some(Tok::Punct(ch as char));
                i += 1;
            } else if ch == b'.' && stmt_end(i) {
                out = Some(Tok::Punct('.'));
                i += 1;
            } else {
                let start = i;
                while i < c.len()
                    && !ws(c[i])
                    && !matches!(c[i], b';' | b',' | b'[' | b']' | b'(' | b')' | b'<' | b'"')
                {
                    if c[i] == b'.' && stmt_end(i) {
                        break;
                    }
                    i += 1;
                }
                out = Some(Tok::Name(text(start, i)));
            }
        }
        self.i = i;
        out
    }
}

/// A small Turtle parser for the subset used in AFF4 (prefixes, subject blocks
/// with `;`/`,`, IRIs, prefixed names, typed literals, `a`; blank nodes are skipped).
/// Predicates are shared (one allocation per distinct predicate, not per triple).
fn parse_turtle(s: &str) -> Triples {
    let mut lx = Lexer::new(s);
    let mut prefixes: HashMap<String, String> = HashMap::new();
    let mut preds: HashMap<String, Arc<str>> = HashMap::new();
    let mut out: Triples = HashMap::new();
    let expand = |t: &Tok, prefixes: &HashMap<String, String>| -> Option<String> {
        match t {
            Tok::Iri(s) => Some(s.clone()),
            Tok::Lit(s, _) => Some(s.clone()),
            Tok::Name(n) if n == "a" => Some(RDF_TYPE.to_string()),
            // Numbers and booleans without quotes (`aff4:size 3000000`, pyaff4).
            Tok::Name(n) if n == "true" || n == "false" || n.parse::<f64>().is_ok() => {
                Some(n.clone())
            }
            Tok::Name(n) => {
                let (p, local) = n.split_once(':')?;
                Some(format!("{}{local}", prefixes.get(p)?))
            }
            Tok::Punct(_) => None,
        }
    };
    loop {
        // 1 = prefix declaration, 2 = other directive (`@base`): skipped up to the dot.
        let directive = match lx.peek() {
            None => break,
            Some(Tok::Name(n)) if n == "@prefix" || n.eq_ignore_ascii_case("prefix") => 1,
            Some(Tok::Name(n)) if n.starts_with('@') => 2,
            Some(_) => 0,
        };
        if directive == 1 {
            lx.take();
            if let (Some(Tok::Name(p)), Some(Tok::Iri(iri))) = (lx.take(), lx.take()) {
                prefixes.insert(p.trim_end_matches(':').to_string(), iri);
            }
            if lx.peek_is(&Tok::Punct('.')) {
                lx.take();
            }
            continue;
        }
        if directive == 2 {
            lx.skip_statement();
            continue;
        }
        // Subject
        let subj = if lx.peek_is(&Tok::Punct('[')) {
            lx.skip_blank();
            None
        } else {
            lx.take().and_then(|t| expand(&t, &prefixes))
        };
        // Predicate-object list up to '.'
        while let Some(pt) = lx.take() {
            if pt == Tok::Punct('.') {
                break;
            }
            let pred: Option<Arc<str>> = expand(&pt, &prefixes).map(|p| match preds.get(&p) {
                Some(a) => a.clone(),
                None => {
                    let a: Arc<str> = Arc::from(p.as_str());
                    preds.insert(p, a.clone());
                    a
                }
            });
            loop {
                let blank = match lx.peek() {
                    None => break,
                    Some(t) => *t == Tok::Punct('[') || *t == Tok::Punct('('),
                };
                let obj = if blank {
                    lx.skip_blank();
                    None
                } else {
                    let ot = lx.take();
                    match (&ot, &pred) {
                        // `aff4:hash "…"^^aff4:SHA1`: keep the algorithm (see [`HASH_SEP`]).
                        (Some(Tok::Lit(v, Some(dt))), Some(p)) if &**p == HASH_PRED => {
                            let dt = match dt.strip_prefix('<') {
                                Some(iri) => Some(iri.trim_end_matches('>').to_string()),
                                None => expand(&Tok::Name(dt.clone()), &prefixes),
                            };
                            dt.map(|d| format!("{d}{HASH_SEP}{v}"))
                        }
                        (Some(t), _) => expand(t, &prefixes),
                        (None, _) => None,
                    }
                };
                if let (Some(s), Some(p), Some(o)) = (&subj, &pred, obj) {
                    match out.get_mut(s) {
                        Some(v) => v.push((p.clone(), o)),
                        None => {
                            out.insert(s.clone(), vec![(p.clone(), o)]);
                        }
                    }
                }
                if lx.peek_is(&Tok::Punct(',')) {
                    lx.take();
                    continue;
                }
                break;
            }
            match lx.peek() {
                Some(Tok::Punct(';')) => {
                    lx.take();
                    while lx.peek_is(&Tok::Punct(';')) {
                        lx.take();
                    }
                }
                Some(Tok::Punct('.')) => {
                    lx.take();
                    break;
                }
                Some(_) => {
                    // Syntax error: jump to the next dot.
                    lx.skip_statement();
                    break;
                }
                None => break,
            }
        }
    }
    out
}

/// Full IRI of `aff4:hash`. Its typed literals are stored as `<data type IRI>` [`HASH_SEP`]
/// `<value>` so that the algorithm is not lost.
const HASH_PRED: &str = "http://aff4.org/Schema#hash";
const HASH_SEP: char = '\u{1f}';

/// Linear hashes (`aff4:MD5`, `aff4:SHA1`, `aff4:SHA256`) of subject `s`; others (block map
/// hashes, SHA-512, …) are ignored. Values must be hex of the right length.
fn linear_hashes(t: &Triples, s: &str, into: &mut StoredHashes) {
    let Some(props) = t.get(s) else {
        return;
    };
    for (p, o) in props {
        if &**p != HASH_PRED {
            continue;
        }
        let Some((dt, v)) = o.split_once(HASH_SEP) else {
            continue;
        };
        let v = v.trim().to_ascii_lowercase();
        let (slot, len) = match dt.strip_prefix(AFF4) {
            Some("MD5") => (&mut into.md5, 32),
            Some("SHA1") => (&mut into.sha1, 40),
            Some("SHA256") => (&mut into.sha256, 64),
            _ => continue,
        };
        if slot.is_none() && v.len() == len && v.bytes().all(|b| b.is_ascii_hexdigit()) {
            *slot = Some(v);
        }
    }
}

/// Stored hashes of the image whose data stream is `data_urn`: those of the image object, else
/// those of the data stream itself.
fn image_hashes(t: &Triples, images: &[String], data_urn: &str) -> StoredHashes {
    let mut stored = StoredHashes::default();
    if let Some(img) = images
        .iter()
        .find(|i| prop(t, i, "dataStream") == Some(data_urn))
        .or(images.first())
    {
        linear_hashes(t, img, &mut stored);
    }
    linear_hashes(t, data_urn, &mut stored);
    stored
}

fn prop<'a>(t: &'a Triples, s: &str, p: &str) -> Option<&'a str> {
    t.get(s)?
        .iter()
        .find(|(k, _)| k.strip_prefix(AFF4) == Some(p))
        .map(|(_, v)| v.as_str())
}

fn has_type(t: &Triples, s: &str, ty: &str) -> bool {
    t.get(s).is_some_and(|v| {
        v.iter()
            .any(|(k, o)| &**k == RDF_TYPE && o.strip_prefix(AFF4) == Some(ty))
    })
}

fn subjects_of_type(t: &Triples, ty: &str) -> Vec<String> {
    let mut v: Vec<String> = t.keys().filter(|s| has_type(t, s, ty)).cloned().collect();
    v.sort();
    v
}

// ---------------------------------------------------------------- zip members

#[derive(Clone, Copy)]
struct Member {
    index: usize,
    /// Data offset in the file if stored uncompressed.
    stored_at: Option<u64>,
    size: u64,
    /// Recovered from its local header (central directory missing): data start, compressed
    /// size, CRC-32 and method.
    scanned: Option<(u64, u64, u32, super::archive::ZipMethod)>,
}

struct Volume {
    file: crate::hostfile::HostFile,
    /// `None` if the central directory is missing (truncated volume): members then come from
    /// their local headers (`Member::scanned`).
    archive: Option<Mutex<zip::ZipArchive<FileRange>>>,
    /// Notes on a damaged volume.
    warnings: Vec<String>,
    members: HashMap<String, Member>,
    member_cache: ChunkCache,
    /// URN of the volume (zip comment or `container.description`), if known: members
    /// are then named relative to it (`/Docs/a.bin/00000000` for `aff4://<vol>//Docs/a.bin`).
    urn: Option<String>,
}

fn hex_val(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Percent-decoding at byte level (no `&str` slicing: multibyte characters
/// after `%` must not lead to a panic).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2]))
        {
            let v = (h << 4) | l;
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Volume {
    fn open(path: &Path) -> Result<Volume> {
        let file = crate::hostfile::HostFile::open(path)?;
        let flen = file.len()?;
        let ar = match zip::ZipArchive::new(FileRange::new(
            crate::hostfile::HostFile::open(path)?,
            0,
            flen,
        )) {
            Ok(ar) => ar,
            Err(e) => return Volume::open_scanned(file, flen, &e.to_string()),
        };
        let mut members = HashMap::new();
        // Damaged members: their data reads as missing, the rest of the volume stays usable.
        let mut bad = (0usize, String::new());
        for i in 0..ar.len() {
            // Directory data only; the data start of stored members comes from one small read of
            // the local header (`by_index_raw` read it through the buffered archive reader:
            // a large read per member, scattered over the whole volume).
            let f = match ar.by_index_data(i) {
                Ok(f) => f,
                Err(e) => {
                    bad.0 += 1;
                    if bad.0 == 1 {
                        bad.1 = format!("member {i}: {e}");
                    }
                    continue;
                }
            };
            let Ok(name) = f.name() else { continue };
            let size = f.size();
            let stored_at =
                if f.compression() == zip::CompressionMethod::Stored && !f.encrypted() {
                    match super::archive::local_data_start(&file, 0, f.header_start()) {
                        Ok(s) => Some(s),
                        Err(e) => {
                            bad.0 += 1;
                            if bad.0 == 1 {
                                bad.1 = format!("{name}: {e}");
                            }
                            None
                        }
                    }
                } else {
                    None
                }
                .filter(|s| s.checked_add(size).is_some_and(|e| e <= flen));
            members.insert(
                percent_decode(&name),
                Member {
                    index: i,
                    stored_at,
                    size,
                    scanned: None,
                },
            );
        }
        let comment = String::from_utf8_lossy(ar.comment()).trim().to_string();
        let warnings = (bad.0 > 0)
            .then(|| {
                format!(
                    "{} zip member(s) with a damaged header, their data is missing (e.g. {})",
                    bad.0, bad.1
                )
            })
            .into_iter()
            .collect();
        let vol = Volume {
            file,
            archive: Some(Mutex::new(ar)),
            warnings,
            members,
            member_cache: ChunkCache::new(2),
            urn: comment.starts_with("aff4://").then_some(comment),
        };
        Ok(vol.with_description_urn())
    }

    /// A volume whose zip central directory is missing or unreadable (truncated copy, overwritten
    /// end): its members are recovered from their local headers, like zip archives (ADR 0065).
    /// Everything up to the first damaged member stays readable; the rest reads as missing.
    fn open_scanned(file: crate::hostfile::HostFile, flen: u64, why: &str) -> Result<Volume> {
        let mut notes = Vec::new();
        let found = super::zipscan::scan(&file, 0, flen, &mut notes);
        if found.is_empty() {
            return Err(corrupt(why.to_string()));
        }
        let mut members = HashMap::new();
        for (index, f) in found.into_iter().enumerate() {
            let Ok(m) = f.member else { continue };
            let fits = m.start.checked_add(m.csize).is_some_and(|e| e <= flen);
            if !fits {
                continue;
            }
            let stored = m.method == super::archive::ZipMethod::Stored && m.csize == m.size;
            members.insert(
                percent_decode(&f.name),
                Member {
                    index,
                    stored_at: stored.then_some(m.start),
                    size: m.size,
                    scanned: Some((m.start, m.csize, m.crc, m.method)),
                },
            );
        }
        let mut warnings = vec![format!(
            "zip central directory not readable ({why}); {} member(s) recovered from their local headers – truncated or damaged volume, later data may be missing",
            members.len()
        )];
        warnings.extend(notes);
        let vol = Volume {
            file,
            archive: None,
            warnings,
            members,
            member_cache: ChunkCache::new(2),
            urn: None,
        };
        Ok(vol.with_description_urn())
    }

    /// Takes the volume URN from `container.description` if the zip comment had none.
    fn with_description_urn(mut self) -> Volume {
        let vol = &mut self;
        if vol.urn.is_none()
            && let Some(m) = vol.members.get("container.description").copied()
            && m.size < 4096
            && let Ok(d) = vol.whole_unbounded(m)
        {
            let d = String::from_utf8_lossy(&d).trim().to_string();
            if d.starts_with("aff4://") {
                vol.urn = Some(d);
            }
        }
        self
    }

    /// Content of a member recovered from its local header (see [`Volume::open_scanned`]),
    /// checked against its CRC-32.
    fn scanned_data(&self, m: Member, limit: u64) -> io::Result<Vec<u8>> {
        let Some((start, csize, crc, method)) = m.scanned else {
            return Err(invalid("zip member without location"));
        };
        if m.size > limit || csize > limit.saturating_mul(2).max(1 << 20) {
            return Err(invalid("zip member too large"));
        }
        let raw = pread_vec(&self.file, start, csize, csize)?;
        let v = match method {
            super::archive::ZipMethod::Stored => raw,
            super::archive::ZipMethod::Deflate => inflate_raw(
                &raw,
                usize::try_from(m.size.saturating_add(1)).unwrap_or(usize::MAX),
            )?,
            super::archive::ZipMethod::Lzma => {
                return Err(invalid("LZMA zip member in a damaged volume"));
            }
        };
        if v.len() as u64 != m.size {
            return Err(invalid("zip member shorter than stated"));
        }
        if crc32fast::hash(&v) != crc {
            return Err(invalid("zip member fails its CRC-32"));
        }
        Ok(v)
    }

    /// Member for `urn/suffix` (also without the `aff4://` prefix).
    fn find(&self, urn: &str, suffix: &str) -> Option<Member> {
        let full = format!("{urn}/{suffix}");
        if let Some(m) = self.members.get(&full) {
            return Some(*m);
        }
        if let Some(rest) = self.relative(urn)
            && let Some(m) = self.members.get(&format!("{rest}/{suffix}"))
        {
            return Some(*m);
        }
        let short = full.strip_prefix("aff4://")?;
        self.members.get(short).copied()
    }

    /// Part of a URN after the volume URN, percent-decoded (`aff4://v//a%20b` → `/a b`).
    fn relative(&self, urn: &str) -> Option<String> {
        let rest = urn.strip_prefix(self.urn.as_deref()?)?.strip_prefix('/')?;
        Some(percent_decode(rest))
    }

    fn whole(&self, m: Member) -> io::Result<Arc<Vec<u8>>> {
        self.member_cache.get_or(m.index as u64, || {
            if let Some(off) = m.stored_at {
                return pread_vec(&self.file, off, m.size, MAX_MEMBER);
            }
            if m.size > MAX_MEMBER {
                return Err(invalid("zip member too large"));
            }
            let Some(archive) = &self.archive else {
                return self.scanned_data(m, MAX_MEMBER);
            };
            let mut ar = archive
                .lock()
                .map_err(|_| io::Error::other("lock poisoned"))?;
            let mut f = ar.by_index(m.index).map_err(|e| invalid(e.to_string()))?;
            // Capacity not from the (untrusted) size field: grows with the data.
            let mut v = Vec::with_capacity(m.size.min(16 << 20) as usize);
            // One byte beyond the size: the zip reader verifies the CRC-32 only when it
            // reaches the end of the member (and fails itself if the data is longer).
            (&mut f)
                .take(m.size.saturating_add(1))
                .read_to_end(&mut v)?;
            if v.len() as u64 != m.size {
                return Err(invalid("zip member shorter than stated"));
            }
            Ok(v)
        })
    }

    /// Whole member without cache and without the limit for data members (`information.turtle`
    /// of logical images); the caller checks the limit.
    fn whole_unbounded(&self, m: Member) -> io::Result<Vec<u8>> {
        if let Some(off) = m.stored_at {
            return pread_vec(&self.file, off, m.size, m.size);
        }
        let Some(archive) = &self.archive else {
            return self.scanned_data(m, m.size);
        };
        let mut ar = archive
            .lock()
            .map_err(|_| io::Error::other("lock poisoned"))?;
        let mut f = ar.by_index(m.index).map_err(|e| invalid(e.to_string()))?;
        let mut v = Vec::with_capacity(m.size.min(16 << 20) as usize);
        // One byte beyond the size so that the CRC-32 is verified (see `whole`).
        (&mut f)
            .take(m.size.saturating_add(1))
            .read_to_end(&mut v)?;
        if v.len() as u64 != m.size {
            return Err(invalid("zip member shorter than stated"));
        }
        Ok(v)
    }

    fn read_range(&self, m: Member, off: u64, len: u64) -> io::Result<Vec<u8>> {
        if off.checked_add(len).is_none_or(|e| e > m.size) {
            return Err(invalid("range outside the zip member"));
        }
        if let Some(base) = m.stored_at {
            return pread_vec(&self.file, base.saturating_add(off), len, MAX_CHUNK * 2);
        }
        let w = self.whole(m)?;
        w.get(off as usize..(off + len) as usize)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| invalid("range outside the zip member"))
    }
}

// ---------------------------------------------------------------- Streams

#[derive(Clone, Copy, Debug, PartialEq)]
enum Compression {
    None,
    Deflate,
    Zlib,
    Snappy,
    Lz4,
}

fn compression(uri: Option<&str>) -> Result<Compression> {
    let Some(u) = uri else {
        return Ok(Compression::None);
    };
    let l = u.to_ascii_lowercase();
    Ok(if l.contains("snappy") {
        Compression::Snappy
    } else if l.contains("lz4") {
        Compression::Lz4
    } else if l.contains("zlib") {
        Compression::Zlib
    } else if l.contains("rfc1951") || l.contains("deflate") {
        Compression::Deflate
    } else if l.contains("nullcompressor") || l.contains("stored") || l.is_empty() {
        Compression::None
    } else {
        return Err(ImageError::Unsupported(format!("AFF4 compression {u}")));
    })
}

/// Format of the bevy index segments; determined once per stream.
#[derive(Clone, Copy, Debug, PartialEq)]
enum IndexFormat {
    /// Standard: 12 bytes per entry (u64 offset, u32 length).
    Wide,
    /// Older writers: only u32 offsets, length = next offset − own.
    Legacy,
}

/// Determine the index format from the length of the index segment and the expected chunk
/// count of the bevy. If the length fits exactly one format, that decides;
/// otherwise fall back to divisibility (12 before 4).
fn detect_index_format(len: usize, expected: u64) -> Option<IndexFormat> {
    let len = len as u64;
    if expected > 0 {
        if expected.checked_mul(12) == Some(len) {
            return Some(IndexFormat::Wide);
        }
        if expected.checked_mul(4) == Some(len) {
            return Some(IndexFormat::Legacy);
        }
    }
    if len.is_multiple_of(12) {
        Some(IndexFormat::Wide)
    } else if len.is_multiple_of(4) {
        Some(IndexFormat::Legacy)
    } else {
        None
    }
}

/// Read entry `within` from an index segment → (offset, length).
/// `data_size` is the size of the bevy data segment (end of the last
/// legacy entry).
fn index_entry(
    index: &[u8],
    fmt: IndexFormat,
    within: u64,
    data_size: u64,
) -> io::Result<(u64, u64)> {
    match fmt {
        IndexFormat::Wide => {
            if within >= (index.len() / 12) as u64 {
                return Err(invalid("chunk outside the index segment"));
            }
            let e = (within * 12) as usize;
            let off = le64(index, e).ok_or_else(|| invalid("index too short"))?;
            let len = le32(index, e + 8).ok_or_else(|| invalid("index too short"))? as u64;
            Ok((off, len))
        }
        IndexFormat::Legacy => {
            let n = (index.len() / 4) as u64;
            if within >= n {
                return Err(invalid("chunk outside the index segment"));
            }
            let e = (within * 4) as usize;
            let off = le32(index, e).ok_or_else(|| invalid("index too short"))? as u64;
            let end = if within + 1 < n {
                le32(index, e + 4).ok_or_else(|| invalid("index too short"))? as u64
            } else {
                data_size
            };
            let len = end
                .checked_sub(off)
                .ok_or_else(|| invalid("index not monotonic"))?;
            Ok((off, len))
        }
    }
}

struct Stream {
    urn: String,
    index_format: OnceLock<IndexFormat>,
    size: u64,
    chunk_size: u64,
    per_bevy: u64,
    compression: Compression,
    index_cache: ChunkCache,
    chunk_cache: ChunkCache,
}

impl Stream {
    fn new(t: &Triples, urn: &str) -> Result<Stream> {
        let num = |p: &str| prop(t, urn, p).and_then(|v| v.trim().parse::<u64>().ok());
        let size = num("size").ok_or_else(|| corrupt(format!("{urn}: aff4:size missing")))?;
        let chunk_size = num("chunkSize").unwrap_or(32768);
        let per_bevy = num("chunksInSegment").unwrap_or(2048);
        if chunk_size == 0 || chunk_size > MAX_CHUNK || per_bevy == 0 || per_bevy > 1 << 24 {
            return Err(corrupt(format!("{urn}: implausible chunk parameters")));
        }
        Ok(Stream {
            urn: urn.to_string(),
            index_format: OnceLock::new(),
            size,
            chunk_size,
            per_bevy,
            compression: compression(prop(t, urn, "compressionMethod"))?,
            index_cache: ChunkCache::new(META_CACHE_SLOTS),
            chunk_cache: ChunkCache::new(CHUNK_CACHE_SLOTS),
        })
    }

    fn load_chunk(&self, vol: &Volume, idx: u64) -> io::Result<Vec<u8>> {
        let bevy = idx / self.per_bevy;
        let within = idx % self.per_bevy;
        let name = format!("{bevy:08}");
        let data = vol
            .find(&self.urn, &name)
            .ok_or_else(|| invalid(format!("bevy {name} missing")))?;
        let imember = vol
            .find(&self.urn, &format!("{name}.index"))
            .ok_or_else(|| invalid(format!("index {name} missing")))?;
        let index = self
            .index_cache
            .get_or(bevy, || Ok(vol.whole(imember)?.to_vec()))?;
        let want = self.chunk_size.min(
            self.size
                .saturating_sub(idx.saturating_mul(self.chunk_size)),
        );
        let fmt = match self.index_format.get() {
            Some(f) => *f,
            None => {
                let total = self.size.div_ceil(self.chunk_size);
                let expected = total
                    .saturating_sub(bevy.saturating_mul(self.per_bevy))
                    .min(self.per_bevy);
                let f = detect_index_format(index.len(), expected)
                    .ok_or_else(|| invalid("index segment has an unknown format"))?;
                *self.index_format.get_or_init(|| f)
            }
        };
        let (off, len) = index_entry(&index, fmt, within, data.size)?;
        let raw = vol.read_range(data, off, len)?;
        let limit = self.chunk_size as usize;
        if len == want || self.compression == Compression::None {
            if (raw.len() as u64) < want {
                return Err(invalid(format!(
                    "chunk {idx} holds {} of {want} bytes",
                    raw.len()
                )));
            }
            return Ok(raw);
        }
        let out = match self.compression {
            Compression::None => raw,
            Compression::Deflate => inflate_raw(&raw, limit)?,
            Compression::Zlib => inflate_zlib(&raw, limit)?,
            Compression::Snappy => {
                let n = snap::raw::decompress_len(&raw).map_err(|e| invalid(e.to_string()))?;
                if n > limit {
                    return Err(invalid("snappy chunk too large"));
                }
                snap::raw::Decoder::new()
                    .decompress_vec(&raw)
                    .map_err(|e| invalid(e.to_string()))?
            }
            Compression::Lz4 => {
                lz4_flex::block::decompress(&raw, limit).map_err(|e| invalid(e.to_string()))?
            }
        };
        // A chunk that decompresses short would otherwise be padded with zeros unnoticed.
        if (out.len() as u64) < want {
            return Err(invalid(format!(
                "chunk {idx} decompressed to {} of {want} bytes",
                out.len()
            )));
        }
        Ok(out)
    }

    fn read_at(
        &self,
        vol: &Volume,
        offset: u64,
        buf: &mut [u8],
        damage: Option<(&Damage, Window)>,
    ) -> io::Result<usize> {
        read_chunked_in(self.size, self.chunk_size, offset, buf, damage, |i| {
            self.chunk_cache.get_or(i, || self.load_chunk(vol, i))
        })
    }
}

// ---------------------------------------------------------------- map and device

#[derive(Clone, Copy, Debug)]
enum Target {
    Zero,
    Pattern(u8),
    /// Repeated String Stream (AFF4 Standard 4.4): `aff4:UnknownData` (`UNKNOWN`) and
    /// `aff4:UnreadableData` (`UNREADABLEDATA`), in tiles of 1 MiB (the string is cut off at the
    /// end of each tile), as the reference implementation reads them.
    Repeated(&'static [u8]),
    Stream(usize),
}

/// Tile size of the Repeated String Streams (AFF4 Standard 4.4).
const REPEAT_TILE: u64 = 1 << 20;

/// Fills `dst` with the Repeated String Stream `s` from target offset `toff`.
fn fill_repeated(dst: &mut [u8], s: &[u8], toff: u64) {
    let n = s.len() as u64;
    for (i, b) in dst.iter_mut().enumerate() {
        let in_tile = toff.wrapping_add(i as u64) % REPEAT_TILE;
        *b = s[(in_tile % n) as usize];
    }
}

#[derive(Clone, Copy, Debug)]
struct MapEntry {
    mapped: u64,
    len: u64,
    target_off: u64,
    target: Target,
}

pub struct Aff4Device {
    vol: Volume,
    size: u64,
    streams: Vec<Stream>,
    map: Vec<MapEntry>,
    path: PathBuf,
    /// Notes from opening and unreadable chunks (read as zeros).
    damage: Damage,
    /// Hashes of the full image stored in the volume (`aff4:hash`).
    stored: StoredHashes,
}

/// `legacy_zero`: written by FLOW before 2026-11-26, which mapped unreadable ranges to
/// `aff4:UnreadableData` but hashed them as zeros – read as zeros so its stored hash still verifies.
fn target_of(
    t: &Triples,
    urn: &str,
    streams: &mut Vec<Stream>,
    legacy_zero: bool,
) -> Result<Target> {
    if let Some(rest) = urn.strip_prefix(AFF4) {
        match rest {
            "Zero" => return Ok(Target::Zero),
            "UnknownData" => return Ok(Target::Repeated(b"UNKNOWN")),
            "UnreadableData" if legacy_zero => return Ok(Target::Zero),
            "UnreadableData" => return Ok(Target::Repeated(b"UNREADABLEDATA")),
            _ => {}
        }
        if let Some(hex) = rest.strip_prefix("SymbolicStream")
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            return Ok(Target::Pattern(b));
        }
        return Err(ImageError::Unsupported(format!("AFF4 map target {urn}")));
    }
    if let Some(i) = streams.iter().position(|s| s.urn == urn) {
        return Ok(Target::Stream(i));
    }
    if has_type(t, urn, "EncryptedStream") {
        return Err(ImageError::Encrypted("AFF4 EncryptedStream".into()));
    }
    if !has_type(t, urn, "ImageStream") && prop(t, urn, "chunkSize").is_none() {
        return Err(ImageError::Unsupported(format!(
            "AFF4 map target {urn} is not an ImageStream"
        )));
    }
    streams.push(Stream::new(t, urn)?);
    Ok(Target::Stream(streams.len() - 1))
}

/// Was the volume written by FLOW (`aff4:tool "FLOW <version>"`)? Versions before 2026-11-26
/// mapped unreadable ranges to `aff4:UnreadableData` but stored a hash over zeros. Since then
/// FLOW never writes `aff4:UnreadableData`, so treating every FLOW volume like this is harmless.
fn written_by_old_flow(t: &Triples) -> bool {
    subjects_of_type(t, "ZipVolume").iter().any(|v| {
        prop(t, v, "tool").is_some_and(|tool| tool.trim().trim_matches('"').starts_with("FLOW "))
    })
}

impl Aff4Device {
    pub fn open(path: &Path) -> Result<Aff4Device> {
        let vol = Volume::open(path)?;
        if vol
            .members
            .get("information.turtle")
            .is_some_and(|m| m.size > MAX_TURTLE)
        {
            return Err(ImageError::Unsupported(
                "AFF4 with a very large information.turtle (logical image AFF4-L?)".into(),
            ));
        }
        let t = load_turtle(&vol, MAX_TURTLE)?;
        Aff4Device::from_turtle(vol, &t, path)
    }

    /// Disk image of an opened volume with its parsed `information.turtle`.
    fn from_turtle(vol: Volume, t: &Triples, path: &Path) -> Result<Aff4Device> {
        if !subjects_of_type(t, "EncryptedStream").is_empty() {
            return Err(ImageError::Encrypted("AFF4 EncryptedStream".into()));
        }
        let mut images = subjects_of_type(t, "DiskImage");
        for ty in ["Image", "ContiguousImage", "VolumeImage"] {
            for s in subjects_of_type(t, ty) {
                if !images.contains(&s) {
                    images.push(s);
                }
            }
        }
        let data_urn = images
            .iter()
            .find_map(|i| prop(t, i, "dataStream").map(str::to_string))
            .or_else(|| subjects_of_type(t, "Map").into_iter().next())
            .or_else(|| {
                let mut s = subjects_of_type(t, "ImageStream");
                s.sort_by_key(|u| {
                    std::cmp::Reverse(
                        prop(t, u, "size")
                            .and_then(|v| v.parse::<u64>().ok())
                            .unwrap_or(0),
                    )
                });
                s.into_iter().next()
            });
        let Some(data_urn) = data_urn else {
            if !subjects_of_type(t, "FileImage").is_empty() {
                return Err(ImageError::Unsupported(
                    "logical AFF4 image (AFF4-L): open as a file source (Aff4LogicalSource)".into(),
                ));
            }
            return Err(corrupt("no disk image found in the volume"));
        };
        // Stored hashes describe the logical image (the full disk): those of the image object, else
        // those of its data stream (map, or an ImageStream read directly). The hashes of an
        // ImageStream behind a map cover only the stored data and are ignored, like per-bevy hashes.
        let stored = image_hashes(t, &images, &data_urn);
        let damage = Damage::new("AFF4");
        for w in &vol.warnings {
            damage.note(w.clone());
        }
        let mut streams = Vec::new();
        let (size, map) = if has_type(t, &data_urn, "Map") {
            let size = prop(t, &data_urn, "size")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .ok_or_else(|| corrupt("map without aff4:size"))?;
            let mm = vol
                .find(&data_urn, "map")
                .ok_or_else(|| corrupt("map segment missing"))?;
            let im = vol
                .find(&data_urn, "idx")
                .ok_or_else(|| corrupt("map idx segment missing"))?;
            let raw = vol.whole(mm)?;
            let idx = vol.whole(im)?;
            let names: Vec<String> = String::from_utf8_lossy(&idx)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            // An unusable map target reads as zeros (reported); encrypted
            // targets remain an error.
            let legacy_zero = written_by_old_flow(t);
            let mut targets = Vec::new();
            for n in &names {
                targets.push(match target_of(t, n, &mut streams, legacy_zero) {
                    Ok(x) => x,
                    Err(e @ ImageError::Encrypted(_)) => return Err(e),
                    Err(e) => {
                        damage.note(format!("map target {n}: {e} – reads as zeros"));
                        Target::Zero
                    }
                });
            }
            let mut map = Vec::new();
            for e in raw.as_chunks::<28>().0 {
                let (mapped, len, toff, tid) = (
                    le64(e, 0).unwrap_or(0),
                    le64(e, 8).unwrap_or(0),
                    le64(e, 16).unwrap_or(0),
                    le32(e, 24).unwrap_or(0),
                );
                let Some(&target) = targets.get(tid as usize) else {
                    damage.note(format!("map target {tid} unknown, range reads as zeros"));
                    continue;
                };
                if len == 0 || mapped.checked_add(len).is_none() || toff.checked_add(len).is_none()
                {
                    continue;
                }
                map.push(MapEntry {
                    mapped,
                    len,
                    target_off: toff,
                    target,
                });
            }
            map.sort_by_key(|e| e.mapped);
            // Ranges the acquiring tool could not read: say so, with the bytes they read as.
            let mut marked = [0u64; 2];
            for e in &map {
                match e.target {
                    Target::Repeated(s) if s == b"UNREADABLEDATA" => marked[0] += e.len,
                    Target::Repeated(_) => marked[1] += e.len,
                    _ => {}
                }
            }
            if marked[0] > 0 {
                damage.note(format!(
                    "{} bytes marked unreadable by the acquiring tool (aff4:UnreadableData); they \
                     read as the repeated string UNREADABLEDATA (AFF4 Standard)",
                    marked[0]
                ));
            }
            if marked[1] > 0 {
                damage.note(format!(
                    "{} bytes not acquired (aff4:UnknownData); they read as the repeated string \
                     UNKNOWN (AFF4 Standard)",
                    marked[1]
                ));
            }
            (size, map)
        } else {
            let tgt = target_of(t, &data_urn, &mut streams, false)?;
            let size = match tgt {
                Target::Stream(i) => streams[i].size,
                _ => 0,
            };
            (
                size,
                vec![MapEntry {
                    mapped: 0,
                    len: size,
                    target_off: 0,
                    target: tgt,
                }],
            )
        };
        Ok(Aff4Device {
            vol,
            size,
            streams,
            map,
            path: path.to_path_buf(),
            damage,
            stored,
        })
    }

    pub fn files(&self) -> Vec<PathBuf> {
        vec![self.path.clone()]
    }

    /// Hashes of the full image stored in the volume by the acquiring tool (`aff4:hash` with
    /// MD5/SHA-1/SHA-256 on the image or its map).
    pub fn stored_hashes(&self) -> &StoredHashes {
        &self.stored
    }
}

impl BlockDevice for Aff4Device {
    fn size(&self) -> u64 {
        self.size
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.warnings()
    }

    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.damage.ranges()
    }

    fn damage_in(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        self.damage.overlap(offset, len, out)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - offset) as usize;
        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let i = self.map.partition_point(|e| e.mapped <= pos);
            let cur = i
                .checked_sub(1)
                .map(|j| self.map[j])
                .filter(|e| pos < e.mapped.saturating_add(e.len));
            let Some(e) = cur else {
                // Gap up to the next entry: zeros.
                let next = self.map.get(i).map(|e| e.mapped).unwrap_or(self.size);
                let n = ((next - pos) as usize).min(want - done);
                buf[done..done + n].fill(0);
                done += n;
                continue;
            };
            let n = usize::try_from(e.mapped.saturating_add(e.len) - pos)
                .unwrap_or(usize::MAX)
                .min(want - done);
            let dst = &mut buf[done..done + n];
            match e.target {
                Target::Zero => dst.fill(0),
                Target::Pattern(b) => dst.fill(b),
                Target::Repeated(r) => {
                    fill_repeated(dst, r, e.target_off.saturating_add(pos - e.mapped));
                }
                Target::Stream(s) => {
                    let toff = e.target_off.saturating_add(pos - e.mapped);
                    let got = match self.streams.get(s) {
                        Some(st) => {
                            let window = Window {
                                device: e.mapped,
                                source: e.target_off,
                                len: e.len,
                            };
                            st.read_at(&self.vol, toff, dst, Some((&self.damage, window)))?
                        }
                        None => 0,
                    };
                    if got < n {
                        dst[got..].fill(0);
                        self.damage.bad(
                            pos + got as u64,
                            (n - got) as u64,
                            &"AFF4 map points beyond the end of the stream",
                        );
                    }
                }
            }
            done += n;
        }
        Ok(done)
    }
}

// ---------------------------------------------------------------- AFF4-L

/// `2026-11-14T10:00:00Z`, `…T10:00:00.123+01:00` → Unix seconds.
pub(crate) fn xsd_datetime(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-');
    let (y, mo, da): (i64, i64, i64) = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    let (clock, offset) = match time.find(['Z', '+', '-']) {
        Some(i) => (&time[..i], &time[i..]),
        None => (time, ""),
    };
    let mut c = clock.splitn(3, ':');
    let h: i64 = c.next()?.parse().ok()?;
    let mi: i64 = c.next()?.parse().ok()?;
    let sec: i64 = c.next().unwrap_or("0").split('.').next()?.parse().ok()?;
    let off = if offset.is_empty() || offset == "Z" {
        0
    } else {
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let (oh, om) = offset[1..].split_once(':').unwrap_or((&offset[1..], "0"));
        sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60)
    };
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&da)
        || !(-100_000..=100_000).contains(&y)
        || !(0..24).contains(&h)
        || !(0..60).contains(&mi)
        || !(0..=60).contains(&sec)
        || off.abs() > 24 * 3600
    {
        return None;
    }
    let days = crate::fs::util::days_from_civil(y, mo, da);
    Some(days * 86_400 + h * 3600 + mi * 60 + sec - off)
}

/// Content of a Python `bytes` representation (`brief \\xc3\\xa4.txt`) as UTF-8 text.
fn py_bytes_repr(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1] == b'x'
            && let (Some(h), Some(l)) = (hex_val(b[i + 2]), hex_val(b[i + 3]))
        {
            out.push((h << 4) | l);
            i += 4;
            continue;
        }
        if b[i] == b'\\' && i + 1 < b.len() && matches!(b[i + 1], b'\\' | b'\'') {
            out.push(b[i + 1]);
            i += 2;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn prop_ns<'a>(t: &'a Triples, s: &str, full: &str) -> Option<&'a str> {
    t.get(s)?
        .iter()
        .find(|(k, _)| &**k == full)
        .map(|(_, v)| v.as_str())
}

/// Does the Turtle contain a logical image (files instead of a disk image)?
fn is_logical(t: &Triples) -> bool {
    (!subjects_of_type(t, "FileImage").is_empty() || !subjects_of_type(t, "Folder").is_empty())
        && subjects_of_type(t, "DiskImage").is_empty()
        && subjects_of_type(t, "Map").is_empty()
}

enum LTarget {
    Member(Member),
    Stream(usize),
}

/// Logical AFF4 image (AFF4-L) as a file source.
pub struct Aff4LogicalSource {
    vol: Volume,
    entries: Vec<Entry>,
    /// Empty folders ([`ImageSource::empty_folders`]).
    folders: Vec<Entry>,
    targets: Vec<LTarget>,
    /// Per-file hashes stored in the container (`aff4:hash` of the FileImage), aligned with
    /// `entries`; empty when the file has none.
    hashes: Vec<StoredHashes>,
    streams: Vec<Stream>,
    path: PathBuf,
    /// Files of the image that are not listed (no name, invalid path, no data, duplicate path).
    warnings: Vec<String>,
    /// Path of the entry → path in the container, where a real `[deleted]` is written differently
    /// here ([`crate::versions::real_name`]).
    renamed: std::collections::HashMap<String, String>,
}

/// Reader on an ImageStream of a file.
struct StreamReader<'a> {
    s: &'a Stream,
    vol: &'a Volume,
    pos: u64,
}

impl Read for StreamReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.s.size {
            return Ok(0);
        }
        // Logical file: an unreadable chunk is a read error of this file.
        let n = self.s.read_at(self.vol, self.pos, buf, None)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for StreamReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.s.size as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start",
            ));
        }
        self.pos = u64::try_from(new).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

impl Aff4LogicalSource {
    pub fn open(path: &Path) -> Result<Aff4LogicalSource> {
        let vol = Volume::open(path)?;
        let t = load_turtle(&vol, MAX_TURTLE_LOGICAL)?;
        Aff4LogicalSource::from_turtle(vol, &t, path)
    }

    fn from_turtle(vol: Volume, t: &Triples, path: &Path) -> Result<Aff4LogicalSource> {
        let mut streams = Vec::new();
        let mut items: Vec<(Entry, (LTarget, StoredHashes))> = Vec::new();
        let vols = subjects_of_type(t, "ZipVolume");
        // Files that cannot be listed: (count, first subject).
        let mut unsafes = crate::container::archive::UnsafeEntries::default();
        let mut renamed = std::collections::HashMap::new();
        let mut skipped: (usize, Option<String>) = (0, None);
        let mut skip = |s: &str| {
            skipped.0 += 1;
            skipped.1.get_or_insert_with(|| s.to_string());
        };
        for s in subjects_of_type(t, "FileImage") {
            let Some(name) = prop(t, &s, "originalFileName") else {
                skip(&s);
                continue;
            };
            // pyaff4 under Python 3 writes `b'path'` with `\xNN` for non-ASCII bytes.
            let name = match name.strip_prefix("b'").and_then(|n| n.strip_suffix('\'')) {
                Some(inner) => py_bytes_repr(inner),
                None => name.to_string(),
            };
            // `C:\\x`, `/x`, `./x` → `C:/x`, `x`; a name with `..` is kept under `[unsafe]/`
            // (ADR 0065 addendum 2026-11-27).
            let slashed = name.replace('\\', "/");
            let norm = match crate::normalize_path(&slashed) {
                Some(n) => n,
                None if crate::container::archive::climbs(&slashed) => {
                    unsafes.climbing += 1;
                    unsafes.kept(&name, None);
                    crate::unsafe_path(&slashed)
                }
                None => {
                    skip(&s);
                    continue;
                }
            };
            let target = if has_type(t, &s, "ImageStream") || prop(t, &s, "chunkSize").is_some() {
                streams.push(Stream::new(t, &s)?);
                Some(LTarget::Stream(streams.len() - 1))
            } else if let Some(ds) = prop(t, &s, "dataStream")
                && (has_type(t, ds, "ImageStream") || prop(t, ds, "chunkSize").is_some())
            {
                streams.push(Stream::new(t, ds)?);
                Some(LTarget::Stream(streams.len() - 1))
            } else {
                let stored = prop(t, &s, "stored").map(str::to_string);
                let mut keys: Vec<String> = Vec::new();
                for v in stored.iter().chain(vols.iter()).chain(vol.urn.iter()) {
                    if let Some(rest) = s.strip_prefix(&format!("{v}/")) {
                        keys.push(percent_decode(rest));
                    }
                }
                keys.push(percent_decode(&s));
                if let Some(short) = s.strip_prefix("aff4://") {
                    keys.push(percent_decode(short));
                }
                keys.iter()
                    .find_map(|k| vol.members.get(k).copied())
                    .map(LTarget::Member)
            };
            let Some(target) = target else {
                skip(&s);
                continue;
            };
            let size = match &target {
                LTarget::Member(m) => m.size,
                LTarget::Stream(i) => streams[*i].size,
            };
            // FLOW's own `[deleted]/<state>/` has the state as a property; any other `[deleted]` is
            // a real name (ADR 0064 addendum 2026-12-26).
            let deleted = prop_ns(t, &s, &format!("{FLOWN6}deleted")).map(str::to_string);
            let escaped = prop_ns(t, &s, &format!("{FLOWN6}nameEscaped")).is_some();
            let norm = match crate::container::archive::stored_real_path(
                &norm,
                deleted.as_deref(),
                escaped,
            ) {
                Some(new) => {
                    renamed.insert(new.clone(), norm);
                    new
                }
                None => norm,
            };
            let mut e = Entry::new(norm, size);
            let time = |p: &str| prop(t, &s, p).and_then(xsd_datetime);
            e.mtime = time("lastWritten");
            e.atime = time("lastAccessed");
            e.ctime = time("recordChanged");
            e.btime = time("birthTime");
            e.deleted = deleted;
            // Alternate data stream: the path ends in `:<name>`.
            e.stream = prop_ns(t, &s, &format!("{FLOWN6}stream"))
                .filter(|n| e.path.ends_with(&format!(":{n}")))
                .map(str::to_string);
            e.attributes =
                prop_ns(t, &s, &format!("{FLOWN6}attributes")).and_then(|v| v.trim().parse().ok());
            // Provenance written by FLOW's logical acquisition: inode / MFT record number and
            // recorded size in the source file system.
            e.inode = prop_ns(t, &s, &format!("{FLOWN6}inode"))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
            e.recorded_size = prop_ns(t, &s, &format!("{FLOWN6}recordedSize"))
                .and_then(|v| v.trim().parse().ok());
            let mut hashes = StoredHashes::default();
            linear_hashes(t, &s, &mut hashes);
            items.push((e, (target, hashes)));
        }
        let folders = empty_folders(t, &items, &mut skip);
        if items.is_empty() && folders.is_empty() {
            return Err(corrupt("logical AFF4 image without readable files"));
        }
        let mut warnings: Vec<String> = vol
            .warnings
            .iter()
            .map(|w| format!("AFF4-L: {w}"))
            .collect();
        if skipped.0 > 0 {
            warnings.push(format!(
                "AFF4-L: {} file(s) without usable name or data not listed; first: {}",
                skipped.0,
                skipped.1.unwrap_or_default()
            ));
        }
        if let Some(w) = unsafes.note("AFF4-L") {
            warnings.push(w);
        }
        warnings.extend(crate::container::archive::empty_folders_note(
            &folders, "AFF4-L",
        ));
        if let Some(w) = crate::container::archive::keep_duplicates(&mut items, "AFF4-L", false) {
            warnings.push(w);
        }
        let (entries, rest): (Vec<Entry>, Vec<(LTarget, StoredHashes)>) = items.into_iter().unzip();
        let (targets, hashes) = rest.into_iter().unzip();
        Ok(Aff4LogicalSource {
            vol,
            entries,
            folders,
            targets,
            hashes,
            streams,
            path: path.to_path_buf(),
            warnings,
            renamed,
        })
    }
}

impl Aff4LogicalSource {
    /// Entries whose path differs from the one the container and its hash list hold: containers
    /// from before 2026-12-26 (and of other tools) with a real `[deleted]` in the path.
    pub fn renamed(&self) -> &std::collections::HashMap<String, String> {
        &self.renamed
    }

    /// Hashes stored in the container per file (`aff4:hash`: MD5, SHA-1, SHA-256 as present),
    /// by path; files without a stored hash are left out. `image verify` compares the files
    /// with these when no external hash list is at hand.
    pub fn file_hashes(&self) -> std::collections::HashMap<String, StoredHashes> {
        self.entries
            .iter()
            .zip(&self.hashes)
            .filter(|(_, h)| !h.is_empty())
            .map(|(e, h)| (e.path.clone(), h.clone()))
            .collect()
    }
}

/// The `aff4:Folder` objects with nothing below them (other tools list every folder); one without
/// a usable name goes to `skip`.
fn empty_folders<T>(t: &Triples, items: &[(Entry, T)], skip: &mut dyn FnMut(&str)) -> Vec<Entry> {
    let mut out = Vec::new();
    for s in subjects_of_type(t, "Folder") {
        let name = prop(t, &s, "originalFileName").map(|n| {
            match n.strip_prefix("b'").and_then(|n| n.strip_suffix('\'')) {
                Some(inner) => py_bytes_repr(inner),
                None => n.to_string(),
            }
        });
        let Some(path) = name.and_then(|n| crate::normalize_path(&n)) else {
            skip(&s);
            continue;
        };
        let escaped = prop_ns(t, &s, &format!("{FLOWN6}nameEscaped")).is_some();
        let path =
            crate::container::archive::stored_real_path(&path, None, escaped).unwrap_or(path);
        let mut e = Entry::new(path, 0);
        let time = |p: &str| prop(t, &s, p).and_then(xsd_datetime);
        e.mtime = time("lastWritten");
        e.atime = time("lastAccessed");
        e.ctime = time("recordChanged");
        e.btime = time("birthTime");
        e.attributes =
            prop_ns(t, &s, &format!("{FLOWN6}attributes")).and_then(|v| v.trim().parse().ok());
        out.push(e);
    }
    // Every parent of a file or folder has something in it.
    let mut parents = std::collections::HashSet::new();
    for p in items
        .iter()
        .map(|(e, _)| &e.path)
        .chain(out.iter().map(|e| &e.path))
    {
        let mut p = p.as_str();
        while let Some((parent, _)) = p.rsplit_once('/') {
            if !parents.insert(parent.to_string()) {
                break;
            }
            p = parent;
        }
    }
    out.retain(|e| !parents.contains(&e.path));
    crate::finalize_entries(out)
}

impl ImageSource for Aff4LogicalSource {
    fn kind(&self) -> String {
        "aff4-l".into()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn empty_folders(&self) -> &[Entry] {
        &self.folders
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let i = self
            .entries
            .binary_search_by(|e| e.path.as_str().cmp(path))
            .map_err(|_| ImageError::NoSuchFile(path.to_string()))?;
        match &self.targets[i] {
            LTarget::Member(m) => {
                if let Some(off) = m.stored_at {
                    return Ok(Box::new(FileRange::new(
                        File::open(&self.path)?,
                        off,
                        m.size,
                    )));
                }
                let data = self.vol.whole(*m)?;
                Ok(Box::new(io::Cursor::new(SharedBytes(data))))
            }
            LTarget::Stream(s) => Ok(Box::new(StreamReader {
                s: &self.streams[*s],
                vol: &self.vol,
                pos: 0,
            })),
        }
    }

    fn image_hash(&self) -> Result<String> {
        crate::container::util::hash_files(std::slice::from_ref(&self.path))
    }
}

/// Read and parse `information.turtle`.
fn load_turtle(vol: &Volume, limit: u64) -> Result<Triples> {
    let turtle = vol
        .members
        .get("information.turtle")
        .copied()
        .ok_or_else(|| corrupt("information.turtle missing"))?;
    if turtle.size > limit {
        return Err(ImageError::Unsupported(format!(
            "AFF4 with information.turtle of {} bytes",
            turtle.size
        )));
    }
    let ttl = vol.whole_unbounded(turtle)?;
    Ok(parse_turtle(&String::from_utf8_lossy(&ttl)))
}

/// Opens the AFF4 volume as a logical image if it is one (AFF4-L); otherwise `None`
/// (disk image or not readable – then [`Aff4Device`] opens it).
pub fn open_if_logical(path: &Path) -> Result<Option<Aff4LogicalSource>> {
    let Ok(vol) = Volume::open(path) else {
        return Ok(None);
    };
    let Ok(t) = load_turtle(&vol, MAX_TURTLE_LOGICAL) else {
        return Ok(None);
    };
    if !is_logical(&t) {
        return Ok(None);
    }
    Aff4LogicalSource::from_turtle(vol, &t, path).map(Some)
}

/// An AFF4 volume opened by [`open_any`]: a logical image (files) or a disk image (blocks).
pub enum Aff4Image {
    Logical(Box<Aff4LogicalSource>),
    Disk(Box<Aff4Device>),
}

/// Opens an AFF4 volume as a logical image (AFF4-L) or as a disk image, reading the zip directory
/// and `information.turtle` only once.
pub fn open_any(path: &Path) -> Result<Aff4Image> {
    open_volume(Volume::open(path)?, path)
}

/// Like [`open_any`], but `Ok(None)` if the file is not a readable zip with
/// `information.turtle` – one pass over the central directory instead of
/// [`is_aff4_zip`] followed by [`open_any`].
pub fn open_if_aff4(path: &Path) -> Result<Option<Aff4Image>> {
    let Ok(vol) = Volume::open(path) else {
        return Ok(None);
    };
    if !vol.members.contains_key("information.turtle") {
        return Ok(None);
    }
    open_volume(vol, path).map(Some)
}

fn open_volume(vol: Volume, path: &Path) -> Result<Aff4Image> {
    let t = load_turtle(&vol, MAX_TURTLE_LOGICAL)?;
    if is_logical(&t) {
        return Aff4LogicalSource::from_turtle(vol, &t, path)
            .map(|l| Aff4Image::Logical(Box::new(l)));
    }
    Aff4Device::from_turtle(vol, &t, path).map(|d| Aff4Image::Disk(Box::new(d)))
}

/// Checks whether a zip is an AFF4 volume (contains `information.turtle`).
pub fn is_aff4_zip(path: &Path) -> bool {
    // Buffered: the central directory of a large zip (hundreds of thousands of entries) took
    // minutes unbuffered on network and USB drives.
    let Ok(f) = File::open(path) else {
        return false;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    let Ok(ar) = zip::ZipArchive::new(FileRange::new(f, 0, len)) else {
        return false;
    };
    ar.index_for_name("information.turtle").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Repeated String Streams (AFF4 Standard 4.4): the string restarts at each 1 MiB tile.
    #[test]
    fn repeated_string_streams() {
        let mut b = [0u8; 16];
        fill_repeated(&mut b, b"UNREADABLEDATA", 0);
        assert_eq!(&b, b"UNREADABLEDATAUN");
        // 1 MiB = 74 898 × 14 + 4: the tile ends in `UNRE`, the next one starts again.
        let mut b = [0u8; 8];
        fill_repeated(&mut b, b"UNREADABLEDATA", REPEAT_TILE - 4);
        assert_eq!(&b, b"UNREUNRE");
        fill_repeated(&mut b, b"UNKNOWN", REPEAT_TILE - 4);
        assert_eq!(&b, b"UNKNUNKN");
    }

    /// `aff4:UnreadableData` reads as the standard pattern, except in volumes written by FLOW
    /// before the fix (stored hash over zeros).
    #[test]
    fn unreadable_data_target() {
        let t: Triples = HashMap::new();
        let mut st = Vec::new();
        let u = format!("{AFF4}UnreadableData");
        assert!(matches!(
            target_of(&t, &u, &mut st, false),
            Ok(Target::Repeated(b"UNREADABLEDATA"))
        ));
        assert!(matches!(target_of(&t, &u, &mut st, true), Ok(Target::Zero)));
        assert!(matches!(
            target_of(&t, &format!("{AFF4}UnknownData"), &mut st, false),
            Ok(Target::Repeated(b"UNKNOWN"))
        ));
        let flow = parse_turtle(
            r#"@prefix aff4: <http://aff4.org/Schema#> .
<aff4://v> a aff4:ZipVolume ; aff4:tool "FLOW 0.9.0" ."#,
        );
        assert!(written_by_old_flow(&flow));
        let other = parse_turtle(
            r#"@prefix aff4: <http://aff4.org/Schema#> .
<aff4://v> a aff4:ZipVolume ; aff4:tool "pyaff4 0.31" ."#,
        );
        assert!(!written_by_old_flow(&other));
    }

    /// String escapes (Turtle ECHAR/UCHAR) are decoded: a file named with a newline keeps it.
    #[test]
    fn turtle_string_escapes() {
        let t = parse_turtle(
            r#"@prefix aff4: <http://aff4.org/Schema#> .
<aff4://f> aff4:originalFileName "nl\nx\t\"q\"\\\u00e4\U0001F600\z.txt" ."#,
        );
        let name = prop(&t, "aff4://f", "originalFileName");
        assert_eq!(name, Some("nl\nx\t\"q\"\\ä😀z.txt"));
    }

    #[test]
    fn turtle_basics() {
        let t = parse_turtle(
            r#"@prefix aff4: <http://aff4.org/Schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
# Kommentar
<aff4://a> a aff4:ImageStream, aff4:Other ;
   aff4:size "123"^^xsd:long ;
   aff4:hash [ a aff4:SHA1 ; aff4:v "x" ] ;
   aff4:compressionMethod <https://code.google.com/p/snappy/> .
<aff4://b> aff4:size "5"^^<http://www.w3.org/2001/XMLSchema#long> ."#,
        );
        assert!(has_type(&t, "aff4://a", "ImageStream"));
        assert_eq!(prop(&t, "aff4://a", "size"), Some("123"));
        assert_eq!(
            prop(&t, "aff4://a", "compressionMethod"),
            Some("https://code.google.com/p/snappy/")
        );
        assert_eq!(prop(&t, "aff4://b", "size"), Some("5"));
    }

    /// `aff4:hash` of the image (and its map) is taken; hashes of the ImageStream behind the map,
    /// block map hashes and malformed values are not.
    #[test]
    fn stored_hashes_of_the_logical_image() {
        let md5 = "0123456789abcdef0123456789abcdef";
        let sha1 = "00112233445566778899aabbccddeeff00112233";
        let sha256 = "ab".repeat(32);
        let t = parse_turtle(&format!(
            r#"@prefix aff4: <http://aff4.org/Schema#> .
<aff4://img> a aff4:DiskImage, aff4:Image ;
   aff4:dataStream <aff4://map> ;
   aff4:hash "{}"^^aff4:MD5, "nothex"^^aff4:SHA1 .
<aff4://map> a aff4:Map ;
   aff4:hash "{sha1}"^^<http://aff4.org/Schema#SHA1>,
      "{sha256}"^^aff4:blockMapHashSHA512 ;
   aff4:size "10" .
<aff4://stream> a aff4:ImageStream ;
   aff4:hash "{sha256}"^^aff4:SHA256 .
"#,
            md5.to_uppercase()
        ));
        let images = vec!["aff4://img".to_string()];
        let h = image_hashes(&t, &images, "aff4://map");
        assert_eq!(h.md5.as_deref(), Some(md5));
        assert_eq!(h.sha1.as_deref(), Some(sha1));
        assert_eq!(h.sha256, None);
        assert_eq!(prop(&t, "aff4://map", "size"), Some("10"));
        // An ImageStream read directly is the full image.
        let h = image_hashes(&t, &[], "aff4://stream");
        assert_eq!(h.sha256.as_deref(), Some(sha256.as_str()));
        assert!(image_hashes(&t, &[], "aff4://none").is_empty());
    }

    /// The tokenizer works on bytes: multibyte characters in IRIs, names and literals survive.
    #[test]
    fn turtle_non_ascii() {
        let t = parse_turtle(
            "@prefix aff4: <http://aff4.org/Schema#> .\n\
             <aff4://vol/Brief%20ä> aff4:originalFileName \"Brief ä – \\\"x\\\".txt\" ;\n\
             aff4:size 12 ; aff4:note aff4:Grüße .",
        );
        let s = "aff4://vol/Brief%20ä";
        assert_eq!(prop(&t, s, "originalFileName"), Some("Brief ä – \"x\".txt"));
        assert_eq!(prop(&t, s, "size"), Some("12"));
        assert_eq!(prop(&t, s, "note"), Some("http://aff4.org/Schema#Grüße"));
    }

    #[test]
    fn turtle_garbage() {
        for s in [
            "",
            "<",
            "\"",
            "@prefix",
            "<a> <b>",
            "[[[",
            "<a> a ; ; , .",
            "\"\"\"x",
        ] {
            let _ = parse_turtle(s);
        }
    }

    #[test]
    fn decode_names() {
        assert_eq!(
            percent_decode("aff4%3A%2F%2Fx/00000000"),
            "aff4://x/00000000"
        );
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        // A multibyte character directly after '%' must not panic.
        assert_eq!(percent_decode("%ä"), "%ä");
        assert_eq!(percent_decode("a%€b"), "a%€b");
        assert_eq!(percent_decode("%4ä"), "%4ä");
    }

    #[test]
    fn index_format_detection() {
        // 3 chunks: 36 bytes is the 12-byte format, 12 bytes is legacy (not 1×12).
        assert_eq!(detect_index_format(36, 3), Some(IndexFormat::Wide));
        assert_eq!(detect_index_format(12, 3), Some(IndexFormat::Legacy));
        assert_eq!(detect_index_format(24, 0), Some(IndexFormat::Wide));
        assert_eq!(detect_index_format(8, 0), Some(IndexFormat::Legacy));
        assert_eq!(detect_index_format(7, 2), None);
    }

    #[test]
    fn index_entry_bounds() {
        let mut wide = Vec::new();
        wide.extend_from_slice(&100u64.to_le_bytes());
        wide.extend_from_slice(&50u32.to_le_bytes());
        assert_eq!(
            index_entry(&wide, IndexFormat::Wide, 0, 0).expect("ok"),
            (100, 50)
        );
        assert!(index_entry(&wide, IndexFormat::Wide, 1, 0).is_err());
        let legacy: Vec<u8> = [0u32, 10, 30]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(
            index_entry(&legacy, IndexFormat::Legacy, 1, 99).expect("ok"),
            (10, 20)
        );
        assert_eq!(
            index_entry(&legacy, IndexFormat::Legacy, 2, 99).expect("ok"),
            (30, 69)
        );
        assert!(index_entry(&legacy, IndexFormat::Legacy, 3, 99).is_err());
        assert!(index_entry(&legacy, IndexFormat::Legacy, 2, 5).is_err());
    }

    #[test]
    fn read_range_short_member_errors() {
        use std::io::Write;
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("t.zip");
        {
            let mut w = zip::ZipWriter::new(File::create(&path).expect("ok"));
            let opt = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("m", opt).expect("ok");
            w.write_all(b"0123456789").expect("ok");
            w.finish().expect("ok");
        }
        let vol = Volume::open(&path).expect("ok");
        let mut m = *vol.members.get("m").expect("ok");
        assert_eq!(m.stored_at, None);
        assert_eq!(vol.read_range(m, 2, 3).expect("ok"), b"234");
        // Falsified (too large) size: error instead of panic.
        m.size = 100;
        m.index = 0;
        let vol = Volume::open(&path).expect("ok");
        assert!(vol.read_range(m, 50, 10).is_err());
    }

    /// A compressed member whose CRC-32 does not match its data is an error, not silently
    /// accepted.
    #[test]
    fn member_crc_mismatch_is_an_error() {
        use std::io::Write;
        let dir = tempfile::tempdir().expect("ok");
        let path = dir.path().join("t.zip");
        {
            let mut w = zip::ZipWriter::new(File::create(&path).expect("ok"));
            let opt = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("m", opt).expect("ok");
            w.write_all(b"0123456789").expect("ok");
            w.finish().expect("ok");
        }
        let vol = Volume::open(&path).expect("ok");
        let m = *vol.members.get("m").expect("ok");
        assert_eq!(vol.whole(m).expect("intact").as_slice(), b"0123456789");
        // Falsify the CRC in the local header and the central directory.
        let crc = crc32fast::hash(b"0123456789").to_le_bytes();
        let mut z = std::fs::read(&path).expect("ok");
        let mut n = 0;
        for i in 0..z.len() - 4 {
            if z[i..i + 4] == crc {
                z[i] ^= 0xff;
                n += 1;
            }
        }
        assert_eq!(n, 2);
        std::fs::write(&path, &z).expect("ok");
        let vol = Volume::open(&path).expect("ok");
        let m = *vol.members.get("m").expect("ok");
        assert!(vol.whole(m).is_err());
        assert!(vol.whole_unbounded(m).is_err());
    }
}
