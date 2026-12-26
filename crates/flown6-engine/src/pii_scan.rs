//! PII scan of files (`flowN6 validate`, share, pull request): what a file contains, not only the
//! bytes it consists of. Containers (gzip, ZIP, OLE, prefetch), databases (SQLite with its WAL,
//! LevelDB), trees (plist, JSON, SEGB, protobuf), UTF-16 strings, EXIF positions and compressed
//! PDF streams are read structurally, at any nesting up to [`MAX_DEPTH`]; the rest is scanned as
//! bytes. Structural reading also avoids false alarms: neighbouring values do not run together.
//!
//! What cannot be read (encrypted, damaged, too large) is named in [`PiiScan::unread`], never
//! passed over silently.

use crate::proto::{Proto, printable};
use crate::value::Value;
use flown6_catalog::pii::{PiiHit, coordinate_leaks, scan_bytes, scan_text};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

/// Nesting of containers (a plist in a database in a gzip …).
const MAX_DEPTH: u8 = 6;

/// Largest content unpacked from one container; more stays unread and is named.
const MAX_UNPACKED: u64 = 64 << 20;

/// Shortest UTF-16 string scanned.
const MIN_UTF16_CHARS: usize = 4;

/// Result of a scan.
#[derive(Debug, Default)]
pub struct PiiScan {
    pub hits: Vec<PiiHit>,
    /// Parts that could not be read: place and reason.
    pub unread: Vec<Unread>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct Unread {
    pub location: String,
    pub reason: String,
}

impl PiiScan {
    fn unread(&mut self, location: &str, reason: impl Into<String>) {
        self.unread.push(Unread {
            location: location.to_string(),
            reason: reason.into(),
        });
    }

    fn text(&mut self, s: &str, location: &str) {
        self.hits.extend(scan_text(s, location));
    }

    /// A named pair. A name with the unit (`latitude_e7`) settles how the number is read; else
    /// [`coordinate_leaks`] has to guess from the size.
    fn gps(&mut self, name: &str, lat: f64, lon: f64, location: &str) {
        let n = name.to_ascii_lowercase();
        let unit = match () {
            () if n.contains("e7") => 1e7,
            () if n.contains("e6") => 1e6,
            () => 1.0,
        };
        let (lat, lon) = (lat / unit, lon / unit);
        if coordinate_leaks(lat, lon) {
            self.hits.push(PiiHit {
                kind: "gps",
                value: format!("{lat}, {lon}"),
                location: location.to_string(),
            });
        }
    }

    /// The same value at the same place counts once (raw bytes and structure both show it).
    fn finish(mut self) -> PiiScan {
        let mut seen = BTreeSet::new();
        self.hits
            .retain(|h| seen.insert((h.kind, h.value.clone(), h.location.clone())));
        self.unread.sort();
        self.unread.dedup();
        self
    }
}

/// A file that could not be scanned is not clean: it counts like a finding.
pub(crate) fn unreadable(e: &std::io::Error, location: &str) -> PiiHit {
    PiiHit {
        kind: "unreadable",
        value: format!("file not scanned: {e}"),
        location: location.to_string(),
    }
}

/// Findings of [`scan_file`].
pub fn pii_scan_file(path: &Path, location: &str) -> Vec<PiiHit> {
    scan_file(path, location).hits
}

/// PII scan of a file by its content. A file that cannot be read is a finding of kind
/// `unreadable`.
pub fn scan_file(path: &Path, location: &str) -> PiiScan {
    let mut out = PiiScan::default();
    let encoded = path
        .to_str()
        .is_some_and(|p| p.ends_with(flown6_catalog::fixture::ENCODED_SUFFIX));
    // An encoded fixture is checked by its content, never by its encoded form.
    let read = if encoded {
        flown6_catalog::fixture::read_encoded(path)
    } else {
        std::fs::read(path)
    };
    let data = match read {
        Ok(d) => d,
        Err(e) => {
            out.hits.push(unreadable(&e, location));
            return out;
        }
    };
    if is_sqlite(&data) {
        // The database together with its WAL: committed rows can be in there only.
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        sqlite(&data, std::fs::read(wal).ok(), location, 0, &mut out);
        return out.finish();
    }
    content(&data, location, 0, &mut out);
    // A LevelDB is a folder; its tables are compressed. Read once, via CURRENT.
    if path.file_name().is_some_and(|n| n == "CURRENT") && data.starts_with(b"MANIFEST-") {
        leveldb(path, location, &mut out);
    }
    out.finish()
}

/// PII scan of content that is not a file of its own (a file inside of a disk image).
pub fn scan_data(data: &[u8], location: &str) -> PiiScan {
    let mut out = PiiScan::default();
    content(data, location, 0, &mut out);
    out.finish()
}

/// Scans the values a description read from its fixture: formats only the extractors know (PST,
/// event logs, registry, encrypted databases, …) are covered this way.
pub(crate) fn scan_json(v: &serde_json::Value, location: &str) -> Vec<PiiHit> {
    let mut out = PiiScan::default();
    value(&crate::value::Value::from_json(v), location, 0, &mut out);
    out.finish().hits
}

fn is_sqlite(d: &[u8]) -> bool {
    d.starts_with(b"SQLite format 3\0")
}

/// Unpacked content up to [`MAX_UNPACKED`]. `Err` names the reason; what was read until then is
/// returned as well.
fn unpack(r: impl Read) -> (Vec<u8>, Option<String>) {
    let mut v = Vec::new();
    let why = match r.take(MAX_UNPACKED + 1).read_to_end(&mut v) {
        Ok(_) if v.len() as u64 > MAX_UNPACKED => Some("too large when unpacked".to_string()),
        Ok(_) => None,
        Err(e) => Some(format!("not unpacked completely: {e}")),
    };
    (v, why)
}

/// Any content, by its signature.
fn content(d: &[u8], location: &str, depth: u8, out: &mut PiiScan) {
    if depth > MAX_DEPTH {
        out.unread(location, "nested too deeply");
        return;
    }
    let depth = depth + 1;
    if is_sqlite(d) {
        return sqlite(d, None, location, depth, out);
    }
    if d.starts_with(b"\x1f\x8b") {
        let (data, why) = unpack(flate2::read::MultiGzDecoder::new(d));
        if let Some(why) = why {
            out.unread(location, format!("gzip: {why}"));
        }
        return content(&data, &format!("{location}!gzip"), depth, out);
    }
    if d.starts_with(b"PK\x03\x04") {
        return zip(d, location, depth, out);
    }
    if d.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1")
        && let Ok(streams) = crate::lnk::cfb_streams(d)
    {
        for s in streams {
            out.text(&s.name, location);
            content(&s.data, &format!("{location}!{}", s.name), depth, out);
        }
        return;
    }
    // An encrypted volume is noise in which any pattern occurs by chance.
    if d.starts_with(b"LUKS\xba\xbe") {
        return out.unread(location, "encrypted volume (LUKS)");
    }
    if d.starts_with(b"MAM") {
        return match crate::prefetch::decompress(d) {
            Ok(data) => content(&data, &format!("{location}!unpacked"), depth, out),
            Err(e) => out.unread(location, format!("prefetch: {e}")),
        };
    }
    if d.starts_with(b"ABX\0")
        && let Ok(xml) = crate::abx::to_xml(d)
    {
        return content(&xml, location, depth, out);
    }
    let tree = if d.starts_with(b"bplist") || d.windows(6).take(256).any(|w| w == b"<plist") {
        crate::extract::plist::parse_plist(d).ok()
    } else if crate::extract::segb::version_of(d).is_some() {
        crate::extract::segb::parse_tree(d).ok()
    } else if d.trim_ascii_start().starts_with(b"{") || d.trim_ascii_start().starts_with(b"[") {
        crate::extract::tree::parse_json(d).ok()
    } else if d.trim_ascii_start().starts_with(b"<?xml") {
        crate::extract::xml::parse_xml(d).ok()
    } else {
        None
    };
    if let Some(t) = tree {
        return value(&t, location, depth, out);
    }
    if let Some(s) = utf16_text(d) {
        return out.text(&s, location);
    }
    if d.starts_with(b"%PDF") {
        pdf_streams(d, location, out);
    }
    if let Some(x) = crate::exif::read(d)
        && let (Some(lat), Some(lon)) = (x.latitude, x.longitude)
    {
        out.gps("", lat, lon, &format!("{location}!EXIF"));
    }
    out.hits.extend(scan_bytes(d, location));
    if d.contains(&0) {
        utf16_strings(d, location, out);
    }
}

/// Text file in UTF-16 with a byte order mark.
fn utf16_text(d: &[u8]) -> Option<String> {
    let (le, body) = match d {
        [0xff, 0xfe, b @ ..] => (true, b),
        [0xfe, 0xff, b @ ..] => (false, b),
        _ => return None,
    };
    let units = body.as_chunks::<2>().0.iter().map(|p| match le {
        true => u16::from_le_bytes([p[0], p[1]]),
        false => u16::from_be_bytes([p[0], p[1]]),
    });
    // Binary data can start with the same two bytes.
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
        .filter(|s| !s.chars().any(|c| c.is_control() && !"\n\r\t".contains(c)))
}

/// UTF-16LE strings inside binary data (registry, event logs, ESE, shortcuts, OneNote, …): runs of
/// printable Latin characters at both alignments.
fn utf16_strings(d: &[u8], location: &str, out: &mut PiiScan) {
    let latin = |u: u16| matches!(u, 0x09 | 0x0a | 0x0d | 0x20..=0x7e | 0xa0..=0x24f);
    for start in 0..2usize {
        let mut run = String::new();
        let units = d.get(start..).unwrap_or_default().as_chunks::<2>().0;
        for u in units
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .chain(std::iter::once(0))
        {
            if latin(u)
                && let Some(c) = char::from_u32(u32::from(u))
            {
                run.push(c);
                continue;
            }
            if run.chars().count() >= MIN_UTF16_CHARS {
                out.text(&run, location);
            }
            run.clear();
        }
    }
}

/// Deflated streams of a PDF; the rest of the file is scanned as bytes.
fn pdf_streams(d: &[u8], location: &str, out: &mut PiiScan) {
    let find = |from: usize, what: &[u8]| {
        d.get(from..)
            .and_then(|r| r.windows(what.len()).position(|w| w == what))
            .map(|p| from + p)
    };
    if find(0, b"/Encrypt").is_some() {
        out.unread(location, "encrypted PDF");
        return;
    }
    let mut at = 0;
    while let Some(p) = find(at, b"stream") {
        let mut start = p + 6;
        start += d[start..]
            .iter()
            .take_while(|b| b"\r\n".contains(b))
            .count();
        let end = find(start, b"endstream").unwrap_or(d.len());
        if d.get(start).is_some_and(|b| b & 0x0f == 8) {
            let (data, _) = unpack(flate2::read::ZlibDecoder::new(&d[start..end]));
            out.hits.extend(scan_bytes(&data, location));
        }
        at = end + 9;
    }
}

fn zip(d: &[u8], location: &str, depth: u8, out: &mut PiiScan) {
    let mut z = match zip::ZipArchive::new(std::io::Cursor::new(d)) {
        Ok(z) => z,
        Err(e) => {
            out.unread(location, format!("ZIP: {e}"));
            out.hits.extend(scan_bytes(d, location));
            return;
        }
    };
    for i in 0..z.len() {
        let (name, encrypted) = match z.by_index_raw(i) {
            Ok(f) => (
                String::from_utf8_lossy(f.name_raw()).into_owned(),
                f.encrypted(),
            ),
            Err(e) => {
                out.unread(location, format!("ZIP entry {i}: {e}"));
                continue;
            }
        };
        out.text(&name, location);
        let place = format!("{location}!{name}");
        if encrypted {
            out.unread(&place, "encrypted");
            continue;
        }
        match z.by_index(i) {
            Ok(f) => {
                let (data, why) = unpack(f);
                if let Some(why) = why {
                    out.unread(&place, why);
                }
                content(&data, &place, depth, out);
            }
            Err(e) => out.unread(&place, e.to_string()),
        }
    }
}

fn leveldb(current: &Path, location: &str, out: &mut PiiScan) {
    let entries = current
        .parent()
        .ok_or_else(|| "no folder".to_string())
        .and_then(|dir| flown6_image::open_image(dir).map_err(|e| e.to_string()))
        .and_then(|img| {
            crate::inspect::leveldb_entries(img.as_ref(), "CURRENT", usize::MAX)
                .map_err(|e| e.to_string())
        });
    match entries {
        Ok(entries) => {
            for (k, v) in entries {
                let place = format!("{location}!leveldb");
                content(&k, &place, 0, out);
                content(&v, &place, 0, out);
            }
        }
        Err(e) => out.unread(location, e),
    }
}

fn is_lat(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "lat" || n.contains("latitude") || n.ends_with("_lat") || n.starts_with("lat_")
}

fn is_lon(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "lon"
        || n == "lng"
        || n.contains("longitude")
        || n.ends_with("_lon")
        || n.ends_with("_lng")
        || n.starts_with("lon_")
}

fn value(v: &Value, location: &str, depth: u8, out: &mut PiiScan) {
    match v {
        Value::Text(s) => out.text(s, location),
        Value::Bytes(b) => content(b, location, depth, out),
        Value::Proto(Proto::Len { bytes, fields }) => match (printable(bytes), fields) {
            (Some(s), _) => out.text(s, location),
            (None, Some(f)) => f.values().for_each(|x| value(x, location, depth, out)),
            (None, None) => content(bytes, location, depth, out),
        },
        Value::List(l) => l.iter().for_each(|x| value(x, location, depth, out)),
        Value::Map(m) => {
            // Attributes in XML (`@lat`) are text.
            let num = |k: fn(&str) -> bool| {
                let (name, v) = m.iter().find(|(name, _)| k(name.trim_start_matches('@')))?;
                let v = match v {
                    Value::Float(f) => *f,
                    Value::Int(i) => *i as f64,
                    Value::Text(s) => s.trim().parse().ok()?,
                    _ => return None,
                };
                Some((name, v))
            };
            if let (Some((name, la)), Some((_, lo))) = (num(is_lat), num(is_lon)) {
                out.gps(name, la, lo, location);
            }
            for (k, x) in m {
                // Dictionaries keyed by contact.
                out.text(k, location);
                value(x, location, depth, out);
            }
        }
        _ => {}
    }
}

/// A database, from a copy in a temporary folder: the original stays untouched, its path can be
/// too long for SQLite on Windows, and the WAL is only applied to a writable copy.
fn sqlite(d: &[u8], wal: Option<Vec<u8>>, location: &str, depth: u8, out: &mut PiiScan) {
    let copy = || -> std::io::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a.db"), d)?;
        if let Some(w) = wal.as_ref().filter(|w| !w.is_empty()) {
            std::fs::write(dir.path().join("a.db-wal"), w)?;
        }
        Ok(dir)
    };
    let res = copy().map_err(|e| e.to_string()).and_then(|dir| {
        let conn =
            rusqlite::Connection::open(dir.path().join("a.db")).map_err(|e| e.to_string())?;
        sqlite_rows(&conn, location, depth, out).map_err(|e| e.to_string())
    });
    if let Err(e) = res {
        out.unread(location, format!("SQLite: {e}"));
        out.hits.extend(scan_bytes(d, location));
    }
}

fn sqlite_rows(
    conn: &rusqlite::Connection,
    location: &str,
    depth: u8,
    out: &mut PiiScan,
) -> rusqlite::Result<()> {
    let schema: Vec<(String, String, Option<String>)> = conn
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY name, type")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (ty, t, sql) in schema {
        // Names and the values in triggers, partial indexes and defaults.
        out.text(sql.as_deref().unwrap_or(&t), location);
        if ty != "table" {
            continue;
        }
        let loc = format!("{location}:{t}");
        if let Err(e) = table_rows(conn, &t, &loc, depth, out) {
            // A virtual table of a module missing here: its content is in its shadow tables.
            let module = e.to_string().contains("no such module");
            if !module {
                out.unread(&loc, format!("table: {e}"));
            }
        }
    }
    Ok(())
}

fn table_rows(
    conn: &rusqlite::Connection,
    table: &str,
    loc: &str,
    depth: u8,
    out: &mut PiiScan,
) -> rusqlite::Result<()> {
    let mut st = conn.prepare(&format!(
        "SELECT * FROM {}",
        crate::inspect::quote_ident(table)
    ))?;
    let names: Vec<String> = st.column_names().map(str::to_string).collect();
    let axes = (
        names.iter().position(|n| is_lat(n)),
        names.iter().position(|n| is_lon(n)),
    );
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        for i in 0..names.len() {
            match r.get_ref(i)? {
                rusqlite::types::ValueRef::Text(s) => out.text(&String::from_utf8_lossy(s), loc),
                rusqlite::types::ValueRef::Blob(b) => content(b, loc, depth, out),
                _ => {}
            }
        }
        if let (Some(a), Some(b)) = axes
            && let (Ok(la), Ok(lo)) = (r.get::<_, f64>(a), r.get::<_, f64>(b))
        {
            out.gps(&names[a], la, lo, loc);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const REAL: &str = "someone@quorvin.ch";

    fn scan(name: &str, data: &[u8]) -> PiiScan {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join(name);
        std::fs::write(&p, data).expect("write");
        scan_file(&p, name)
    }

    fn found(r: &PiiScan) -> Vec<(&str, &str)> {
        r.hits
            .iter()
            .map(|h| (h.kind, h.location.as_str()))
            .collect()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(data).expect("gz");
        e.finish().expect("gz")
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn compressed_content_is_read() {
        let r = scan("a.gz", &gzip(REAL.repeat(3).as_bytes()));
        assert_eq!(r.hits[0].location, "a.gz!gzip");
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/document.xml", o).expect("zip");
        z.write_all(format!("<w:t>{REAL}</w:t>").as_bytes())
            .expect("zip");
        let data = z.finish().expect("zip").into_inner();
        assert_eq!(
            found(&scan("a.docx", &data)),
            [("email", "a.docx!word/document.xml")]
        );
        // Damaged: named, not passed over.
        let mut cut = gzip(b"nothing to see here, but quite some of it");
        cut.truncate(20);
        let r = scan("cut.gz", &cut);
        assert!(r.hits.is_empty());
        assert_eq!(r.unread.len(), 1, "{:?}", r.unread);
    }

    #[test]
    fn utf16_is_read_in_text_and_binary_files() {
        let mut bom = vec![0xff, 0xfe];
        bom.extend(utf16(REAL));
        assert_eq!(found(&scan("a.txt", &bom)), [("email", "a.txt")]);
        // At an odd offset inside binary data; short runs are not strings.
        let mut bin = vec![1, 0, 7];
        bin.extend(utf16(REAL));
        bin.extend([0, 0, 1, 2]);
        assert_eq!(found(&scan("a.bin", &bin)), [("email", "a.bin")]);
        let mut test = vec![1, 0, 7];
        test.extend(utf16("user1@example.org"));
        assert!(scan("b.bin", &test).hits.is_empty());
    }

    /// Rows that are only in the WAL, content inside of blobs, and values in the schema count.
    #[test]
    fn databases_are_read_with_wal_blobs_and_schema() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("a.db");
        let c = rusqlite::Connection::open(&p).expect("db");
        c.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE t(a); CREATE TABLE d(b DEFAULT 'eva@quorvin.ch');",
        )
        .expect("setup");
        c.execute("INSERT INTO t VALUES (?1)", [gzip(REAL.as_bytes())])
            .expect("insert");
        // Copied while open: closing would write the WAL back.
        let q = dir.path().join("b.db");
        std::fs::copy(&p, &q).expect("copy");
        std::fs::copy(dir.path().join("a.db-wal"), dir.path().join("b.db-wal")).expect("copy");
        let r = scan_file(&q, "b.db");
        assert_eq!(
            found(&r),
            [("email", "b.db"), ("email", "b.db:t!gzip")],
            "{:?}",
            r.unread
        );
        // Untouched by the scan.
        assert!(!dir.path().join("b.db-shm").exists());
    }

    #[test]
    fn protobuf_segb_and_leveldb_are_read() {
        let mut inner = Vec::new();
        crate::proto::write_field(1, crate::proto::Wire::Len(REAL.as_bytes()), &mut inner);
        crate::proto::write_field(2, crate::proto::Wire::Varint(7), &mut inner);
        let mut out = PiiScan::default();
        value(
            &Value::Proto(crate::proto::decode(&inner)),
            "p",
            0,
            &mut out,
        );
        assert_eq!(found(&out), [("email", "p")]);

        let dir = tempfile::tempdir().expect("tmp");
        let opts = rusty_leveldb::Options {
            create_if_missing: true,
            ..Default::default()
        };
        let mut db = rusty_leveldb::DB::open(dir.path(), opts).expect("db");
        db.put(b"key", REAL.as_bytes()).expect("put");
        db.flush().expect("flush");
        drop(db);
        let r = scan_file(&dir.path().join("CURRENT"), "CURRENT");
        assert_eq!(found(&r), [("email", "CURRENT!leveldb")], "{:?}", r.unread);
    }

    /// Named coordinates count in every tree, and test values stay without a finding.
    #[test]
    fn coordinates_by_name() {
        let hit = scan("a.json", br#"{"p":[{"lat":47.3769,"lon":8.5417}]}"#);
        assert_eq!(found(&hit), [("gps", "a.json")]);
        let test = scan("a.json", br#"{"p":[{"lat":0.3769,"lon":0.5417}]}"#);
        assert!(test.hits.is_empty());
        let gpx =
            |la, lo| format!("<?xml version=\"1.0\"?><gpx><wpt lat=\"{la}\" lon=\"{lo}\"/></gpx>");
        let real = scan("a.gpx", gpx("47.3769", "8.5417").as_bytes());
        assert_eq!(found(&real), [("gps", "a.gpx")]);
        assert!(
            scan("a.gpx", gpx("0.3769", "0.5417").as_bytes())
                .hits
                .is_empty()
        );
        // The unit in the name decides: 0.51 degrees as E7, not 5.1 as E6.
        assert!(
            scan(
                "a.json",
                br#"{"latitude_e7":5123456,"longitude_e7":4123456}"#
            )
            .hits
            .is_empty()
        );
        let real = scan(
            "a.json",
            br#"{"latitude_e7":473769000,"longitude_e7":85417000}"#,
        );
        assert_eq!(found(&real), [("gps", "a.json")]);
    }

    /// Content of an encrypted ZIP entry cannot be read: said, not a finding.
    #[test]
    fn encrypted_entries_are_named_as_unread() {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("secret.txt", o).expect("zip");
        z.write_all(b"nothing").expect("zip");
        let mut data = z.finish().expect("zip").into_inner();
        // Bit 0 of the flags in the local header and in the central directory.
        data[6] |= 1;
        let cd = data
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central directory");
        data[cd + 8] |= 1;
        let r = scan("a.zip", &data);
        assert!(r.hits.is_empty());
        assert_eq!(
            r.unread,
            [Unread {
                location: "a.zip!secret.txt".into(),
                reason: "encrypted".into()
            }]
        );
    }
}
