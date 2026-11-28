//! xml extractor. An element becomes a dictionary with `@attr` for attributes, `#text` for the
//! text content and one entry per child element name, whose value is always a list.
//! The root is `{"<root-name>": <element>}`. No DTDs, no external entities.

use super::{Emit, ExtractCtx, ExtractError, Extractor, emit_selected, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use quick_xml::events::Event;

pub struct XmlExtractor;

impl Extractor for XmlExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "xml", ctx.entry.size)?;
        let root = parse_xml(&data)?;
        emit_selected(&root, spec.path.as_deref().unwrap_or("$"), emit)
    }
}

const MAX_DEPTH: usize = 256;

pub fn parse_xml(data: &[u8]) -> Result<Value, ExtractError> {
    let err = |e: String| ExtractError::format("xml", e);
    // Android Binary XML (ABX, `ABX\0`, Android 12 and later): convert to text XML first (ADR 0058).
    let converted;
    let data = if data.starts_with(b"ABX\0") {
        converted = crate::abx::to_xml(data).map_err(err)?;
        converted.as_slice()
    } else {
        data
    };
    let mut reader = quick_xml::Reader::from_reader(data);
    let mut stack: Vec<(String, IndexMap<String, Value>, String)> = Vec::new();
    let mut root: Option<(String, Value)> = None;
    let mut buf = Vec::new();
    loop {
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| err(e.to_string()))?;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) if stack.len() < MAX_DEPTH => {
                let name = e.name().as_ref().to_string();
                let mut m = IndexMap::new();
                for a in e.attributes().flatten() {
                    let k = format!("@{}", a.key.as_ref());
                    let v = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| a.value.to_string());
                    m.insert(k, Value::Text(v));
                }
                stack.push((name, m, String::new()));
                if matches!(ev, Event::Empty(_)) {
                    close(&mut stack, &mut root);
                }
            }
            Event::End(_) => close(&mut stack, &mut root),
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    let name = r.into_inner();
                    let s = quick_xml::escape::unescape(&format!("&{name};"))
                        .map(|c| c.into_owned())
                        .unwrap_or_default();
                    top.2.push_str(&s);
                }
            }
            Event::Eof => break,
            Event::Start(_) | Event::Empty(_) => return Err(err("nesting too deep".into())),
            _ => {}
        }
        buf.clear();
    }
    let (name, v) = root.ok_or_else(|| err("no root element".into()))?;
    let mut m = IndexMap::new();
    m.insert(name, v);
    Ok(Value::Map(m))
}

fn close(
    stack: &mut Vec<(String, IndexMap<String, Value>, String)>,
    root: &mut Option<(String, Value)>,
) {
    let Some((name, mut m, text)) = stack.pop() else {
        return;
    };
    // Pure indentation whitespace between child elements is not text content.
    if !text.trim().is_empty() {
        m.insert("#text".to_string(), Value::Text(text));
    }
    let v = Value::Map(m);
    match stack.last_mut() {
        Some((_, parent, _)) => match parent
            .entry(name)
            .or_insert_with(|| Value::List(Vec::new()))
        {
            Value::List(l) => l.push(v),
            other => *other = Value::List(vec![v]),
        },
        None => {
            if root.is_none() {
                *root = Some((name, v));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_prefs() {
        let x = br#"<?xml version='1.0' encoding='utf-8' standalone='yes' ?>
<map>
    <string name="user">Quorvin &amp; Co</string>
    <long name="last_login" value="1792418592000" />
    <boolean name="flag" value="true" />
</map>"#;
        let v = parse_xml(x).expect("xml");
        let rows =
            crate::value::select(&v, &crate::value::parse_path("$.map.string[*]").expect("p"));
        assert_eq!(rows.len(), 1);
        assert_eq!(
            crate::value::lookup(rows[0].value, None, None, "@name"),
            Some(Value::Text("user".into()))
        );
        assert_eq!(
            crate::value::lookup(rows[0].value, None, None, "#text"),
            Some(Value::Text("Quorvin & Co".into()))
        );
        let longs =
            crate::value::select(&v, &crate::value::parse_path("$.map.long[*]").expect("p"));
        assert_eq!(
            crate::value::lookup(longs[0].value, None, None, "@value"),
            Some(Value::Text("1792418592000".into()))
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_xml(b"").is_err());
        let _ = parse_xml(b"<a><b></a>");
        assert!(parse_xml(b"ABX\0\x22\xff\xff\x00\x10ab").is_err());
    }
}
