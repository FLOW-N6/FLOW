//! Report from tagged artifacts and conversations: one section per tag, containing
//! conversations and artifacts by group/category in chronological order. Output as PDF
//! and/or DOCX. The PDF renders every script with system fonts (embedded subsets, shaping, bidi;
//! `report/pdf.rs`, ADR 0068); without any usable font it falls back to the standard font
//! Helvetica (WinAnsi). Taken over from the viewer prototype and switched to the case file
//! schema (section 5).

mod pdf;
mod text;

use crate::api::LocalTimes;
use crate::catalog::{self, category_label, group_label};
use crate::state::AppState;
use crate::time;
use rusqlite::{Connection, OptionalExtension};
use std::io::Write;

pub enum Block {
    Title(String),
    Meta(String),
    Heading(String),
    Sub(String),
    Item(String),
    Detail(String),
    /// Message in the chat history: outgoing indented to the right.
    Bubble {
        outgoing: bool,
        head: String,
        text: String,
    },
    /// Thumbnail (JPEG from `media.thumb`) with caption.
    Image(Image),
    /// Comment of the examiner on a tag assignment (ADR 0046): head (marked as an annotation,
    /// author, time) and the full text, line breaks kept.
    Note {
        head: String,
        text: String,
    },
    Space,
}

pub struct Image {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Colour components of the JPEG (1 grey, 3 RGB, 4 CMYK).
    pub components: u8,
    pub caption: String,
}

/// Presentation of a category in the report.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Display {
    /// Time, type, summary (default).
    List,
    /// Messages as a chat history (sender, time, text); tagged conversations with their messages.
    Chat,
    /// Thumbnails of the media with caption.
    Thumbs,
}

impl Display {
    pub fn parse(s: &str) -> Display {
        match s {
            "chat" => Display::Chat,
            "thumbs" => Display::Thumbs,
            _ => Display::List,
        }
    }
}

/// Options of a report.
pub struct Options {
    pub provenance: bool,
    /// Comments of the examiner on the reported tag assignments (ADR 0046), with author and time.
    pub comments: bool,
    /// Presentation per category (`communication`, `media`, …); if missing, `List` applies.
    pub display: std::collections::HashMap<String, Display>,
    /// Maximum number of entries per section (records or messages of a conversation).
    pub limit: usize,
    /// Report texts in the reader's language, sent by the UI: English source text → translation
    /// (same keys as the UI dictionaries, placeholders `{name}`, ICU plural blocks
    /// `{n, plural, one {…} other {…}}`). Missing entries stay English.
    pub labels: std::collections::HashMap<String, String>,
    /// Language of the labels (`ru`, `ar`, `zh-Hant`, …): plural rules and text direction.
    pub lang: Option<String>,
}

impl Options {
    /// Translated report text with `{name}` placeholders filled in. Plural blocks are expanded
    /// with the plural rules of the report language; the inserted values are isolated from the
    /// text direction where it matters (right-to-left report or value), so a hash, a time or a
    /// path keeps its order inside an Arabic sentence.
    pub fn tr(&self, key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
        let label = self.labels.get(key).map(String::as_str).unwrap_or(key);
        let values: Vec<(&str, String)> = args.iter().map(|(k, v)| (*k, v.to_string())).collect();
        let mut s = if label.contains(", plural,") {
            text::expand_plurals(label, &values, self.lang.as_deref().unwrap_or("en"))
        } else {
            label.to_string()
        };
        let rtl = self.rtl();
        for (name, value) in &values {
            s = s.replace(&format!("{{{name}}}"), &text::isolate(value, rtl));
        }
        s
    }

    /// Whether the report language is written right to left.
    pub fn rtl(&self) -> bool {
        text::rtl_lang(self.lang.as_deref())
    }

    /// A value placed in a line next to translated text (time, sender, path): isolated like
    /// the values of [`Options::tr`].
    pub fn val(&self, value: &str) -> String {
        text::isolate(value, self.rtl())
    }
}

impl Default for Options {
    fn default() -> Options {
        Options {
            provenance: true,
            comments: true,
            display: Default::default(),
            limit: 500,
            labels: Default::default(),
            lang: None,
        }
    }
}

/// Width, height and components of a JPEG from the SOF segment.
pub fn jpeg_info(d: &[u8]) -> Option<(u32, u32, u8)> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 9 < d.len() {
        if d[i] != 0xFF {
            return None;
        }
        let marker = d[i + 1];
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([d[i + 5], d[i + 6]]) as u32;
            let w = u16::from_be_bytes([d[i + 7], d[i + 8]]) as u32;
            return (w > 0 && h > 0).then_some((w, h, d[i + 9]));
        }
        i += 2 + len;
    }
    None
}

pub struct Doc {
    pub title: String,
    pub blocks: Vec<Block>,
    /// PDF page footer with `{page}` and `{total}` (translated).
    pub footer: String,
    /// Warning line of the PDF header when characters have no installed font (translated, with
    /// `{n}` and `{chars}`); empty: [`UNCOVERED_NOTE`] in English.
    pub uncovered_note: String,
}

/// Header line of a PDF report with characters no installed font covers (ADR 0068 addendum,
/// 2026-11-27). `{chars}` names them as code points: the characters themselves would print as
/// boxes as well.
pub const UNCOVERED_NOTE: &str = "Warning: no installed font covers {n} characters of this report ({chars}); they print as empty boxes. Install fonts for these scripts and create the report again.";

/// At most this many distinct characters are named (API result and header line).
pub const UNCOVERED_SAMPLE: usize = 12;

/// Characters of a report that no installed font can show (ADR 0068 addendum): they print as
/// the empty box (.notdef) of the Latin base font, or as `?` in the Helvetica fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uncovered {
    /// Occurrences in the report text (title, blocks; the page footer once).
    pub count: usize,
    /// Distinct characters in order of first appearance, at most [`UNCOVERED_SAMPLE`].
    pub chars: Vec<char>,
    /// Number of distinct characters (also beyond the sample).
    pub distinct: usize,
    seen: std::collections::HashSet<char>,
}

impl Uncovered {
    pub(crate) fn add(&mut self, c: char) {
        self.count += 1;
        if self.seen.insert(c) {
            self.distinct += 1;
            if self.chars.len() < UNCOVERED_SAMPLE {
                self.chars.push(c);
            }
        }
    }

    /// The sample as code points, `U+8BC1, U+0E44, …`.
    pub fn code_points(&self) -> String {
        let mut s = self
            .chars
            .iter()
            .map(|c| format!("U+{:04X}", *c as u32))
            .collect::<Vec<_>>()
            .join(", ");
        if self.distinct > self.chars.len() {
            s.push_str(", …");
        }
        s
    }

    /// The header line from the translated template (`{n}`, `{chars}`).
    pub(crate) fn note(&self, template: &str) -> String {
        let t = if template.is_empty() {
            UNCOVERED_NOTE
        } else {
            template
        };
        t.replace("{n}", &self.count.to_string())
            .replace("{chars}", &self.code_points())
    }
}

/// Whether a character needs a glyph of its own: not whitespace, control, bidi or other format
/// controls, and not a mark that the shaper attaches to its base character (combining marks,
/// ZWJ/ZWNJ, variation selectors: script Inherited).
pub(crate) fn needs_glyph(c: char) -> bool {
    use unicode_script::{Script, UnicodeScript};
    !(c.is_whitespace()
        || c.is_control()
        || text::is_bidi_control(c)
        || matches!(c, '\u{00ad}' | '\u{feff}' | '\u{2060}')
        || c.script() == Script::Inherited)
}

impl Doc {
    /// Every text of the report that is printed, the page footer once.
    pub(crate) fn texts(&self) -> Vec<&str> {
        let mut out = vec![self.footer.as_str()];
        for b in &self.blocks {
            match b {
                Block::Title(t)
                | Block::Meta(t)
                | Block::Heading(t)
                | Block::Sub(t)
                | Block::Item(t)
                | Block::Detail(t) => out.push(t),
                Block::Bubble { head, text, .. } | Block::Note { head, text } => {
                    out.push(head);
                    out.push(text);
                }
                Block::Image(img) => out.push(&img.caption),
                Block::Space => {}
            }
        }
        out
    }
}

struct Entry {
    id: i64,
    desc_id: String,
    ts: Option<i64>,
    data: serde_json::Value,
    path: String,
    sha256: String,
    source_ref: String,
    record_key: String,
    error: Option<String>,
    /// Raw values of the datetime fields before conversion (JSON), if any.
    time_raw: Option<String>,
    /// Which of its times are local wall-clock time without zone (ADR 0088).
    local: LocalTimes,
    /// Why the hash does not cover the whole source file, if so.
    hash: HashNote,
}

/// Why the hash of a source file does not cover it (`source_files.hash_note`, `hashed_bytes`).
#[derive(Default)]
struct HashNote {
    note: Option<String>,
    bytes: Option<i64>,
}

impl HashNote {
    /// Columns for [`HashNote::read`] of `source_files s`; `NULL` for case files without them.
    fn cols(c: &Connection) -> &'static str {
        if flown6_case::has_column(c, "source_files", "hash_note") {
            "s.hash_note, s.hashed_bytes"
        } else {
            "NULL, NULL"
        }
    }

    fn read(r: &rusqlite::Row, o: usize) -> rusqlite::Result<HashNote> {
        Ok(HashNote {
            note: crate::api::text_lossy(r, o).filter(|n| !n.is_empty()),
            bytes: r.get(o + 1)?,
        })
    }

    /// The path of a source file as printed: the placeholder of a lost one says so (ADR 0065).
    fn path(path: &str, sha: &str, opts: &Options) -> String {
        if flown6_case::is_unknown_source(path, sha) {
            opts.tr(
                "unknown – the entry of the source file was lost through damage to the case file ({path})",
                &[("path", &path)],
            )
        } else {
            path.to_string()
        }
    }

    /// The hash as printed: a hash of only a part of the file, or none, says so.
    fn print(&self, sha: &str, opts: &Options) -> String {
        let sha = if sha.is_empty() { "–" } else { sha };
        // Whether the lost file was hashed is unknown; the path says why there is no hash.
        if self.note.as_deref() == Some(flown6_case::UNKNOWN_SOURCE_NOTE) {
            return sha.to_string();
        }
        // The kind of the note is in the sentence around it.
        let note = self.note.as_deref().map(|n| {
            n.trim_start_matches("not hashed: ")
                .trim_start_matches("partial: ")
        });
        match &note {
            None => sha.to_string(),
            Some(note) if sha == "–" => opts.tr("– (file not hashed; {note})", &[("note", note)]),
            Some(note) => opts.tr(
                "{sha} (covers only the first {n} bytes of the file; {note})",
                &[
                    ("sha", &sha),
                    ("n", &self.bytes.unwrap_or(0)),
                    ("note", note),
                ],
            ),
        }
    }
}

/// Mark behind a time without zone.
const LOCAL_MARK: &str = "local time, zone unknown";

/// Time of a record as printed: UTC, or the wall-clock time without `Z` and with [`LOCAL_MARK`].
fn record_time(ts: Option<i64>, local: &LocalTimes, opts: &Options) -> String {
    match ts {
        None => opts.tr("no time", &[]),
        Some(ms) if local.ts => format!("{} ({})", local.iso(ms), opts.tr(LOCAL_MARK, &[])),
        Some(ms) => local.iso(ms),
    }
}

/// Whether the last activity of a conversation is a local time: that of its latest message.
fn last_is_local(c: &Connection, st: &AppState, d: &str, w: &crate::query::Sql) -> bool {
    // Most descriptions have no local time field at all: nothing to look up.
    let any = st.catalog.get(d).and_then(|e| e.parsed.as_ref());
    if !any.is_some_and(|x| x.fields.values().any(|f| f.tz.as_deref() == Some("local"))) {
        return false;
    }
    c.query_row(
        &format!(
            "SELECT {} FROM {} WHERE {} AND a.ts IS NOT NULL ORDER BY a.ts DESC, a.id DESC LIMIT 1",
            crate::api::local_time_cols(c),
            crate::api::FROM,
            w.sql()
        ),
        rusqlite::params_from_iter(w.values.iter()),
        |r| Ok(LocalTimes::read(&st.catalog, d, r, 0).ts),
    )
    .unwrap_or(false)
}

/// Line under a conversation whose participants are listed only in part (at most
/// [`PARTICIPANTS_MAX`] names per role, as in the conversation list).
fn participants_note(info: &serde_json::Value, opts: &Options) -> Option<Block> {
    let n = match info["participantCount"].as_i64() {
        Some(n) if n > PARTICIPANTS_MAX => n.to_string(),
        // Older case files do not count them.
        None if info["participants"]
            .as_str()
            .is_some_and(|p| p.matches(", ").count() as i64 + 1 >= PARTICIPANTS_MAX) =>
        {
            format!("≥ {PARTICIPANTS_MAX}")
        }
        _ => return None,
    };
    Some(Block::Detail(opts.tr(
        "{n} participants; at most {max} per role (sender, recipient) are listed",
        &[("n", &n), ("max", &PARTICIPANTS_MAX)],
    )))
}

const PARTICIPANTS_MAX: i64 = 50;
/// Thumbnails per record.
const THUMBS_MAX: usize = 4;

/// Conversation of a message: description and thread.
type ConversationKey = (String, String);

/// Report order of a record: with time first (ascending), then without time; by ID within.
type OrderKey = (bool, i64, i64);

fn order_key(id: i64, ts: Option<i64>) -> OrderKey {
    (ts.is_none(), ts.unwrap_or(0), id)
}

/// Records of one description carrying a tag: how many, and the first `limit` in report order.
#[derive(Default)]
struct Tagged {
    count: usize,
    /// At most `limit` keys; the largest on top, so it is the one to drop.
    first: std::collections::BinaryHeap<OrderKey>,
}

/// The records carrying `tag`, per description, in one pass. Driven from the tag's assignments
/// (index `tag_links_tag_target`) and joined to the records via their key: a filter
/// `record_key IN (…)` per section made SQLite scan the whole case for every section (a tag on
/// a million records: minutes).
fn tagged_records(
    c: &Connection,
    tag: i64,
    limit: usize,
) -> Result<std::collections::HashMap<String, Tagged>, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let mut s = c
        .prepare(
            "SELECT a.id, a.description_id, a.ts FROM notes.tag_links tl \
             CROSS JOIN artifacts a ON a.record_key = substr(tl.target, 3) \
             WHERE tl.tag_id = ?1 AND substr(tl.target, 1, 2) = 'r:'",
        )
        .map_err(e)?;
    let mut rows = s.query([tag]).map_err(e)?;
    let mut out: std::collections::HashMap<String, Tagged> = Default::default();
    while let Some(r) = rows.next().map_err(e)? {
        let id: i64 = r.get(0).map_err(e)?;
        let ts: Option<i64> = r.get(2).map_err(e)?;
        let desc = match r.get_ref(1).map_err(e)? {
            rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t),
            _ => std::borrow::Cow::Borrowed(""),
        };
        let t = match out.get_mut(desc.as_ref()) {
            Some(t) => t,
            None => out.entry(desc.into_owned()).or_default(),
        };
        t.count += 1;
        let key = order_key(id, ts);
        if t.first.len() < limit {
            t.first.push(key);
        } else if t.first.peek().is_some_and(|top| key < *top) {
            t.first.pop();
            t.first.push(key);
        }
    }
    Ok(out)
}

/// Records carrying `tag` per description (outline of the report and its preview).
pub fn tag_outline(c: &Connection, tag: i64) -> Result<Vec<(String, i64)>, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let mut s = c
        .prepare(
            "SELECT a.description_id, count(*) FROM notes.tag_links tl \
             CROSS JOIN artifacts a ON a.record_key = substr(tl.target, 3) \
             WHERE tl.tag_id = ?1 AND substr(tl.target, 1, 2) = 'r:' GROUP BY 1",
        )
        .map_err(e)?;
    s.query_map([tag], |r| {
        Ok((crate::api::text_lossy(r, 0).unwrap_or_default(), r.get(1)?))
    })
    .map_err(e)?
    .collect::<Result<_, _>>()
    .map_err(e)
}

/// A comment of the examiner on a reported tag assignment.
struct Comment {
    author: String,
    at: i64,
    text: String,
}

/// The comments with `tag` on `targets` (ADR 0046: a comment hangs on one tag assignment), per
/// target in the order they were written. Batched: one query per 1,000 targets.
fn comments_of(
    c: &Connection,
    tag: i64,
    targets: &[String],
) -> Result<std::collections::HashMap<String, Vec<Comment>>, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let mut out: std::collections::HashMap<String, Vec<Comment>> = Default::default();
    if targets.is_empty() {
        return Ok(out);
    }
    let mut s = c
        .prepare(
            "SELECT target, author, created_at, text FROM notes.notes \
             WHERE tag_id = ?1 AND target IN (SELECT value FROM json_each(?2)) ORDER BY created_at, id",
        )
        .map_err(e)?;
    for chunk in targets.chunks(1000) {
        let list = serde_json::to_string(chunk).map_err(|x| x.to_string())?;
        let rows = s
            .query_map(rusqlite::params![tag, list], |r| {
                Ok((
                    crate::api::text_lossy(r, 0).unwrap_or_default(),
                    Comment {
                        author: crate::api::text_lossy(r, 1).unwrap_or_default(),
                        at: r.get(2)?,
                        text: crate::api::text_lossy(r, 3).unwrap_or_default(),
                    },
                ))
            })
            .map_err(e)?;
        for row in rows {
            let (target, comment) = row.map_err(e)?;
            out.entry(target).or_default().push(comment);
        }
    }
    Ok(out)
}

/// The comments on one target as annotation blocks.
fn comment_blocks(comments: Option<&Vec<Comment>>, opts: &Options, blocks: &mut Vec<Block>) {
    for n in comments.into_iter().flatten() {
        blocks.push(Block::Note {
            head: opts.tr(
                "Examiner comment (annotation, not evidence) · {author} · {when}",
                &[("author", &n.author), ("when", &time::iso_from_ms(n.at))],
            ),
            text: n.text.clone(),
        });
    }
}

/// Display name of a tag in the report: the built-in tags (comments, bookmarks; also their
/// names in older sidecars) in the report language, every other tag as the examiner named it.
fn tag_display(name: &str, opts: &Options) -> String {
    match name.trim().to_lowercase().as_str() {
        "comment" | "kommentar" => opts.tr("Comment", &[]),
        "bookmarks" | "bookmark" | "lesezeichen" => opts.tr("Bookmarks", &[]),
        _ => name.to_string(),
    }
}

/// Text of a field of a record (string as is, other JSON values as JSON, missing: empty).
fn field_text(v: &serde_json::Value, f: &str) -> String {
    match v.get(f) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(x) => x.to_string(),
    }
}

pub fn build(
    c: &Connection,
    st: &AppState,
    author: &str,
    tag_ids: &[i64],
    opts: &Options,
) -> Result<Doc, String> {
    let provenance = opts.provenance;
    let limit = opts.limit.max(1);
    let mode = |cat: &str| opts.display.get(cat).copied().unwrap_or(Display::List);
    let e = |e: rusqlite::Error| e.to_string();
    // Empty values (e.g. no image hash for a folder or archive source) count as missing.
    let meta = |k: &str| crate::api::meta_value(c, k).filter(|v| !v.is_empty());
    let case = match &st.fall {
        Some(f) => f.manifest.name.clone(),
        None => st
            .case_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "case.db".into()),
    };
    let mut blocks = vec![
        Block::Title(opts.tr("Report – {case}", &[("case", &case)])),
        Block::Meta(opts.tr(
            "Created {when} · {author}",
            &[("when", &time::iso_from_ms(time::now_ms())), ("author", &author)],
        )),
        Block::Meta(opts.tr(
            "Case file SHA-256 {sha} · Image hash {image} · Engine {engine} · Catalog {catalog}",
            &[
                (
                    "sha",
                    &st.hash
                        .wait()
                        .map_err(|e| format!("Hash of the case file: {e}"))?,
                ),
                ("image", &meta("image_hash").unwrap_or_else(|| "–".into())),
                ("engine", &meta("engine_version").unwrap_or_else(|| "–".into())),
                ("catalog", &meta("catalog_commit").unwrap_or_else(|| "–".into())),
            ],
        )),
    ];
    // A case with exhibits: the case index is not evidence; name the case file of every exhibit.
    if let Some(sources) = meta("sources")
        .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
        .and_then(|v| v.as_array().cloned())
    {
        for src in sources {
            let field = |k: &str| {
                src[k]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("–")
                    .to_string()
            };
            blocks.push(Block::Meta(opts.tr(
                "Exhibit {id} ({name}): case file SHA-256 {sha} · Engine {engine} · Catalog {catalog}",
                &[
                    ("id", &field("prefix")),
                    ("name", &field("name")),
                    ("sha", &field("caseSha256")),
                    ("engine", &field("engineVersion")),
                    ("catalog", &field("catalogCommit")),
                ],
            )));
        }
    }
    blocks.push(Block::Meta(opts.tr(
        "Generated with FLOW {version} · at most {limit} entries per section",
        &[("version", &env!("CARGO_PKG_VERSION")), ("limit", &limit)],
    )));
    if !provenance {
        blocks.push(Block::Meta(opts.tr(
            "Source details per entry not included (report option).",
            &[],
        )));
    }
    if !opts.comments {
        blocks.push(Block::Meta(opts.tr(
            "Comments of the examiner not included (report option).",
            &[],
        )));
    }
    blocks.push(Block::Meta(opts.tr(
        "Tags and comments are annotations by the examiner, not part of the evidence. Times in UTC.",
        &[],
    )));
    blocks.push(Block::Meta(opts.tr(
        "Exception: times marked “local time, zone unknown” are wall-clock times as recorded in the source; they are not converted and not UTC.",
        &[],
    )));
    blocks.push(Block::Space);
    verification_blocks(st, opts, &mut blocks);
    let mut names = vec![];
    for tag in tag_ids {
        let name: String = c
            .query_row("SELECT name FROM notes.tags WHERE id = ?1", [tag], |r| {
                r.get(0)
            })
            .map_err(e)?;
        names.push(name.clone());
        blocks.push(Block::Heading(
            opts.tr("Tag: {name}", &[("name", &tag_display(&name, opts))]),
        ));

        // Conversations (target `t:<description>|<thread>`)
        let mut s = c.prepare("SELECT target FROM notes.tag_links WHERE tag_id = ?1 AND target LIKE 't:%' ORDER BY target").map_err(e)?;
        let threads: Vec<String> = s
            .query_map([tag], |r| r.get(0))
            .map_err(e)?
            .collect::<Result<_, _>>()
            .map_err(e)?;
        let thread_comments = if opts.comments {
            comments_of(c, *tag, &threads)?
        } else {
            Default::default()
        };
        if !threads.is_empty() {
            blocks.push(Block::Sub(
                opts.tr("Conversations ({n})", &[("n", &threads.len())]),
            ));
            for t in &threads {
                let key = t.trim_start_matches("t:");
                let (d, thread) = key.split_once('|').unwrap_or((key, ""));
                let info = crate::api::thread_one(c, st, d, thread).ok();
                let mut p = crate::query::Params::new();
                p.insert("thread".into(), key.to_string());
                let w = crate::query::artifact_where(&p, &st.catalog, crate::query::ALL);
                let title = st
                    .catalog
                    .get(d)
                    .map(|x| x.title())
                    .unwrap_or_else(|| d.to_string());
                let last = info
                    .as_ref()
                    .and_then(|i| i["lastActivity"].as_i64())
                    .map(|ms| {
                        let local = LocalTimes {
                            ts: last_is_local(c, st, d, &w),
                            ..Default::default()
                        };
                        record_time(Some(ms), &local, opts)
                    })
                    .unwrap_or_else(|| "–".into());
                let n = info
                    .as_ref()
                    .and_then(|i| i["messageCount"].as_i64())
                    .unwrap_or(0);
                let parts = info
                    .as_ref()
                    .and_then(|i| i["participants"].as_str().map(str::to_string))
                    .unwrap_or_default();
                blocks.push(Block::Item(format!(
                    "{} · {} · {}",
                    if thread.is_empty() {
                        opts.tr("(no conversation)", &[])
                    } else {
                        opts.val(thread)
                    },
                    opts.val(&title),
                    opts.val(&parts)
                )));
                match &info {
                    Some(i) => {
                        blocks.push(Block::Detail(opts.tr(
                            "{n} messages · last activity {last}",
                            &[("n", &n), ("last", &last)],
                        )));
                        blocks.extend(participants_note(i, opts));
                    }
                    None => blocks.push(Block::Detail(opts.tr(
                        "This conversation is not in the case file or could not be read; its messages and participants are missing here.",
                        &[],
                    ))),
                }
                comment_blocks(thread_comments.get(t), opts, &mut blocks);
                let cat = st
                    .catalog
                    .get(d)
                    .map(|x| x.category().to_string())
                    .unwrap_or_default();
                if mode(&cat) == Display::Chat
                    && let Some(chat) = st.catalog.get(d).and_then(|x| x.chat())
                {
                    let total: i64 = c
                        .query_row(
                            &format!("SELECT count(*) FROM artifacts a WHERE {}", w.sql()),
                            rusqlite::params_from_iter(w.values.iter()),
                            |r| r.get(0),
                        )
                        .map_err(e)?;
                    let mut sm = c
                        .prepare(&format!(
                            "SELECT a.ts / 1000000, a.data, a.source_ref, {} FROM {} WHERE {} ORDER BY a.ts IS NULL, a.ts, a.id LIMIT {limit}",
                            crate::api::local_time_cols(c),
                            crate::api::FROM,
                            w.sql()
                        ))
                        .map_err(e)?;
                    let msgs: Vec<(Option<i64>, String, String, LocalTimes)> = sm
                        .query_map(rusqlite::params_from_iter(w.values.iter()), |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                crate::api::text_lossy(r, 2).unwrap_or_default(),
                                LocalTimes::read(&st.catalog, d, r, 3),
                            ))
                        })
                        .map_err(e)?
                        .collect::<Result<_, _>>()
                        .map_err(e)?;
                    for (ts, data, source_ref, local) in msgs {
                        let mut v: serde_json::Value =
                            serde_json::from_str(&data).unwrap_or_default();
                        local.strip(&mut v);
                        let mut b = bubble(chat, &v, &record_time(ts, &local, opts), opts);
                        mark_deleted(&mut b, &source_ref, opts);
                        blocks.push(b);
                    }
                    if total as usize > limit {
                        blocks.push(Block::Detail(opts.tr(
                            "… {n} more messages not in the report (limit {limit})",
                            &[("n", &(total as usize - limit)), ("limit", &limit)],
                        )));
                    }
                }
                if provenance {
                    let path = info
                        .as_ref()
                        .and_then(|i| i["path"].as_str().map(str::to_string))
                        .unwrap_or_default();
                    let sha = info
                        .as_ref()
                        .and_then(|i| i["sourceSha256"].as_str().map(str::to_string))
                        .unwrap_or_default();
                    let hash: HashNote = c
                        .query_row(
                            &format!(
                                "SELECT {} FROM source_files s WHERE s.path = ?1 AND s.sha256 = ?2 LIMIT 1",
                                HashNote::cols(c)
                            ),
                            [&path, &sha],
                            |r| HashNote::read(r, 0),
                        )
                        .optional()
                        .map_err(e)?
                        .unwrap_or_default();
                    let path = HashNote::path(&path, &sha, opts);
                    let sha = hash.print(&sha, opts);
                    blocks.push(Block::Detail(opts.tr(
                        "Source: {path} · SHA-256 {sha} · Description {d}",
                        &[("path", &path), ("sha", &sha), ("d", &d)],
                    )));
                }
            }
        }

        // Individual artifacts per group › category. The tagged records are collected once
        // per tag (counts per description and the first `limit` of each in report order); only
        // the rows a section shows are read with their data: a tag on a million records would
        // otherwise load GBs for a report that shows at most `limit` per section.
        let tagged = tagged_records(c, *tag, limit)?;
        let order = |g: &str| {
            catalog::GROUPS
                .iter()
                .position(|x| x.key == g)
                .unwrap_or(usize::MAX)
        };
        // Section (group order, category, group) → its descriptions and number of records.
        let mut sections: std::collections::BTreeMap<
            (usize, String, String),
            (Vec<String>, usize),
        > = Default::default();
        for (d, t) in &tagged {
            let entry = st.catalog.get(d);
            let group = entry.map(|x| x.group()).unwrap_or("other").to_string();
            let category = entry
                .map(|x| x.category().to_string())
                .unwrap_or_else(|| "other".into());
            let sec = sections
                .entry((order(&group), category, group))
                .or_default();
            sec.0.push(d.clone());
            sec.1 += t.count;
        }
        let empty = sections.is_empty();
        let mut rows_of = c
            .prepare(&format!(
                "SELECT a.id, a.description_id, a.ts / 1000000, a.data, s.path, s.sha256, a.source_ref, a.error, a.record_key, a.time_raw, {}, {} FROM artifacts a \
                 JOIN source_files s ON s.id = a.source_file_id \
                 WHERE a.id IN (SELECT value FROM json_each(?1)) \
                 ORDER BY a.ts IS NULL, a.ts, a.id",
                crate::api::local_time_cols(c),
                HashNote::cols(c),
            ))
            .map_err(e)?;
        for ((_, category, group), (descs, section_total)) in &sections {
            blocks.push(Block::Sub(format!(
                "{} › {} ({section_total})",
                opts.tr(group_label(group), &[]),
                opts.tr(category_label(category), &[])
            )));
            let mut keys: Vec<OrderKey> = descs
                .iter()
                .filter_map(|d| tagged.get(d))
                .flat_map(|t| t.first.iter().copied())
                .collect();
            keys.sort_unstable();
            keys.truncate(limit);
            let ids: Vec<i64> = keys.iter().map(|k| k.2).collect();
            let list = serde_json::to_string(&ids).map_err(|x| x.to_string())?;
            let rows: Vec<Entry> = rows_of
                .query_map([list], |r| {
                    let d = crate::api::text_lossy(r, 1).unwrap_or_default();
                    let data = crate::api::text_lossy(r, 3).unwrap_or_default();
                    let local = LocalTimes::read(&st.catalog, &d, r, 10);
                    let mut data = serde_json::from_str(&data).unwrap_or(serde_json::Value::Null);
                    local.strip(&mut data);
                    Ok(Entry {
                        id: r.get(0)?,
                        desc_id: d,
                        ts: r.get(2)?,
                        data,
                        path: r.get(4)?,
                        sha256: r.get(5)?,
                        source_ref: r.get(6)?,
                        error: r.get(7)?,
                        record_key: r.get(8)?,
                        time_raw: crate::api::text_lossy(r, 9),
                        local,
                        hash: HashNote::read(r, 13)?,
                    })
                })
                .map_err(e)?
                .collect::<Result<_, _>>()
                .map_err(e)?;
            let comments = if opts.comments {
                let targets: Vec<String> = rows
                    .iter()
                    .map(|r| flown6_case::notes::record_target(&r.record_key))
                    .collect();
                comments_of(c, *tag, &targets)?
            } else {
                Default::default()
            };
            // Chat history: individually tagged messages grouped by their conversation (in the
            // order of its first message), each group under a line naming the conversation.
            let display = mode(category);
            let mut groups: Vec<(Option<ConversationKey>, Vec<usize>)> = vec![];
            let mut group_of: std::collections::HashMap<ConversationKey, usize> =
                Default::default();
            for (i, r) in rows.iter().enumerate() {
                let chat = st.catalog.get(&r.desc_id).and_then(|d| d.chat());
                match chat.filter(|_| display == Display::Chat) {
                    Some(chat) => {
                        let k = (r.desc_id.clone(), field_text(&r.data, &chat.thread));
                        match group_of.get(&k) {
                            Some(&g) => groups[g].1.push(i),
                            None => {
                                group_of.insert(k.clone(), groups.len());
                                groups.push((Some(k), vec![i]));
                            }
                        }
                    }
                    None => groups.push((None, vec![i])),
                }
            }
            for (conversation, members) in &groups {
                if let Some((d, thread)) = conversation {
                    blocks.extend(conversation_line(
                        c,
                        st,
                        d,
                        thread,
                        members.iter().map(|i| &rows[*i]),
                        opts,
                    ));
                }
                for r in members.iter().map(|i| &rows[*i]) {
                    entry_blocks(c, st, r, display, opts, &mut blocks)?;
                    comment_blocks(
                        comments.get(&flown6_case::notes::record_target(&r.record_key)),
                        opts,
                        &mut blocks,
                    );
                    if provenance {
                        provenance_block(st, r, opts, &mut blocks);
                    }
                }
            }
            if *section_total > limit {
                blocks.push(Block::Detail(opts.tr(
                    "… {n} more not in the report (limit {limit} per section)",
                    &[("n", &(section_total - limit)), ("limit", &limit)],
                )));
            }
        }
        if empty
            && blocks
                .last()
                .is_some_and(|b| matches!(b, Block::Heading(_)))
        {
            blocks.push(Block::Detail(opts.tr("No artifacts with this tag.", &[])));
        }
        let absent: i64 = c
            .query_row(
                "SELECT count(*) FROM notes.tag_links tl WHERE tl.tag_id = ?1 AND substr(tl.target, 1, 2) = 'r:' \
                 AND NOT EXISTS (SELECT 1 FROM artifacts a WHERE a.record_key = substr(tl.target, 3))",
                [tag],
                |r| r.get(0),
            )
            .map_err(e)?;
        if absent > 0 {
            blocks.push(Block::Detail(opts.tr(
                "{n} records with this tag are not in this case file and are missing in the report.",
                &[("n", &absent)],
            )));
        }
        blocks.push(Block::Space);
    }
    Ok(Doc {
        title: names.join(", "),
        blocks,
        footer: opts.tr("Page {page} of {total}", &[]),
        uncovered_note: opts.tr(UNCOVERED_NOTE, &[]),
    })
}

/// Line naming the conversation of individually tagged messages: its ID, the app and the
/// participants. From the conversation index where the case has one (derived tables); else the
/// senders and recipients of the tagged messages. A second line if participants are left out.
fn conversation_line<'a>(
    c: &Connection,
    st: &AppState,
    d: &str,
    thread: &str,
    messages: impl Iterator<Item = &'a Entry>,
    opts: &Options,
) -> Vec<Block> {
    let title = st
        .catalog
        .get(d)
        .map(|x| x.title())
        .unwrap_or_else(|| d.to_string());
    let info = st
        .catalog
        .derived
        .then(|| crate::api::thread_one(c, st, d, thread).ok())
        .flatten();
    let indexed = info
        .as_ref()
        .and_then(|i| i["participants"].as_str().map(str::to_string))
        .filter(|p| !p.is_empty());
    let participants = indexed.unwrap_or_else(|| {
        let chat = st.catalog.get(d).and_then(|x| x.chat());
        let mut seen: Vec<String> = vec![];
        for m in messages {
            let Some(chat) = chat else { break };
            let fields = std::iter::once(chat.sender.as_str()).chain(chat.recipient.as_deref());
            for f in fields {
                let v = field_text(&m.data, f);
                if !v.is_empty() && !seen.contains(&v) {
                    seen.push(v);
                }
            }
        }
        seen.join(", ")
    });
    let line = opts.tr(
        "Conversation {thread} · {app} · {participants}",
        &[
            (
                "thread",
                &if thread.is_empty() {
                    opts.tr("(no conversation)", &[])
                } else {
                    thread.to_string()
                },
            ),
            ("app", &title),
            (
                "participants",
                &if participants.is_empty() {
                    "–".to_string()
                } else {
                    participants
                },
            ),
        ],
    );
    let note = info.and_then(|i| participants_note(&i, opts));
    std::iter::once(Block::Item(line)).chain(note).collect()
}

/// The record itself: deleted mark, chat bubble or time/type line with summary, thumbnails.
fn entry_blocks(
    c: &Connection,
    st: &AppState,
    r: &Entry,
    display: Display,
    opts: &Options,
    blocks: &mut Vec<Block>,
) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    let desc = st.catalog.get(&r.desc_id);
    let when = record_time(r.ts, &r.local, opts);
    let title = desc.map(|d| d.title()).unwrap_or_else(|| r.desc_id.clone());
    let chat = desc.and_then(|d| d.chat());
    // Recovered from an earlier state of the source (Q3 of the canonical data layer): visible in
    // every presentation, also without the source details (a chat bubble carries it in its head).
    if flown6_case::is_deleted(&r.source_ref) && !(display == Display::Chat && chat.is_some()) {
        blocks.push(Block::Detail(opts.tr(
            "Deleted (recovered from an earlier state of the source)",
            &[],
        )));
    }
    if display == Display::Chat
        && let Some(chat) = chat
    {
        let mut b = bubble(chat, &r.data, &when, opts);
        mark_deleted(&mut b, &r.source_ref, opts);
        blocks.push(b);
    } else {
        blocks.push(Block::Item(format!(
            "{} · {}",
            opts.val(&when),
            opts.val(&title)
        )));
        let summary = catalog::summary(desc, &r.data);
        if !summary.is_empty() {
            blocks.push(Block::Detail(summary.replace('\n', " ")));
        }
    }
    if display == Display::Thumbs {
        const THUMBS: &str = "FROM artifact_media am JOIN media m ON m.sha256 = am.media_sha256 \
             WHERE am.artifact_id = ?1 AND m.thumb IS NOT NULL";
        let mut st2 = c
            .prepare_cached(&format!(
                "SELECT m.thumb, m.sha256, m.md5 {THUMBS} ORDER BY am.rowid LIMIT {THUMBS_MAX}"
            ))
            .map_err(e)?;
        let thumbs: Vec<(Vec<u8>, String, String)> = st2
            .query_map([r.id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))
            .map_err(e)?
            .collect::<Result<_, _>>()
            .map_err(e)?;
        let shown = thumbs.len();
        for (jpeg, sha, md5) in thumbs {
            if st.blocked(&sha, Some(&md5)) {
                blocks.push(Block::Detail(opts.tr(
                    "Image blocked (hash set/list) · SHA-256 {sha}",
                    &[("sha", &sha)],
                )));
                continue;
            }
            if let Some((w, h, comp)) = jpeg_info(&jpeg) {
                blocks.push(Block::Image(Image {
                    jpeg,
                    width: w,
                    height: h,
                    components: comp,
                    caption: opts.tr("Thumbnail · SHA-256 {sha}", &[("sha", &sha)]),
                }));
            }
        }
        if shown == THUMBS_MAX {
            let all: i64 = c
                .query_row(&format!("SELECT count(*) {THUMBS}"), [r.id], |x| x.get(0))
                .map_err(e)?;
            let more = all - shown as i64;
            if more > 0 {
                blocks.push(Block::Detail(opts.tr(
                    "… {n} more images of this record not in the report (limit {limit} per record)",
                    &[("n", &more), ("limit", &THUMBS_MAX)],
                )));
            }
        }
    }
    Ok(())
}

/// Source details of a record: path, hashes, reference, key, description; raw time, seed and
/// conversion error where present.
fn provenance_block(st: &AppState, r: &Entry, opts: &Options, blocks: &mut Vec<Block>) {
    let desc = st.catalog.get(&r.desc_id);
    let seed = if desc.is_some_and(|d| d.local) {
        format!(
            " · {}",
            opts.tr(
                "Local description (FLOW Identify), not from the official catalog",
                &[]
            )
        )
    } else if desc.is_some_and(|d| d.is_seed()) {
        format!(
            " · {}",
            opts.tr("Seed: not verified against real data", &[])
        )
    } else {
        String::new()
    };
    let error = r
        .error
        .as_ref()
        .map(|e| format!(" · {}", opts.tr("Conversion error: {e}", &[("e", e)])))
        .unwrap_or_default();
    let raw = r
        .time_raw
        .as_ref()
        .filter(|t| !t.is_empty() && t.as_str() != "{}")
        .map(|t| format!(" · {}", opts.tr("Raw time {raw}", &[("raw", t)])))
        .unwrap_or_default();
    blocks.push(Block::Detail(format!(
        "{}{raw}{seed}{error}",
        opts.tr(
            "Source: {path} · SHA-256 {sha} · Ref {ref} · Artifact #{id} · Key {key} · Description {desc} v{version} (SHA-256 {descsha})",
            &[
                ("path", &HashNote::path(&r.path, &r.sha256, opts)),
                ("sha", &r.hash.print(&r.sha256, opts)),
                ("ref", &r.source_ref),
                ("id", &r.id),
                ("key", &r.record_key),
                ("desc", &r.desc_id),
                ("version", &desc.map(|d| d.version).unwrap_or(0)),
                ("descsha", &desc.map(|d| d.sha256.as_str()).unwrap_or("–")),
            ],
        )
    )));
}

/// Section "Verification on the device" (ADR 0024): sessions completed or recorded as not
/// possible, with result and deviations. Notes are not included in the report.
fn verification_blocks(st: &AppState, opts: &Options, blocks: &mut Vec<Block>) {
    use flown6_case::verification::Outcome;
    use flown6_case::verification::store::Status;
    let sessions = match flown6_case::notes::read_shared(&st.notes, |n| n.verification_sessions()) {
        Ok(s) => s,
        // A missing section would read as "no verification took place".
        Err(_) => {
            blocks.push(Block::Detail(opts.tr(
                "The verification on the device could not be read; it is missing in this report.",
                &[],
            )));
            blocks.push(Block::Space);
            return;
        }
    };
    let closed: Vec<_> = sessions
        .iter()
        .filter(|s| s.status != Status::Open)
        .collect();
    if closed.is_empty() {
        return;
    }
    blocks.push(Block::Heading(opts.tr("Verification on the device", &[])));
    for s in closed {
        let source = if s.source.is_empty() {
            String::new()
        } else {
            format!("{}: ", opts.tr("Source {source}", &[("source", &s.source)]))
        };
        let at = time::iso_from_ms(s.finished_at.unwrap_or(s.created_at));
        if s.status == Status::NotPossible {
            blocks.push(Block::Item(format!(
                "{source}{}",
                opts.tr(
                    "not possible – {reason} ({at}, {author})",
                    &[
                        ("reason", &s.reason.as_deref().unwrap_or("–")),
                        ("at", &at),
                        ("author", &s.author)
                    ],
                )
            )));
            continue;
        }
        let answered: Vec<_> = s
            .results
            .iter()
            .filter(|r| !r.check_id.starts_with("missing:"))
            .collect();
        let count = |o: Outcome| answered.iter().filter(|r| r.outcome == o).count();
        blocks.push(Block::Item(format!(
            "{source}{}",
            opts.tr(
                "{platform} {os}, completed {at} by {author}: {n} checks, {ok} OK, {dev} deviations, {nc} not checkable",
                &[
                    ("platform", &s.platform.as_deref().unwrap_or("–")),
                    ("os", &s.os_version.as_deref().unwrap_or("–")),
                    ("at", &at),
                    ("author", &s.author),
                    ("n", &answered.len()),
                    ("ok", &count(Outcome::Ok)),
                    ("dev", &count(Outcome::Deviation)),
                    ("nc", &count(Outcome::NotCheckable)),
                ],
            )
        )));
        for c in &s.plan {
            let Some(r) = s.result(&c.id) else { continue };
            if r.outcome != Outcome::Deviation {
                continue;
            }
            let what = c
                .description_id
                .as_deref()
                .map(|d| {
                    st.catalog
                        .get(d)
                        .map(|e| {
                            opts.tr(
                                "{title} ({d}, version {version})",
                                &[
                                    ("title", &e.title()),
                                    ("d", &d),
                                    ("version", &c.description_version.unwrap_or(0)),
                                ],
                            )
                        })
                        .unwrap_or_else(|| d.to_string())
                })
                .unwrap_or_else(|| "Apps".into());
            blocks.push(Block::Detail(opts.tr(
                "Deviation in {check}: {what} – {kind}",
                &[
                    ("check", &c.check.as_str()),
                    ("what", &what),
                    ("kind", &r.deviation.map(|d| d.as_str()).unwrap_or("other")),
                ],
            )));
        }
        for r in s
            .results
            .iter()
            .filter(|r| r.check_id.starts_with("missing:"))
        {
            blocks.push(Block::Detail(opts.tr(
                "Present on the device, not decoded: {app}",
                &[("app", &r.app_name.as_deref().unwrap_or("–"))],
            )));
        }
        blocks.push(Block::Detail(
            opts.tr("Submission {uuid}", &[("uuid", &s.uuid)]),
        ));
    }
    blocks.push(Block::Space);
}

/// Marks a chat bubble of a deleted (recovered) record in its head.
fn mark_deleted(b: &mut Block, source_ref: &str, opts: &Options) {
    if let Block::Bubble { head, .. } = b
        && flown6_case::is_deleted(source_ref)
    {
        head.push_str(&format!(" · {}", opts.tr("deleted", &[])));
    }
}

/// Message as a chat history entry: sender (or "outgoing"), time, text.
fn bubble(
    chat: &flown6_catalog::ChatView,
    v: &serde_json::Value,
    when: &str,
    opts: &Options,
) -> Block {
    let text = |f: &str| field_text(v, f);
    let outgoing = chat.direction.as_ref().is_some_and(|f| {
        matches!(v.get(f), Some(serde_json::Value::Bool(true)))
            || matches!(v.get(f), Some(serde_json::Value::Number(n)) if n.as_i64() == Some(1))
            || matches!(v.get(f), Some(serde_json::Value::String(s)) if matches!(s.to_lowercase().as_str(), "outgoing" | "out" | "sent" | "ausgehend" | "1" | "true" | "from_me"))
    });
    let sender = text(&chat.sender);
    let who = if outgoing && sender.is_empty() {
        opts.tr("outgoing", &[])
    } else {
        sender
    };
    let mut body = text(&chat.body);
    if let Some(m) = &chat.media {
        let a = text(m);
        if !a.is_empty() {
            body = if body.is_empty() {
                format!("[{}]", opts.tr("Attachment {a}", &[("a", &a)]))
            } else {
                format!("{body} [{}]", opts.tr("Attachment {a}", &[("a", &a)]))
            };
        }
    }
    Block::Bubble {
        outgoing,
        head: format!("{} · {}", opts.val(&who), opts.val(when)),
        text: if body.is_empty() {
            "–".into()
        } else {
            body.replace('\n', " ")
        },
    }
}

// ---------------------------------------------------------------- PDF

fn winansi(s: &str) -> Vec<u8> {
    s.chars()
        // Bidi isolates only steer the ordering; this writer has no bidi anyway.
        .filter(|c| !text::is_bidi_control(*c))
        .map(|ch| match ch {
            '€' => 0x80,
            '‚' => 0x82,
            '„' => 0x84,
            '…' => 0x85,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '–' => 0x96,
            '—' => 0x97,
            '→' | '›' => b'>',
            c if (c as u32) < 0x20 => b' ',
            c if (c as u32) <= 0xff => c as u8,
            _ => b'?',
        })
        .collect()
}

fn pdf_string(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![b'('];
    for &b in bytes {
        if matches!(b, b'(' | b')' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b')');
    out
}

/// Rough width estimate for Helvetica (average ≈ 0.5 em) for line wrapping.
fn wrap(text: &str, size: f32, width: f32) -> Vec<String> {
    let max = ((width / (size * 0.5)) as usize).max(8);
    let mut lines = vec![];
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > max {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        while line.chars().count() > max {
            let cut: String = line.chars().take(max).collect();
            let rest: String = line.chars().skip(max).collect();
            lines.push(cut);
            line = rest;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

struct Pages {
    pages: Vec<Vec<u8>>,
    cur: Vec<u8>,
    y: f32,
}

const W: f32 = 595.0;
const H: f32 = 842.0;
const M: f32 = 56.0;

struct Style {
    font: &'static str,
    size: f32,
    indent: f32,
    gray: f32,
    before: f32,
}

impl Pages {
    fn emit(&mut self, s: &Style, text: &str) {
        for (i, line) in wrap(text, s.size, W - 2.0 * M - s.indent)
            .iter()
            .enumerate()
        {
            let step = s.size * 1.35 + if i == 0 { s.before } else { 0.0 };
            if self.y - step < M {
                self.pages.push(std::mem::take(&mut self.cur));
                self.y = H - M;
            }
            self.y -= step;
            self.cur.extend_from_slice(
                format!(
                    "BT /{} {} Tf {} g {} {} Td ",
                    s.font,
                    s.size,
                    s.gray,
                    M + s.indent,
                    self.y
                )
                .as_bytes(),
            );
            self.cur.extend(pdf_string(&winansi(line)));
            self.cur.extend_from_slice(b" Tj ET\n");
        }
    }
}

/// PDF of the report in every script, with the fonts installed on this machine (ADR 0068).
/// Without a usable font (or if writing fails) the Helvetica writer produces the report, with
/// `?` for characters outside WinAnsi.
pub fn to_pdf(doc: &Doc) -> Vec<u8> {
    to_pdf_lang(doc, None)
}

/// Like [`to_pdf`]; `lang` is the UI language of the report (`ja`, `ko`, `zh-Hant`, …) and picks
/// the CJK fonts for Han characters (Japanese, Korean, Traditional or Simplified Chinese forms).
pub fn to_pdf_lang(doc: &Doc, lang: Option<&str>) -> Vec<u8> {
    to_pdf_report(doc, lang).0
}

/// Like [`to_pdf_lang`], also counting the characters no installed font covers (ADR 0068
/// addendum): the PDF names them in a warning line under the title, the caller reports them in
/// its result.
pub fn to_pdf_report(doc: &Doc, lang: Option<&str>) -> (Vec<u8>, Uncovered) {
    let mut book = pdf::FontBook::system()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match pdf::render_checked(doc, &mut book, pdf::Cjk::from_lang(lang)) {
        Ok(out) => out,
        Err(e) => {
            flown6_log::report_any!(e);
            flown6_log::warn!(crate::diag::codes::PDF_FONT_FALLBACK);
            let missing = winansi_uncovered(doc);
            let note = (missing.count > 0).then(|| missing.note(&doc.uncovered_note));
            (to_pdf_helvetica(doc, note.as_deref()), missing)
        }
    }
}

/// Characters the Helvetica writer prints as `?` (outside WinAnsi).
fn winansi_uncovered(doc: &Doc) -> Uncovered {
    let mut u = Uncovered::default();
    for t in doc.texts() {
        for c in t.chars().filter(|c| needs_glyph(*c)) {
            let mut buf = [0u8; 4];
            if c != '?' && winansi(c.encode_utf8(&mut buf)) == b"?" {
                u.add(c);
            }
        }
    }
    u
}

/// Fallback PDF writer: standard fonts Helvetica/Helvetica-Bold, WinAnsi encoding, no embedding.
/// `note`: warning line under the title (characters it cannot show).
fn to_pdf_helvetica(doc: &Doc, mut note: Option<&str>) -> Vec<u8> {
    let mut images: Vec<&Image> = vec![];
    let mut p = Pages {
        pages: vec![],
        cur: vec![],
        y: H - M,
    };
    for b in &doc.blocks {
        match b {
            Block::Title(t) => {
                p.emit(
                    &Style {
                        font: "F2",
                        size: 18.0,
                        indent: 0.0,
                        gray: 0.1,
                        before: 0.0,
                    },
                    t,
                );
                if let Some(n) = note.take() {
                    p.emit(
                        &Style {
                            font: "F2",
                            size: 9.0,
                            indent: 0.0,
                            gray: 0.1,
                            before: 6.0,
                        },
                        n,
                    );
                }
            }
            Block::Meta(t) => p.emit(
                &Style {
                    font: "F1",
                    size: 8.5,
                    indent: 0.0,
                    gray: 0.4,
                    before: 4.0,
                },
                t,
            ),
            Block::Heading(t) => p.emit(
                &Style {
                    font: "F2",
                    size: 13.0,
                    indent: 0.0,
                    gray: 0.1,
                    before: 10.0,
                },
                t,
            ),
            Block::Sub(t) => p.emit(
                &Style {
                    font: "F2",
                    size: 10.5,
                    indent: 0.0,
                    gray: 0.25,
                    before: 6.0,
                },
                t,
            ),
            Block::Item(t) => p.emit(
                &Style {
                    font: "F1",
                    size: 9.5,
                    indent: 8.0,
                    gray: 0.1,
                    before: 3.0,
                },
                t,
            ),
            Block::Detail(t) => p.emit(
                &Style {
                    font: "F1",
                    size: 8.0,
                    indent: 16.0,
                    gray: 0.45,
                    before: 0.0,
                },
                t,
            ),
            Block::Bubble {
                outgoing,
                head,
                text,
            } => {
                let indent = if *outgoing { 150.0 } else { 8.0 };
                p.emit(
                    &Style {
                        font: "F2",
                        size: 8.0,
                        indent,
                        gray: 0.4,
                        before: 4.0,
                    },
                    head,
                );
                p.emit(
                    &Style {
                        font: "F1",
                        size: 9.5,
                        indent,
                        gray: 0.1,
                        before: 0.0,
                    },
                    text,
                );
            }
            Block::Image(img) => {
                // At most 150 × 110 pt, aspect ratio preserved.
                let scale = (150.0 / img.width as f32)
                    .min(110.0 / img.height as f32)
                    .min(1.0);
                let (w, h) = (img.width as f32 * scale, img.height as f32 * scale);
                if p.y - h - 4.0 < M {
                    p.pages.push(std::mem::take(&mut p.cur));
                    p.y = H - M;
                }
                p.y -= h + 4.0;
                let n = images.len();
                images.push(img);
                p.cur.extend_from_slice(
                    format!("q {w} 0 0 {h} {} {} cm /Im{n} Do Q\n", M + 16.0, p.y).as_bytes(),
                );
                p.emit(
                    &Style {
                        font: "F1",
                        size: 7.5,
                        indent: 16.0,
                        gray: 0.45,
                        before: 0.0,
                    },
                    &img.caption,
                );
            }
            Block::Note { head, text } => {
                p.emit(
                    &Style {
                        font: "F2",
                        size: 8.0,
                        indent: 24.0,
                        gray: 0.3,
                        before: 3.0,
                    },
                    head,
                );
                for line in text.lines() {
                    p.emit(
                        &Style {
                            font: "F1",
                            size: 9.0,
                            indent: 24.0,
                            gray: 0.15,
                            before: 0.0,
                        },
                        line,
                    );
                }
            }
            Block::Space => p.y -= 8.0,
        }
    }
    let Pages { mut pages, cur, .. } = p;
    pages.push(cur);

    let total = pages.len();
    let mut objects: Vec<Vec<u8>> = vec![];
    // 1 catalog, 2 page tree, 3/4 fonts, then per page: page + content.
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids: Vec<String> = (0..total).map(|i| format!("{} 0 R", 5 + i * 2)).collect();
    objects.push(
        format!(
            "<< /Type /Pages /Count {total} /Kids [{}] >>",
            kids.join(" ")
        )
        .into_bytes(),
    );
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    // Images come after the pages: object 5 + 2·pages + i.
    let first_image = 5 + total * 2;
    let xobjects: String = (0..images.len())
        .map(|i| format!("/Im{i} {} 0 R ", first_image + i))
        .collect();
    let xobject_dict = if images.is_empty() {
        String::new()
    } else {
        format!(" /XObject << {xobjects}>>")
    };
    for (i, mut content) in pages.into_iter().enumerate() {
        let footer = doc
            .footer
            .replace("{page}", &(i + 1).to_string())
            .replace("{total}", &total.to_string());
        content.extend_from_slice(format!("BT /F1 8 Tf 0.5 g {} 30 Td ", W - M - 60.0).as_bytes());
        content.extend(pdf_string(&winansi(&footer)));
        content.extend_from_slice(b" Tj ET\n");
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {W} {H}] /Resources << /Font << /F1 3 0 R /F2 4 0 R >>{xobject_dict} >> /Contents {} 0 R >>",
                6 + i * 2
            )
            .into_bytes(),
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend(content);
        stream.extend_from_slice(b"\nendstream");
        objects.push(stream);
    }
    for img in &images {
        let cs = match img.components {
            1 => "/DeviceGray",
            4 => "/DeviceCMYK",
            _ => "/DeviceRGB",
        };
        let mut o = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {cs} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            img.width,
            img.height,
            img.jpeg.len()
        )
        .into_bytes();
        o.extend_from_slice(&img.jpeg);
        o.extend_from_slice(b"\nendstream");
        objects.push(o);
    }
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = vec![];
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(obj);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

// ---------------------------------------------------------------- DOCX

fn xml_escape(s: &str) -> String {
    s.chars()
        // Besides control characters, XML 1.0 also forbids U+FFFE and U+FFFF; Word does not open
        // a document containing such a character.
        .filter(|c| {
            (*c == '\t' || *c == '\n' || *c == '\r' || (*c as u32) >= 0x20)
                && !matches!(*c, '\u{fffe}' | '\u{ffff}')
        })
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Paragraph of the DOCX report. A paragraph whose text starts right to left (first strong
/// character, as in the PDF) gets the right-to-left paragraph direction (`w:bidi`); Word then
/// orders it with the Unicode bidi algorithm, honouring the isolates around inserted values.
/// Without any right-to-left character the isolates serve no purpose and are left out.
fn para(
    text: &str,
    size_half_pt: u32,
    bold: bool,
    color: &str,
    indent_twips: u32,
    space_before: u32,
) -> String {
    let rtl_chars = text::has_rtl(text);
    let rtl = rtl_chars && paragraph_rtl(text);
    let text: std::borrow::Cow<str> = if rtl_chars {
        text.into()
    } else {
        text.chars()
            .filter(|c| !text::is_bidi_control(*c))
            .collect::<String>()
            .into()
    };
    format!(
        "<w:p><w:pPr>{}<w:spacing w:before=\"{space_before}\" w:after=\"40\"/><w:ind w:left=\"{indent_twips}\"/></w:pPr>\
         <w:r><w:rPr><w:rFonts w:ascii=\"Arial\" w:hAnsi=\"Arial\" w:cs=\"Arial\"/>{}<w:color w:val=\"{color}\"/><w:sz w:val=\"{size_half_pt}\"/><w:szCs w:val=\"{size_half_pt}\"/></w:rPr>\
         <w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        if rtl { "<w:bidi/>" } else { "" },
        if bold { "<w:b/><w:bCs/>" } else { "" },
        xml_escape(&text)
    )
}

/// Direction of a paragraph from its first strong character (rules P2/P3 of the bidi algorithm;
/// the text inside isolates does not count).
fn paragraph_rtl(text: &str) -> bool {
    unicode_bidi::ParagraphBidiInfo::new(text, None)
        .paragraph_level
        .is_rtl()
}

/// Image in running text (DrawingML, inline), size in EMU.
fn drawing(rid: &str, n: usize, cx: u64, cy: u64, caption: &str) -> String {
    format!(
        "<w:p><w:pPr><w:ind w:left=\"320\"/></w:pPr><w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
         <wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:docPr id=\"{id}\" name=\"Image {id}\" descr=\"{alt}\"/>\
         <a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
         <pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:nvPicPr><pic:cNvPr id=\"{id}\" name=\"image{n}.jpeg\"/><pic:cNvPicPr/></pic:nvPicPr>\
         <pic:blipFill><a:blip r:embed=\"{rid}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
         <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic>\
         </a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>",
        id = n + 1,
        alt = xml_escape(caption),
    )
}

pub fn to_docx(doc: &Doc) -> Result<Vec<u8>, String> {
    let mut body = String::new();
    let mut media: Vec<&[u8]> = vec![];
    for b in &doc.blocks {
        body.push_str(&match b {
            Block::Bubble {
                outgoing,
                head,
                text,
            } => {
                let indent = if *outgoing { 2800 } else { 160 };
                format!(
                    "{}{}",
                    para(head, 15, true, "666666", indent, 80),
                    para(text, 19, false, "1A1A1A", indent, 0)
                )
            }
            Block::Image(img) => {
                // At most 5.3 × 3.9 cm (150 × 110 pt), 1 pt = 12 700 EMU.
                let scale = (150.0 / img.width as f64)
                    .min(110.0 / img.height as f64)
                    .min(1.0);
                let cx = (img.width as f64 * scale * 12_700.0) as u64;
                let cy = (img.height as f64 * scale * 12_700.0) as u64;
                media.push(&img.jpeg);
                let n = media.len();
                format!(
                    "{}{}",
                    drawing(&format!("rIdImg{n}"), n, cx, cy, &img.caption),
                    para(&img.caption, 15, false, "707070", 320, 0)
                )
            }
            Block::Title(t) => para(t, 36, true, "1A1A1A", 0, 0),
            Block::Meta(t) => para(t, 17, false, "666666", 0, 60),
            Block::Heading(t) => para(t, 26, true, "1A1A1A", 0, 240),
            Block::Sub(t) => para(t, 21, true, "404040", 0, 120),
            Block::Item(t) => para(t, 19, false, "1A1A1A", 160, 60),
            Block::Detail(t) => para(t, 16, false, "707070", 320, 0),
            Block::Note { head, text } => {
                let mut out = para(head, 15, true, "4D4D4D", 480, 60);
                for line in text.lines() {
                    out.push_str(&para(line, 18, false, "262626", 480, 0));
                }
                out
            }
            Block::Space => "<w:p/>".to_string(),
        });
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
         xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\"><w:body>{body}\
         <w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1134\" w:right=\"1134\" w:bottom=\"1134\" w:left=\"1134\"/></w:sectPr>\
         </w:body></w:document>"
    );
    let rels: String = (1..=media.len())
        .map(|n| format!("<Relationship Id=\"rIdImg{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{n}.jpeg\"/>"))
        .collect();
    let doc_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{rels}</Relationships>"
    );
    let files: [(&str, String); 4] = [
        (
            "[Content_Types].xml",
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
             <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
             <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
             <Default Extension=\"jpeg\" ContentType=\"image/jpeg\"/>\
             <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
             </Types>"
                .to_string(),
        ),
        (
            "_rels/.rels",
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
             <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
             </Relationships>"
                .to_string(),
        ),
        ("word/document.xml", document),
        ("word/_rels/document.xml.rels", doc_rels),
    ];
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, content) in files {
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        zip.write_all(content.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    for (i, jpeg) in media.iter().enumerate() {
        zip.start_file(format!("word/media/image{}.jpeg", i + 1), options)
            .map_err(|e| e.to_string())?;
        zip.write_all(jpeg).map_err(|e| e.to_string())?;
    }
    Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_and_docx_are_well_formed() {
        let doc = Doc {
            title: "t".into(),
            blocks: vec![
                Block::Title("Report – ä".into()),
                Block::Item("x (y) \\ z".into()),
                Block::Space,
                Block::Detail("d".repeat(500)),
                Block::Bubble {
                    outgoing: true,
                    head: "outgoing · 2026".into(),
                    text: "Hello".into(),
                },
                Block::Image(Image {
                    jpeg: jpeg(),
                    width: 8,
                    height: 6,
                    components: 3,
                    caption: "Thumbnail".into(),
                }),
            ],
            footer: "Page {page} of {total}".into(),
            uncovered_note: String::new(),
        };
        let pdf = to_pdf(&doc);
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pdf[pdf.len() - 16..].windows(5).any(|w| w == b"%%EOF"));
        assert!(pdf.windows(9).any(|w| w == b"DCTDecode"));
        let docx = to_docx(&doc).expect("docx");
        assert!(docx.starts_with(b"PK"));
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).expect("zip");
        assert!(z.by_name("word/media/image1.jpeg").is_ok());
        assert!(z.by_name("word/_rels/document.xml.rels").is_ok());
        assert_eq!(jpeg_info(&jpeg()), Some((8, 6, 3)));
    }

    #[test]
    fn labels_translate_and_fill_placeholders() {
        let mut opts = Options::default();
        assert_eq!(opts.tr("Tag: {name}", &[("name", &"A")]), "Tag: A");
        opts.labels.insert(
            "Page {page} of {total}".into(),
            "Seite {page} von {total}".into(),
        );
        opts.labels
            .insert("Conversations ({n})".into(), "Konversationen ({n})".into());
        assert_eq!(
            opts.tr("Conversations ({n})", &[("n", &3)]),
            "Konversationen (3)"
        );
        // Placeholders of the footer are filled per page by `to_pdf`.
        assert_eq!(
            opts.tr("Page {page} of {total}", &[]),
            "Seite {page} von {total}"
        );
    }

    /// Regression: the plural blocks of ru/pl/uk/ar labels were printed raw, so the reader did not
    /// learn how many records were left out.
    #[test]
    fn plural_labels_are_expanded_in_the_report_language() {
        let key = "… {n} more not in the report (limit {limit} per section)";
        let mut opts = Options {
            lang: Some("ru".into()),
            ..Options::default()
        };
        opts.labels.insert(
            key.into(),
            "… ещё {n, plural, one {# запись не вошла} few {# записи не вошли} many {# записей не вошли} other {# записи не вошли}} в отчёт (не более {limit} на раздел)".into(),
        );
        assert_eq!(
            opts.tr(key, &[("n", &1_199_995usize), ("limit", &5usize)]),
            "… ещё 1199995 записей не вошли в отчёт (не более 5 на раздел)"
        );
        assert_eq!(
            opts.tr(key, &[("n", &21usize), ("limit", &5usize)]),
            "… ещё 21 запись не вошла в отчёт (не более 5 на раздел)"
        );
        let key = "{n} messages · last activity {last}";
        let mut ar = Options {
            lang: Some("ar".into()),
            ..Options::default()
        };
        ar.labels.insert(
            key.into(),
            "{n, plural, zero {لا رسائل} one {رسالة واحدة} two {رسالتان} few {# رسائل} many {# رسالة} other {# رسالة}} · آخر نشاط {last}".into(),
        );
        let s = ar.tr(key, &[("n", &4i64), ("last", &"2026-03-05T10:05:00.000Z")]);
        assert!(!s.contains("plural") && s.contains('4'), "{s}");
    }

    /// Regression: in Arabic reports hashes and ISO times were split and reordered visually.
    #[test]
    fn values_keep_their_order_in_right_to_left_reports() {
        let key = "Created {when} · {author}";
        let mut ar = Options {
            lang: Some("ar".into()),
            ..Options::default()
        };
        ar.labels
            .insert(key.into(), "أُنشئ {when} · {author}".into());
        let when = "2026-11-26T20:53:44.250Z";
        let s = ar.tr(key, &[("when", &when), ("author", &"examiner")]);
        assert_eq!(
            s,
            "أُنشئ \u{2068}2026-11-26T20:53:44.250Z\u{2069} · \u{2068}examiner\u{2069}"
        );
        // Visual order (bidi rule L2): the time is one left-to-right unit, in logical order.
        let info = unicode_bidi::BidiInfo::new(&s, None);
        let line = info.paragraphs[0].range.clone();
        let visual = info.reorder_line(&info.paragraphs[0], line);
        assert!(visual.contains(when), "{visual}");
        // English reports stay as they were.
        assert_eq!(
            Options::default().tr(key, &[("when", &when), ("author", &"examiner")]),
            format!("Created {when} · examiner")
        );
        // DOCX: right-to-left paragraphs get `w:bidi`, isolates only where they matter.
        let doc = Doc {
            title: "t".into(),
            blocks: vec![
                Block::Meta(s),
                Block::Meta("SHA-256 \u{2068}584aa\u{2069}".to_string()),
            ],
            footer: String::new(),
            uncovered_note: String::new(),
        };
        let docx = to_docx(&doc).expect("docx");
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).expect("zip");
        let mut xml = String::new();
        std::io::Read::read_to_string(&mut z.by_name("word/document.xml").expect("xml"), &mut xml)
            .expect("utf8");
        assert_eq!(xml.matches("<w:bidi/>").count(), 1, "{xml}");
        assert!(xml.contains(">SHA-256 584aa<"), "{xml}");
        // PDF text layer: the hash without the isolates (copied from the report it is the hash).
        let pdf = to_pdf_helvetica(&doc, None);
        assert!(!pdf.windows(3).any(|w| w == "\u{2068}".as_bytes()));
    }

    /// Regression: comments were never in the report; now a block of their own in PDF and DOCX.
    #[test]
    fn comments_are_annotation_blocks() {
        let doc = Doc {
            title: "t".into(),
            blocks: vec![Block::Note {
                head: "Examiner comment (annotation, not evidence) · a · 2026".into(),
                text: "line one\nline two".into(),
            }],
            footer: String::new(),
            uncovered_note: String::new(),
        };
        let docx = to_docx(&doc).expect("docx");
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).expect("zip");
        let mut xml = String::new();
        std::io::Read::read_to_string(&mut z.by_name("word/document.xml").expect("xml"), &mut xml)
            .expect("utf8");
        assert!(
            xml.contains(">line one<") && xml.contains(">line two<"),
            "{xml}"
        );
        assert!(to_pdf(&doc).starts_with(b"%PDF-"));
    }

    /// Regression: characters from case data that XML 1.0 does not allow made the DOCX unreadable.
    #[test]
    fn docx_text_is_valid_xml() {
        let doc = Doc {
            title: "t".into(),
            blocks: vec![Block::Item("a\u{ffff}b\u{fffe}c\u{1}d <x> & \"y\"".into())],
            footer: String::new(),
            uncovered_note: String::new(),
        };
        let docx = to_docx(&doc).expect("docx");
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).expect("zip");
        let mut xml = String::new();
        std::io::Read::read_to_string(&mut z.by_name("word/document.xml").expect("xml"), &mut xml)
            .expect("utf8");
        assert!(
            xml.contains(">abcd &lt;x&gt; &amp; &quot;y&quot;<"),
            "{xml}"
        );
        assert!(!xml.contains(['\u{ffff}', '\u{fffe}', '\u{1}']));
    }

    pub fn jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(8, 6, image::Rgb([200, 100, 50]));
        let mut out = vec![];
        img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new(&mut out))
            .expect("jpeg");
        out
    }
}
