//! Tables (`kind: table`, ADR 0089): CSV/TSV text and Excel workbooks (`.xlsx`), one row per data
//! row, the columns named by the header row – the usual shape of company exports.
//!
//! - **Format:** `source.layout` forces it (`csv`, `tsv`, `semicolon`, `pipe`, `xlsx`); without
//!   it a ZIP container is a workbook and text gets the delimiter that occurs most often in its
//!   first line (`,` `;` tab `|`, outside quotes).
//! - **Encoding of text:** BOM (UTF-8, UTF-16 LE/BE), else UTF-8 if valid, else Windows-1252 (what
//!   Excel writes for "CSV" on German and other western systems).
//! - **Header:** the first non-empty row; empty names become `col<n>`, repeated ones get `_2`, `_3`.
//!   `rows: no_header` names the columns `col1`, `col2` … and keeps the first row as data.
//! - **Workbook:** the sheet named in `source.table`, else the first. Text cells as text, numbers as
//!   numbers (Excel dates are numbers: `format: ole_date`), booleans as booleans.
//! - Empty cells are null. Location: `row:<n>` (1-based line or sheet row).

use super::{Emit, ExtractCtx, ExtractError, Extractor, MAX_IN_MEMORY, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use quick_xml::events::Event;
use std::collections::HashMap;
use std::io::Read;

pub struct TableExtractor;

impl Extractor for TableExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "table", ctx.entry.size.min(MAX_IN_MEMORY))?;
        let no_header = spec.rows.as_deref() == Some("no_header");
        let layout = spec.layout.as_deref();
        let rows =
            if layout == Some("xlsx") || (layout.is_none() && data.starts_with(b"PK\x03\x04")) {
                xlsx_rows(&data, spec.table.as_deref())?
            } else {
                let text = decode(&data);
                let delim = match layout {
                    Some("tsv") => b'\t',
                    Some("semicolon") => b';',
                    Some("pipe") => b'|',
                    Some("csv") => b',',
                    _ => sniff_delimiter(&text),
                };
                csv_rows(&text, delim)?
            };
        emit_rows(rows, no_header, emit)
    }
}

/// Text of a table file: BOM, then UTF-8, else Windows-1252.
pub fn decode(data: &[u8]) -> String {
    if let Some(rest) = data.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if data.starts_with(b"\xFF\xFE") || data.starts_with(b"\xFE\xFF") {
        let le = data.starts_with(b"\xFF\xFE");
        let units: Vec<u16> = data[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if le {
                    u16::from_le_bytes(*c)
                } else {
                    u16::from_be_bytes(*c)
                }
            })
            .collect();
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(data) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(data).0.into_owned(),
    }
}

/// The delimiter that occurs most often in the first non-empty line, outside quotes.
fn sniff_delimiter(text: &str) -> u8 {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut counts = [0usize; 4];
    let cands = *b",;\t|";
    let mut quoted = false;
    for b in line.bytes() {
        if b == b'"' {
            quoted = !quoted;
        } else if !quoted && let Some(i) = cands.iter().position(|c| *c == b) {
            counts[i] += 1;
        }
    }
    let (best, n) = counts
        .iter()
        .enumerate()
        .max_by_key(|(i, n)| (**n, usize::MAX - i))
        .map_or((0, 0), |(i, n)| (i, *n));
    if n == 0 { b',' } else { cands[best] }
}

/// A row: its 1-based number and the cells.
type Rows = Vec<(usize, Vec<Value>)>;

fn csv_rows(text: &str, delim: u8) -> Result<Rows, ExtractError> {
    let mut r = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut out = Vec::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| ExtractError::format("table", e.to_string()))?;
        let line = rec.position().map_or(out.len() + 1, |p| p.line() as usize);
        let cells: Vec<Value> = rec
            .iter()
            .map(|c| {
                if c.is_empty() {
                    Value::Null
                } else {
                    Value::Text(c.to_string())
                }
            })
            .collect();
        if cells.iter().all(Value::is_null) {
            continue;
        }
        out.push((line, cells));
    }
    Ok(out)
}

fn emit_rows(rows: Rows, no_header: bool, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    let mut iter = rows.into_iter();
    let width = |cells: &[Value]| cells.len();
    let names: Vec<String> = if no_header {
        Vec::new()
    } else {
        let Some((_, header)) = iter.next() else {
            return Ok(());
        };
        let mut seen: HashMap<String, usize> = HashMap::new();
        header
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let base = match v {
                    Value::Text(t) if !t.trim().is_empty() => t.trim().to_string(),
                    Value::Int(n) => n.to_string(),
                    Value::Float(f) => f.to_string(),
                    _ => format!("col{}", i + 1),
                };
                let n = seen.entry(base.clone()).or_insert(0);
                *n += 1;
                if *n == 1 { base } else { format!("{base}_{n}") }
            })
            .collect()
    };
    for (index, (line, cells)) in iter.enumerate() {
        let mut m = IndexMap::new();
        let n = width(&cells).max(names.len());
        for i in 0..n {
            let name = names
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("col{}", i + 1));
            m.insert(name, cells.get(i).cloned().unwrap_or(Value::Null));
        }
        emit(Row {
            source_ref: format!("row:{line}"),
            node: Value::Map(m),
            key: None,
            index: Some(index),
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// XLSX (Office Open XML spreadsheet): workbook.xml + rels for the sheet, sharedStrings.xml,
// the sheet's rows and cells.

const MAX_PART: u64 = 256 << 20;

fn part(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Option<Vec<u8>> {
    let f = zip.by_name(name).ok()?;
    let mut v = Vec::new();
    f.take(MAX_PART).read_to_end(&mut v).ok()?;
    Some(v)
}

fn xerr(e: impl std::fmt::Display) -> ExtractError {
    ExtractError::format("table", format!("xlsx: {e}"))
}

fn attr(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        let k = a.key.as_ref().to_string();
        let local = k.rsplit(':').next().unwrap_or(&k).to_string();
        (k == key || local == key).then(|| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| a.value.to_string())
        })
    })
}

/// Text content of elements named `t` inside each element named `outer` (shared strings: `si`).
fn texts(xml: &[u8], outer: &str) -> Result<Vec<String>, ExtractError> {
    let mut r = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut in_t = false;
    // Phonetic runs (`rPh`) are not part of the text.
    let mut in_rph = false;
    loop {
        match r.read_event_into(&mut buf).map_err(xerr)? {
            Event::Start(e) => {
                let n = e.local_name().as_ref().to_string();
                if n == outer {
                    cur = Some(String::new());
                } else if n == "t" && !in_rph {
                    in_t = true;
                } else if n == "rPh" {
                    in_rph = true;
                }
            }
            Event::Empty(e) => {
                if e.local_name().as_ref() == outer {
                    out.push(String::new());
                }
            }
            Event::End(e) => {
                let n = e.local_name().as_ref().to_string();
                if n == outer {
                    out.push(cur.take().unwrap_or_default());
                } else if n == "t" {
                    in_t = false;
                } else if n == "rPh" {
                    in_rph = false;
                }
            }
            Event::Text(t) if in_t => {
                if let Some(c) = cur.as_mut() {
                    c.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(g) if in_t => {
                if let Some(c) = cur.as_mut() {
                    let name = g.into_inner();
                    c.push_str(
                        &quick_xml::escape::unescape(&format!("&{name};"))
                            .map(|c| c.into_owned())
                            .unwrap_or_default(),
                    );
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// Path of the sheet named `wanted` (else the first) from workbook.xml and its rels.
fn sheet_path(
    zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>,
    wanted: Option<&str>,
) -> Result<String, ExtractError> {
    let wb = part(zip, "xl/workbook.xml").ok_or_else(|| xerr("no xl/workbook.xml"))?;
    let mut sheets: Vec<(String, String)> = Vec::new();
    let mut r = quick_xml::Reader::from_reader(wb.as_slice());
    let mut buf = Vec::new();
    loop {
        match r.read_event_into(&mut buf).map_err(xerr)? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "sheet" => {
                if let (Some(n), Some(id)) = (attr(&e, "name"), attr(&e, "r:id").or(attr(&e, "id")))
                {
                    sheets.push((n, id));
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    let (name, rid) = match wanted {
        Some(w) => sheets
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(w))
            .cloned()
            .ok_or_else(|| {
                xerr(format!(
                    "no sheet `{w}` (sheets: {})",
                    sheets
                        .iter()
                        .map(|s| s.0.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?,
        None => sheets
            .first()
            .cloned()
            .ok_or_else(|| xerr("workbook without sheets"))?,
    };
    let rels = part(zip, "xl/_rels/workbook.xml.rels").unwrap_or_default();
    let mut r = quick_xml::Reader::from_reader(rels.as_slice());
    loop {
        match r.read_event_into(&mut buf).map_err(xerr)? {
            Event::Start(e) | Event::Empty(e)
                if e.local_name().as_ref() == "Relationship"
                    && attr(&e, "Id").as_deref() == Some(rid.as_str()) =>
            {
                let target = attr(&e, "Target").unwrap_or_default();
                let t = target.trim_start_matches('/');
                return Ok(if t.starts_with("xl/") {
                    t.to_string()
                } else {
                    format!("xl/{t}")
                });
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Err(xerr(format!(
        "sheet `{name}` not found in the workbook relations"
    )))
}

/// Column index (0-based) of a cell reference like `C7` or `AA12`.
fn col_index(r: &str) -> Option<usize> {
    let letters: String = r.chars().take_while(char::is_ascii_alphabetic).collect();
    if letters.is_empty() {
        return None;
    }
    let mut n = 0usize;
    for c in letters.chars() {
        n = n * 26 + (c.to_ascii_uppercase() as usize - 'A' as usize + 1);
    }
    Some(n - 1)
}

fn xlsx_rows(data: &[u8], sheet: Option<&str>) -> Result<Rows, ExtractError> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(xerr)?;
    let shared = match part(&mut zip, "xl/sharedStrings.xml") {
        Some(x) => texts(&x, "si")?,
        None => Vec::new(),
    };
    let path = sheet_path(&mut zip, sheet)?;
    let xml = part(&mut zip, &path).ok_or_else(|| xerr(format!("missing {path}")))?;
    let mut r = quick_xml::Reader::from_reader(xml.as_slice());
    let mut buf = Vec::new();
    let mut out: Rows = Vec::new();
    let mut row: Option<(usize, Vec<Value>)> = None;
    // Current cell: column, type, value text, inline text.
    let mut cell: Option<(usize, String)> = None;
    let mut val = String::new();
    let mut in_v = false;
    let mut in_t = false;
    loop {
        match r.read_event_into(&mut buf).map_err(xerr)? {
            Event::Start(e) => match e.local_name().as_ref().to_string().as_str() {
                "row" => {
                    let n = attr(&e, "r")
                        .and_then(|x| x.parse().ok())
                        .unwrap_or(out.len() + 1);
                    row = Some((n, Vec::new()));
                }
                "c" => {
                    let col = attr(&e, "r")
                        .and_then(|x| col_index(&x))
                        .unwrap_or_else(|| row.as_ref().map_or(0, |r| r.1.len()));
                    cell = Some((col, attr(&e, "t").unwrap_or_default()));
                    val.clear();
                }
                "v" => in_v = true,
                "t" => in_t = true,
                _ => {}
            },
            Event::Empty(e) if e.local_name().as_ref() == "row" => {}
            Event::Text(t) if in_v || in_t => val.push_str(&t.xml10_content()),
            Event::GeneralRef(g) if in_v || in_t => {
                let name = g.into_inner();
                val.push_str(
                    &quick_xml::escape::unescape(&format!("&{name};"))
                        .map(|c| c.into_owned())
                        .unwrap_or_default(),
                );
            }
            Event::End(e) => match e.local_name().as_ref().to_string().as_str() {
                "v" => in_v = false,
                "t" => in_t = false,
                "c" => {
                    if let (Some((col, ty)), Some((_, cells))) = (cell.take(), row.as_mut()) {
                        let v = cell_value(&ty, &val, &shared);
                        if col < 16_384 {
                            if cells.len() <= col {
                                cells.resize(col + 1, Value::Null);
                            }
                            cells[col] = v;
                        }
                    }
                }
                "row" => {
                    if let Some((n, cells)) = row.take()
                        && !cells.iter().all(Value::is_null)
                    {
                        out.push((n, cells));
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

fn cell_value(ty: &str, raw: &str, shared: &[String]) -> Value {
    if raw.is_empty() {
        return Value::Null;
    }
    match ty {
        "s" => raw
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|i| shared.get(i))
            .map_or(Value::Null, |s| Value::Text(s.clone())),
        "inlineStr" | "str" => Value::Text(raw.to_string()),
        "b" => Value::Bool(raw.trim() == "1"),
        "e" => Value::Text(raw.to_string()),
        _ => match raw.trim().parse::<f64>() {
            Ok(f) if f.fract() == 0.0 && f.abs() < 9e15 => Value::Int(f as i64),
            Ok(f) => Value::Float(f),
            Err(_) => Value::Text(raw.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(rows: Rows, no_header: bool) -> Vec<IndexMap<String, Value>> {
        let mut out = Vec::new();
        emit_rows(rows, no_header, &mut |r: Row| {
            if let Value::Map(m) = r.node {
                out.push(m);
            }
            Ok(())
        })
        .expect("emit");
        out
    }

    #[test]
    fn german_excel_csv() {
        // Windows-1252, semicolon, quoted field with a delimiter and a line break.
        let data = b"Datum;Mitarbeiter;Notiz;Stunden\r\n19.10.2026 08:00;M\xfcller;\"Hafen; Halle 2\r\nzweite Zeile\";7,5\r\n;;;\r\n20.10.2026 09:00;Ann;;8\r\n".to_vec();
        let text = decode(&data);
        assert!(text.contains("Müller"));
        assert_eq!(sniff_delimiter(&text), b';');
        let rows = collect(csv_rows(&text, b';').expect("csv"), false);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["Mitarbeiter"], Value::Text("Müller".into()));
        assert_eq!(
            rows[0]["Notiz"],
            Value::Text("Hafen; Halle 2\r\nzweite Zeile".into())
        );
        assert_eq!(rows[1]["Notiz"], Value::Null);
    }

    #[test]
    fn header_names() {
        let rows = csv_rows("a,,a,b\n1,2,3,4,5\n", b',').expect("csv");
        let r = collect(rows, false);
        let keys: Vec<&String> = r[0].keys().collect();
        assert_eq!(keys, ["a", "col2", "a_2", "b", "col5"]);
        let r = collect(csv_rows("x,y\n", b',').expect("csv"), true);
        assert_eq!(r[0]["col1"], Value::Text("x".into()));
    }

    #[test]
    fn tab_and_bom() {
        let t = decode(b"\xEF\xBB\xBFname\tvalue\nA\t1\n");
        assert_eq!(sniff_delimiter(&t), b'\t');
        let r = collect(csv_rows(&t, b'\t').expect("csv"), false);
        assert_eq!(r[0]["name"], Value::Text("A".into()));
    }

    /// A minimal workbook written by hand (as Excel would): shared strings, a number, a date
    /// serial, a boolean, an inline string, a gap, two sheets.
    pub(crate) fn workbook() -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opt = zip::write::SimpleFileOptions::default();
        let files: [(&str, &str); 5] = [
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Info" sheetId="1" r:id="rId1"/><sheet name="Buchungen" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
            ),
            (
                "xl/sharedStrings.xml",
                r#"<?xml version="1.0"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Datum</t></si><si><t>Kunde</t></si><si><t>Betrag</t></si><si><r><t>M&#252;ller </t></r><r><t>&amp; S&#246;hne</t></r></si><si><t>Bezahlt</t></si></sst>"#,
            ),
            (
                "xl/worksheets/sheet2.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="s"><v>4</v></c></row><row r="2"><c r="A2"><v>46314.333333333336</v></c><c r="B2" t="s"><v>3</v></c><c r="C2"><v>1250.5</v></c><c r="D2" t="b"><v>1</v></c></row><row r="4"><c r="A4"><v>46315</v></c><c r="B4" t="inlineStr"><is><t>Ann</t></is></c><c r="D4" t="b"><v>0</v></c></row></sheetData></worksheet>"#,
            ),
        ];
        for (n, c) in files {
            w.start_file(n, opt).expect("file");
            w.write_all(c.as_bytes()).expect("write");
        }
        w.start_file("xl/worksheets/sheet1.xml", opt).expect("file");
        w.write_all(br#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>other</t></is></c></row></sheetData></worksheet>"#).expect("w");
        w.finish().expect("finish").into_inner()
    }

    #[test]
    fn xlsx_sheet_by_name() {
        let data = workbook();
        let rows = collect(xlsx_rows(&data, Some("Buchungen")).expect("xlsx"), false);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["Kunde"], Value::Text("Müller & Söhne".into()));
        assert_eq!(rows[0]["Betrag"], Value::Float(1250.5));
        assert_eq!(rows[0]["Bezahlt"], Value::Bool(true));
        assert!(matches!(rows[0]["Datum"], Value::Float(f) if (f - 46314.3333).abs() < 1e-3));
        assert_eq!(rows[1]["Kunde"], Value::Text("Ann".into()));
        assert_eq!(rows[1]["Betrag"], Value::Null);
        let first = collect(xlsx_rows(&data, None).expect("xlsx"), true);
        assert_eq!(first[0]["col1"], Value::Text("other".into()));
        assert!(xlsx_rows(&data, Some("missing")).is_err());
        assert_eq!(col_index("AA12"), Some(26));
    }
}
