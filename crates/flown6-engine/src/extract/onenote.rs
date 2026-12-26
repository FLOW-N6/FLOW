//! OneNote extractor (`source.kind: onenote`, ADR 0092): a section (`.one`) yields one row per
//! page, a notebook table of contents (`.onetoc2`) one row per section it lists
//! ([`flown6_onenote`]).
//!
//! Page rows (`item_kind: page`): `title`, `page_number` (position in the section; pages the
//! section no longer lists follow), `page_id`, `level` (1 page, 2/3 subpage), `created`,
//! `modified` (Unix seconds; `created_source`, `modified_source` name where the value comes from if
//! it is not the one stored for the page, else empty; `modified_stored`: the stored one if a
//! paragraph changed later), `authors` (text) and `author_list`, `text` (body, one paragraph per
//! line), `title_area` (title, date and time as on the page), `paragraphs` (list of `text`,
//! `modified`, `author`; with `records: "$.paragraphs[*]"` one row per paragraph), `links`,
//! `attachment` (the embedded files as files under `[onenote]/…`, a `media_ref` list),
//! `attachment_names`, `earlier_text` (text only earlier revisions or page versions hold) and
//! `earlier_versions` (list), `linked` (`false`: no longer in the section's page list),
//! `revisions`, `section_guid`, `notebook_guid`.
//!
//! Section rows (`item_kind: section`): `name` (file name of the section), `section_guid`,
//! `order`, `current` (`false`: only in an earlier revision of the table of contents),
//! `notebook_guid`.
//!
//! An encrypted (password-protected) section yields no rows and a note.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use flown6_image::onenote::onenote_path;
use flown6_onenote::{Document, Kind, Page, Paragraph};
use indexmap::IndexMap;

pub struct OneNoteExtractor;

impl Extractor for OneNoteExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "onenote", ctx.entry.size)?;
        // Deleted file whose clusters are gone, or nothing but zeros: nothing to read.
        if data.len() < 1024 || data[..1024].iter().all(|&b| b == 0) {
            return Ok(());
        }
        // A file named `.one` that is something else (a ZIP of another program, …).
        if flown6_onenote::detect(&data).is_none() {
            return Ok(());
        }
        let doc = flown6_onenote::parse(&data)
            .map_err(|e| ExtractError::format("onenote", e.to_string()))?;
        {
            let mut rep = ctx.report.borrow_mut();
            for w in doc.warnings.iter().take(5) {
                rep.note(format!("OneNote: {w}"));
            }
            if doc.warnings.len() > 5 {
                rep.note(format!("OneNote: {} more warnings", doc.warnings.len() - 5));
            }
        }
        match doc.kind {
            Kind::Section => {
                let paths = doc.file_paths();
                for (i, p) in doc.pages.iter().enumerate() {
                    emit(Row {
                        source_ref: format!("page:{}", p.number),
                        node: page_node(&doc, p, &paths, &ctx.entry.path),
                        key: None,
                        index: Some(i),
                    })?;
                }
            }
            Kind::Toc => {
                for (i, s) in doc.sections.iter().enumerate() {
                    let mut m = IndexMap::new();
                    m.insert("item_kind".into(), Value::Text("section".into()));
                    m.insert("name".into(), Value::Text(s.name.clone()));
                    m.insert("section_guid".into(), text(s.file_guid.clone()));
                    m.insert(
                        "order".into(),
                        s.order.map_or(Value::Null, |o| Value::Int(o as i64)),
                    );
                    m.insert("current".into(), Value::Bool(s.current));
                    m.insert("notebook_guid".into(), Value::Text(doc.file_guid.clone()));
                    emit(Row {
                        source_ref: format!("section:{}", i + 1),
                        node: Value::Map(m),
                        key: None,
                        index: Some(i),
                    })?;
                }
            }
        }
        Ok(())
    }
}

fn text(v: Option<String>) -> Value {
    v.map_or(Value::Null, Value::Text)
}

fn time(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::Int)
}

fn joined(v: &[Paragraph]) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    let t: Vec<&str> = v.iter().map(|p| p.text.as_str()).collect();
    Value::Text(t.join("\n"))
}

fn paragraphs(v: &[Paragraph]) -> Value {
    Value::List(
        v.iter()
            .map(|p| {
                let mut m = IndexMap::new();
                m.insert("text".into(), Value::Text(p.text.clone()));
                m.insert("modified".into(), time(p.modified));
                m.insert("author".into(), text(p.author.clone()));
                Value::Map(m)
            })
            .collect(),
    )
}

/// The row of a page.
fn page_node(doc: &Document, p: &Page, paths: &[Option<String>], container: &str) -> Value {
    let mut m = IndexMap::new();
    m.insert("item_kind".into(), Value::Text("page".into()));
    m.insert("title".into(), text(p.display_title().map(str::to_string)));
    m.insert("page_number".into(), Value::Int(p.number as i64));
    m.insert("page_id".into(), Value::Text(p.id.clone()));
    m.insert(
        "level".into(),
        p.level.map_or(Value::Null, |l| Value::Int(l as i64)),
    );
    let source = |s: Option<&str>| text(s.map(str::to_string));
    m.insert("created".into(), time(p.created));
    m.insert("created_source".into(), source(p.created_source));
    m.insert("modified".into(), time(p.modified));
    m.insert("modified_source".into(), source(p.modified_source));
    m.insert("modified_stored".into(), time(p.modified_stored));
    m.insert(
        "authors".into(),
        if p.authors.is_empty() {
            Value::Null
        } else {
            Value::Text(p.authors.join(", "))
        },
    );
    m.insert(
        "author_list".into(),
        Value::List(p.authors.iter().cloned().map(Value::Text).collect()),
    );
    m.insert("text".into(), joined(&p.paragraphs));
    m.insert(
        "title_area".into(),
        if p.title_lines.is_empty() {
            Value::Null
        } else {
            Value::Text(p.title_lines.join("\n"))
        },
    );
    m.insert("paragraphs".into(), paragraphs(&p.paragraphs));
    m.insert(
        "links".into(),
        Value::List(p.links.iter().cloned().map(Value::Text).collect()),
    );
    let files: Vec<String> = p
        .files
        .iter()
        .filter_map(|&i| paths.get(i).cloned().flatten())
        .map(|inner| onenote_path(container, &inner))
        .collect();
    let names: Vec<String> = p
        .files
        .iter()
        .filter_map(|&i| doc.files.get(i))
        .map(|f| f.file_name())
        .collect();
    m.insert(
        "attachment".into(),
        if files.is_empty() {
            Value::Null
        } else {
            Value::List(files.into_iter().map(Value::Text).collect())
        },
    );
    m.insert(
        "attachment_names".into(),
        if names.is_empty() {
            Value::Null
        } else {
            Value::Text(names.join(", "))
        },
    );
    m.insert("earlier_text".into(), joined(&p.history));
    m.insert("earlier_versions".into(), paragraphs(&p.history));
    m.insert("linked".into(), Value::Bool(p.linked));
    m.insert("revisions".into(), Value::Int(p.revisions as i64));
    m.insert("section_guid".into(), Value::Text(doc.file_guid.clone()));
    m.insert("notebook_guid".into(), text(doc.ancestor_guid.clone()));
    Value::Map(m)
}
