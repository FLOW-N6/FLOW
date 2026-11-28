//! text extractor: text files (logs) line by line. Every line matched by `source.pattern`
//! becomes a row; the named groups of the pattern are its columns, plus `line`
//! (line number, 1-based) and `text` (the whole line). Location: `line:<n>`.
//!
//! Read as UTF-8; invalid bytes are replaced (U+FFFD) so that one broken line does not prevent
//! the others. UTF-16 (with BOM, or without BOM recognised by the null-byte pattern, like many
//! Windows logs, e.g. `PcaGeneralDb0.txt`) is decoded first; a UTF-8 BOM is dropped.

use super::{Emit, ExtractCtx, ExtractError, Extractor, MAX_IN_MEMORY, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct TextExtractor;

/// How many line numbers of unmatched lines the extraction note names.
const UNMATCHED_LINES_NAMED: usize = 5;

impl Extractor for TextExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let pattern = spec
            .pattern
            .as_deref()
            .ok_or_else(|| ExtractError::format("text", "pattern missing"))?;
        let src = if spec.multiline {
            format!("(?ms){pattern}")
        } else {
            pattern.to_string()
        };
        let re =
            regex::Regex::new(&src).map_err(|e| ExtractError::format("text", e.to_string()))?;
        let size = ctx.entry.size.min(MAX_IN_MEMORY);
        let mut data = read_all(file, "text", size)?;
        // Rotated logs (`syslog.2.gz`, `kern.log.4.gz`): gunzip, at most up to the
        // memory limit; a damaged remainder yields whatever was readable.
        // What could not be unpacked is reported after the readable lines, not dropped silently.
        let mut gz_problem: Option<String> = None;
        if data.starts_with(&[0x1f, 0x8b]) {
            use std::io::Read;
            let mut out = Vec::new();
            let mut dec = flate2::read::MultiGzDecoder::new(&data[..]).take(MAX_IN_MEMORY);
            if let Err(e) = dec.read_to_end(&mut out) {
                gz_problem = Some(format!(
                    "gzip damaged after {} unpacked bytes ({e}); lines up to there delivered",
                    out.len()
                ));
            } else if out.len() as u64 >= MAX_IN_MEMORY {
                let mut probe = [0u8; 1];
                if dec.into_inner().read(&mut probe).is_ok_and(|n| n > 0) {
                    gz_problem = Some(format!(
                        "unpacked content larger than {MAX_IN_MEMORY} bytes; only the beginning delivered"
                    ));
                }
            }
            data = out;
        }
        let text = decode_text(&data);
        let names: Vec<&str> = re.capture_names().flatten().collect();
        // `multiline`: one hit across the whole file per row (line number = start of the hit).
        let whole: String;
        let items: Box<dyn Iterator<Item = (usize, &str)> + '_> = if spec.multiline {
            whole = text.replace("\r\n", "\n");
            // Count the line number incrementally (hits come in order): counting from the
            // start of the file for every hit would be quadratic.
            let mut line = 0usize;
            let mut counted = 0usize;
            let whole = whole.as_str();
            Box::new(re.find_iter(whole).map(move |m| {
                line += whole.as_bytes()[counted..m.start()]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                counted = m.start();
                (line, m.as_str())
            }))
        } else {
            Box::new(text.lines().enumerate())
        };
        // Non-empty lines the pattern does not match are counted into an extraction note
        // (Q5), unless the description picks lines on purpose (`unmatched: expected`).
        let count_unmatched = !spec.multiline && spec.unmatched.is_report();
        let mut unmatched = 0usize;
        let mut first_unmatched: Vec<usize> = Vec::new();
        for (i, line) in items {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let Some(caps) = re.captures(line) else {
                if count_unmatched && !line.trim().is_empty() {
                    unmatched += 1;
                    if first_unmatched.len() < UNMATCHED_LINES_NAMED {
                        first_unmatched.push(i + 1);
                    }
                }
                continue;
            };
            let mut m = IndexMap::new();
            m.insert("line".to_string(), Value::Int(i as i64 + 1));
            m.insert("text".to_string(), Value::Text(line.to_string()));
            for n in &names {
                m.insert(
                    (*n).to_string(),
                    caps.name(n)
                        .map_or(Value::Null, |c| Value::Text(c.as_str().to_string())),
                );
            }
            // Syslog time (ADR 0058): `iso` (with zone) wins; otherwise `syslog_time` ("Apr  2 13:39:03",
            // without year) with the year from the file's modification time. Result `time_utc`;
            // `time_year_assumed` says whether the year is inferred.
            if names.contains(&"syslog_time") || names.contains(&"iso") {
                let iso = caps.name("iso").map(|c| c.as_str().to_string());
                let derived = iso.is_none().then(|| {
                    caps.name("syslog_time")
                        .and_then(|c| syslog_to_iso(c.as_str(), ctx.entry.mtime))
                });
                let derived = derived.flatten();
                m.insert(
                    "time_utc".to_string(),
                    iso.clone()
                        .or(derived.clone())
                        .map_or(Value::Null, Value::Text),
                );
                m.insert(
                    "time_year_assumed".to_string(),
                    Value::Bool(iso.is_none() && derived.is_some()),
                );
            }
            emit(Row {
                source_ref: format!("line:{}", i + 1),
                node: Value::Map(m),
                key: None,
                index: Some(i),
            })?;
        }
        if unmatched > 0 {
            let lines: Vec<String> = first_unmatched.iter().map(usize::to_string).collect();
            ctx.report.borrow_mut().note(format!(
                "{unmatched} non-empty line{} did not match the pattern (first: line {}{})",
                if unmatched == 1 { "" } else { "s" },
                lines.join(", "),
                if unmatched > first_unmatched.len() {
                    ", …"
                } else {
                    ""
                }
            ));
        }
        // More than the memory limit: only the beginning was read – report instead of silently truncating.
        if ctx.entry.size > MAX_IN_MEMORY {
            return Err(ExtractError::TooLarge {
                kind: "text",
                size: ctx.entry.size,
                limit: MAX_IN_MEMORY,
            });
        }
        if let Some(p) = gz_problem {
            return Err(ExtractError::format("text", p));
        }
        Ok(())
    }
}

/// RFC 3164 time ("Apr  2 13:39:03") to ISO 8601 without zone; the year from `mtime` (Unix seconds
/// of the file): if the month lies after the month of the modification time, it is the previous year.
fn syslog_to_iso(s: &str, mtime: Option<i64>) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut it = s.split_whitespace();
    let first = it.next()?;
    let mon = MONTHS.iter().position(|m| *m == first)? as i64 + 1;
    let day: u32 = it.next()?.parse().ok()?;
    let clock = it.next()?;
    if clock.len() != 8 || !(1..=31).contains(&day) {
        return None;
    }
    let (y, m) = crate::time::year_month(mtime?);
    let year = if mon > m { y - 1 } else { y };
    Some(format!("{year:04}-{mon:02}-{day:02}T{clock}"))
}

/// Text from UTF-8 or UTF-16 (LE/BE with BOM, LE without BOM recognised by the pattern).
fn decode_text(data: &[u8]) -> std::borrow::Cow<'_, str> {
    let utf16 = |b: &[u8], le: bool| {
        let units: Vec<u16> = b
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
        std::borrow::Cow::Owned(String::from_utf16_lossy(&units))
    };
    if let Some(rest) = data.strip_prefix(b"\xFF\xFE") {
        return utf16(rest, true);
    }
    if let Some(rest) = data.strip_prefix(b"\xFE\xFF") {
        return utf16(rest, false);
    }
    if let Some(rest) = data.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(rest);
    }
    // Without BOM: UTF-16LE if in the first bytes almost every second (odd) byte is 0 and the
    // even ones are not – typical of ASCII text in UTF-16LE.
    let head = &data[..data.len().min(512) & !1];
    if head.len() >= 8 {
        let pairs = head.len() / 2;
        let odd_zero = head.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
        let even_zero = head.iter().step_by(2).filter(|&&b| b == 0).count();
        if odd_zero * 10 >= pairs * 9 && even_zero * 10 <= pairs {
            return utf16(data, true);
        }
    }
    String::from_utf8_lossy(data)
}

#[cfg(test)]
mod tests {
    #[test]
    fn syslog_year_from_mtime() {
        // File modified 2021-04-05 (1617580800): April line → 2021, December line → 2020.
        assert_eq!(
            super::syslog_to_iso("Apr  2 13:39:03", Some(1_617_580_800)).as_deref(),
            Some("2021-04-02T13:39:03")
        );
        assert_eq!(
            super::syslog_to_iso("Dec 31 23:59:59", Some(1_617_580_800)).as_deref(),
            Some("2020-12-31T23:59:59")
        );
        assert_eq!(super::syslog_to_iso("Foo 1 00:00:00", Some(1)), None);
        assert_eq!(super::syslog_to_iso("Apr  2 13:39:03", None), None);
    }

    use super::*;

    #[test]
    fn decodes_utf16_and_bom() {
        let le: Vec<u8> = "2022-11-23 03:14|2|x.exe\r\n"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(decode_text(&le), "2022-11-23 03:14|2|x.exe\r\n");
        let mut bom = vec![0xFF, 0xFE];
        bom.extend_from_slice(&le);
        assert_eq!(decode_text(&bom), "2022-11-23 03:14|2|x.exe\r\n");
        assert_eq!(decode_text(b"\xEF\xBB\xBFhello"), "hello");
        assert_eq!(decode_text(b"plain ascii line"), "plain ascii line");
    }

    /// `multiline`: line number = start of the hit, counted incrementally.
    #[test]
    fn multiline_matches_carry_their_line_number() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("m.log"),
            "kopf\r\nBEGIN a\r\n  eins\r\nEND\r\n\r\nrauschen\r\nBEGIN b\r\nEND\r\nBEGIN c\r\n  x\r\n  y\r\nEND\r\n",
        )
        .expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("m.log").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: text\npath_glob: m.log\nmultiline: true\npattern: '^BEGIN (?P<name>\\w+)\\n.*?^END$'",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("m.log").expect("open");
        let mut rows = Vec::new();
        TextExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                rows.push(r);
                Ok(())
            })
            .expect("rows");
        let refs: Vec<&str> = rows.iter().map(|r| r.source_ref.as_str()).collect();
        assert_eq!(refs, vec!["line:2", "line:7", "line:9"]);
        let Value::Map(m) = &rows[2].node else {
            panic!()
        };
        assert_eq!(m["name"], Value::Text("c".into()));
    }

    #[test]
    fn named_groups_become_columns() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("a.log"),
            "x\r\nSIGTERM: [1760968992] All buffers flushed\nnoise\nSIGTERM: [1760969000] All buffers flushed\n",
        )
        .expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("a.log").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: text\npath_glob: a.log\npattern: '^SIGTERM: \\[(?P<ts>\\d+)\\] (?P<msg>.*)$'",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("a.log").expect("open");
        let mut rows = Vec::new();
        TextExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                rows.push(r);
                Ok(())
            })
            .expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].source_ref, "line:2");
        let Value::Map(m) = &rows[1].node else {
            panic!()
        };
        assert_eq!(m["ts"], Value::Text("1760969000".into()));
        assert_eq!(m["msg"], Value::Text("All buffers flushed".into()));
        assert_eq!(m["line"], Value::Int(4));
        // The two lines the pattern skipped are not dropped silently (Q5).
        assert_eq!(
            ctx.report.borrow().notes,
            vec!["2 non-empty lines did not match the pattern (first: line 1, 3)".to_string()]
        );
        // A pattern that picks lines on purpose says so and gets no note.
        let spec: Source = serde_yaml::from_str(
            "kind: text\npath_glob: a.log\nunmatched: expected\npattern: '^SIGTERM: \\[(?P<ts>\\d+)\\] (?P<msg>.*)$'",
        )
        .expect("spec");
        let ctx2 = ExtractCtx {
            report: Default::default(),
            variant: Default::default(),
            ..ctx
        };
        let mut f = img.open("a.log").expect("open");
        TextExtractor
            .rows(&mut *f, &spec, &ctx2, &mut |_| Ok(()))
            .expect("rows");
        assert!(ctx2.report.borrow().notes.is_empty());
    }

    #[test]
    fn truncated_gzip_delivers_the_readable_lines_and_reports_the_rest() {
        use std::io::Write as _;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        for i in 0..2000 {
            writeln!(gz, "SIGTERM: [{i}] line").expect("w");
        }
        let full = gz.finish().expect("gz");
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("a.log.gz"), &full[..full.len() / 2]).expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("a.log.gz").expect("entry").clone();
        let spec: Source = serde_yaml::from_str(
            "kind: text\npath_glob: a.log.gz\npattern: '^SIGTERM: \\[(?P<ts>\\d+)\\] (?P<msg>.*)$'",
        )
        .expect("spec");
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let mut f = img.open("a.log.gz").expect("open");
        let mut rows = Vec::new();
        let r = TextExtractor.rows(&mut *f, &spec, &ctx, &mut |r| {
            rows.push(r);
            Ok(())
        });
        assert!(!rows.is_empty());
        let err = r.expect_err("damaged gzip is reported").to_string();
        assert!(err.contains("gzip damaged"), "{err}");
    }
}
