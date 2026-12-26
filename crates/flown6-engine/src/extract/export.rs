//! Data exports of apps and providers (`kind: export`, ADR 0085). The structure comes from
//! `source.layout`; which files are exports follows from the glob (marker names such as
//! `result.json`, `_chat.txt`, `Records.json`) and is confirmed by the content – a file that does
//! not have the structure yields no rows, not an error.
//!
//! - `whatsapp_txt`: chat export as text ("Export chat"), iOS (`[date, time] Name: text`) and
//!   Android (`date, time - Name: text`) in the date and time formats of every language. The
//!   order of day and month is decided per file from the values (a part above 12), else by the
//!   separator; `date_order` names the result, `date_order_certain` whether the values proved it.
//!   Times are local device time without zone; they are given as they are (read as UTC).
//!   Columns: `chat`, `sender` (null for system lines), `text`, `time`, `attachment` (file name
//!   of a sent file, resolved next to the export), `media_omitted`, `system`, `edited`, `line`,
//!   `date_order`, `date_order_certain`.
//! - `telegram_json`: Telegram Desktop `result.json`, full export (`chats.list`, `left_chats`)
//!   or one chat. Columns: `chat`, `chat_type`, `chat_id`, `message_id`, `type` (`message`,
//!   `service`), `time` (Unix seconds, UTC), `edited`, `sender`, `sender_id`, `text` (entities
//!   joined), `action`, `reply_to`, `forwarded_from`, `attachment` (photo or file, relative to
//!   the export), `media_type`, `mime_type`, `duration`, `latitude`, `longitude`, `contact`.
//! - `takeout_records`: Google location history `Records.json` (also the older
//!   `Location History.json`), read as a stream (files of several GB). Columns: `time` (ISO or
//!   `timestamp_ms`), `latitude`, `longitude` (from E7), `accuracy`, `altitude`, `velocity`,
//!   `heading`, `source`, `device_tag`, `activity` (most likely type), `activity_confidence`.
//! - `takeout_semantic`: Google "Semantic Location History" (`2026_OCTOBER.json`), one row per
//!   place visit or activity segment. Columns: `type` (`visit`, `activity`), `start`, `end`,
//!   `latitude`, `longitude`, `place`, `address`, `place_id`, `activity`, `distance`,
//!   `end_latitude`, `end_longitude`, `confidence`.
//! - `meta_messages`: Facebook/Instagram/Messenger `message_N.json` of "Download your
//!   information". Meta writes UTF-8 bytes as Latin-1 escapes (`Ã¤` for `ä`); text is repaired.
//!   Columns: `chat`, `participants`, `sender`, `text`, `time` (ms), `attachment` (all files:
//!   photos, videos, audio, files, GIFs; list), `link`, `reactions`, `unsent`, `type`,
//!   `thread_path`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, MAX_IN_MEMORY, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value as J;
use std::sync::OnceLock;

pub struct ExportExtractor;

impl Extractor for ExportExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        match spec.layout.as_deref() {
            Some("whatsapp_txt") => {
                let size = ctx.entry.size;
                let data = read_all(file, "export", size.min(MAX_IN_MEMORY))?;
                let mut n = 0usize;
                whatsapp(&data, &ctx.entry.path, &mut |r| {
                    n += 1;
                    emit(r)
                })?;
                // The messages read are delivered; that the rest is missing is an error.
                if n > 0 && size > MAX_IN_MEMORY {
                    return Err(ExtractError::TooLarge {
                        kind: "export",
                        size,
                        limit: MAX_IN_MEMORY,
                    });
                }
                Ok(())
            }
            Some("telegram_json") => {
                let marks = ["\"date_unixtime\"", "\"left_chats\"", "\"chats\""];
                json(file, ctx.entry.size, &marks)?.map_or(Ok(()), |v| telegram(&v, emit))
            }
            Some("takeout_records") => takeout_records(file, emit),
            Some("takeout_semantic") => json(file, ctx.entry.size, &["\"timelineObjects\""])?
                .map_or(Ok(()), |v| takeout_semantic(&v, emit)),
            Some("meta_messages") => json(file, ctx.entry.size, &["\"sender_name\""])?
                .map_or(Ok(()), |v| meta_messages(&v, emit)),
            other => Err(ExtractError::format(
                "export",
                format!("unknown layout {other:?}"),
            )),
        }
    }
}

/// How much of a file too large to be read is searched for the marks of an export.
const HEAD: u64 = 4 << 20;

/// The file as JSON; `None` if it is not JSON and none of `marks` (keys only this export has)
/// occurs in it: another file of the same name. A damaged or too large export is an error, not
/// an empty one.
fn json(file: &mut dyn ReadSeek, size: u64, marks: &[&str]) -> Result<Option<J>, ExtractError> {
    let is_export = |data: &[u8]| {
        marks
            .iter()
            .any(|m| regex::bytes::Regex::new(&regex::escape(m)).is_ok_and(|re| re.is_match(data)))
    };
    let data = match read_all(file, "export", size) {
        Err(e @ ExtractError::TooLarge { .. }) => {
            let mut head = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(file, HEAD), &mut head)?;
            return if is_export(&head) { Err(e) } else { Ok(None) };
        }
        r => r?,
    };
    match serde_json::from_slice::<J>(&data) {
        Ok(v) => Ok(Some(v)),
        Err(e) if is_export(&data) => Err(ExtractError::format(
            "export",
            format!("the export is damaged, no record could be read: {e}"),
        )),
        Err(_) => Ok(None),
    }
}

fn text(s: Option<&str>) -> Value {
    s.filter(|s| !s.is_empty())
        .map_or(Value::Null, |s| Value::Text(s.to_string()))
}

fn emit_row(
    emit: &mut Emit<'_>,
    index: usize,
    source_ref: String,
    m: IndexMap<String, Value>,
) -> Result<(), ExtractError> {
    emit(Row {
        source_ref,
        node: Value::Map(m),
        key: None,
        index: Some(index),
    })
}

// ---------------------------------------------------------------------------------------------
// WhatsApp

/// Header of a message line, iOS (`[…]`) or Android (`… - `).
fn wa_header() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        #[allow(clippy::unwrap_used)]
        Regex::new(
            r"^(?:\[(?P<d1>\d{1,4}[./-]\d{1,2}[./-]\d{1,4}),? (?P<t1>\d{1,2}[:.]\d{2}(?:[:.]\d{2})?(?: ?[APap]\.? ?[Mm]\.?)?)\] |(?P<d2>\d{1,4}[./-]\d{1,2}[./-]\d{1,4}),? (?P<t2>\d{1,2}[:.]\d{2}(?:[:.]\d{2})?(?: ?[APap]\.? ?[Mm]\.?)?) [-–] )(?P<rest>.*)$",
        )
        .unwrap()
    })
}

/// A sent file: iOS `<attached: NAME>` (any language: `<Anhang: …>`, `<adjunto: …>`), Android
/// `NAME (file attached)` (`(Datei angehängt)` …).
fn wa_attachment(text: &str) -> Option<String> {
    static IOS: OnceLock<Regex> = OnceLock::new();
    static ANDROID: OnceLock<Regex> = OnceLock::new();
    #[allow(clippy::unwrap_used)]
    let ios = IOS.get_or_init(|| {
        Regex::new(r"^<[^<>:]{2,30}:\s*(?P<f>[^<>]+\.[A-Za-z0-9]{2,5})>$").unwrap()
    });
    #[allow(clippy::unwrap_used)]
    let android = ANDROID.get_or_init(|| {
        Regex::new(r"^(?P<f>[^\s()<>]+\.[A-Za-z0-9]{2,5}) \([^()]{3,40}\)$").unwrap()
    });
    let first = text.lines().next().unwrap_or("").trim();
    ios.captures(first)
        .or_else(|| android.captures(first))
        .map(|c| c["f"].trim().to_string())
}

/// "Media omitted" in the languages WhatsApp exports in: `<Media omitted>`, `<Medien
/// ausgeschlossen>`, `<Multimedia omitido>` … – a single word pair in angle brackets.
fn wa_media_omitted(text: &str) -> bool {
    let t = text.trim();
    t.starts_with('<')
        && t.ends_with('>')
        && !t.contains(':')
        && t.len() < 48
        && [
            "media",
            "medien",
            "multimedia",
            "média",
            "mídia",
            "file",
            "archivo",
        ]
        .iter()
        .any(|w| t.to_lowercase().contains(w))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum DateOrder {
    Dmy,
    Mdy,
    Ymd,
}

fn split_date(d: &str) -> Option<(u32, u32, u32, usize)> {
    let parts: Vec<&str> = d.split(['.', '/', '-']).collect();
    if parts.len() != 3 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
        parts[0].len(),
    ))
}

/// Order of the date parts of a file: proven by a value above 12, else by convention.
fn date_order(dates: &[(&str, bool)]) -> (DateOrder, bool) {
    let mut first_big = false;
    let mut second_big = false;
    let mut year_first = false;
    let mut dots = false;
    let mut ampm = false;
    for (d, pm) in dates {
        if let Some((a, b, _, la)) = split_date(d) {
            year_first |= la == 4;
            first_big |= a > 12 && la != 4;
            second_big |= b > 12;
        }
        dots |= d.contains('.');
        ampm |= *pm;
    }
    if year_first {
        (DateOrder::Ymd, true)
    } else if first_big && !second_big {
        (DateOrder::Dmy, true)
    } else if second_big && !first_big {
        (DateOrder::Mdy, true)
    } else if ampm && !dots {
        // 12-hour clock with slashes: US format.
        (DateOrder::Mdy, false)
    } else {
        (DateOrder::Dmy, false)
    }
}

fn iso_time(d: &str, t: &str, order: DateOrder) -> Option<String> {
    let (a, b, c, _) = split_date(d)?;
    let (y, mo, da) = match order {
        DateOrder::Dmy => (c, b, a),
        DateOrder::Mdy => (c, a, b),
        DateOrder::Ymd => (a, b, c),
    };
    let y = if y < 100 { 2000 + y } else { y };
    let lower = t.to_ascii_lowercase();
    let pm = lower.contains('p');
    let am = lower.contains('a');
    let digits: String = t
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ':' || *c == '.')
        .collect();
    let mut hms = digits.split([':', '.']).map(|x| x.parse::<u32>().ok());
    let mut h = hms.next()??;
    let mi = hms.next()??;
    let s = hms.next().flatten().unwrap_or(0);
    if pm && h < 12 {
        h += 12;
    } else if am && h == 12 {
        h = 0;
    }
    ((1..=12).contains(&mo) && (1..=31).contains(&da) && h < 24 && mi < 60 && s < 60)
        .then(|| format!("{y:04}-{mo:02}-{da:02}T{h:02}:{mi:02}:{s:02}"))
}

/// Text of a WhatsApp system notice (encryption notice, changed security code, group changes) in
/// the export languages; matched on fragments, lower case.
fn wa_system_notice(text: &str) -> bool {
    const NOTICES: &[&str] = &[
        // End-to-end encryption notice.
        "end-to-end",
        "ende-zu-ende",
        "de bout en bout",
        "de extremo a extremo",
        "ponta a ponta",
        "uçtan uca",
        "сквозным шифрованием",
        // Security code changed.
        "security code",
        "sicherheitsnummer",
        "code de sécurité",
        "código de seguridad",
        "codice di sicurezza",
        "código de segurança",
        "beveiligingscode",
        // Group changes.
        "created group",
        "created this group",
        "changed the subject",
        "changed this group's icon",
        "changed the group description",
        "changed the group settings",
        "joined using this group's invite link",
        "hat die gruppe",
        "hat den betreff",
        "hat das gruppenbild",
        "hat die gruppenbeschreibung",
        "über den einladungslink",
        "a créé le groupe",
        "creó el grupo",
        "ha creato il gruppo",
        "criou o grupo",
        // Disappearing messages, business and number changes.
        "disappearing messages",
        "selbstlöschende nachrichten",
        "changed their phone number",
        "hat die telefonnummer",
        "hat seine telefonnummer",
        "hat ihre telefonnummer",
    ];
    let t = text.to_lowercase();
    NOTICES.iter().any(|n| t.contains(n))
}

/// Chat name from the file name (`WhatsApp Chat with Ann.txt`, `WhatsApp-Chat mit Ann.txt`) or,
/// for `_chat.txt`, from the folder (`WhatsApp Chat - Ann`).
fn wa_chat_name(path: &str) -> Option<String> {
    let mut seg = path.rsplit('/');
    let file = seg.next().unwrap_or("");
    let stem = file.strip_suffix(".txt").unwrap_or(file);
    let base = if stem.eq_ignore_ascii_case("_chat") {
        seg.next()
            .unwrap_or("")
            .trim_end_matches(".zip")
            .to_string()
    } else {
        stem.to_string()
    };
    static NAME: OnceLock<Regex> = OnceLock::new();
    #[allow(clippy::unwrap_used)]
    let re = NAME.get_or_init(|| {
        Regex::new(r"(?i)^.*?whatsapp[\s_-]*(?:chat|chatt|conversa|conversación|discussion|conversazione|gesprek)?\s*(?:with|mit|con|avec|com|met|z|-)?\s*(?:-\s*)?(?P<n>.+)$").unwrap()
    });
    let name = re
        .captures(&base)
        .map(|c| c["n"].trim().to_string())
        .unwrap_or(base);
    (!name.is_empty()).then_some(name)
}

/// Where the marker of an edited message starts: a sentence in angle brackets at the end
/// (`<This message was edited>`, `<Diese Nachricht wurde bearbeitet.>`). A link or a tag in
/// brackets (`<https://…/edit>`) is text of the message.
fn wa_edited_marker(body: &str) -> Option<usize> {
    let t = body.trim_end();
    let at = t.rfind('<')?;
    let inner = t[at + 1..].strip_suffix('>')?;
    let sentence = inner.len() < 48
        && inner.split_whitespace().count() > 1
        && inner
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, ' ' | '.' | '\'' | '’'));
    let lower = inner.to_lowercase();
    (sentence
        && ["edit", "bearbeitet", "modif"]
            .iter()
            .any(|w| lower.contains(w)))
    .then_some(at)
}

fn whatsapp(data: &[u8], path: &str, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    let raw = String::from_utf8_lossy(data);
    // Directional marks and narrow spaces that WhatsApp puts around dates and names.
    let clean: String = raw
        .trim_start_matches('\u{feff}')
        .chars()
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'))
        .map(|c| {
            if c == '\u{202f}' || c == '\u{a0}' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let re = wa_header();
    // The cleaning keeps the line breaks, so raw and clean lines correspond one to one. In iOS
    // exports a system notice carries the chat name as prefix and starts with U+200E after it
    // (`[…] Ann: \u{200e}Messages and calls are end-to-end encrypted.`).
    let raw_lines: Vec<&str> = raw.lines().collect();
    // Messages: (line number, date, time, rest, U+200E after `Name: `), continuation lines appended.
    let mut msgs: Vec<(usize, String, String, String, bool)> = Vec::new();
    for (i, line) in clean.lines().enumerate() {
        if let Some(c) = re.captures(line) {
            let d = c.name("d1").or(c.name("d2")).map_or("", |m| m.as_str());
            let t = c.name("t1").or(c.name("t2")).map_or("", |m| m.as_str());
            let lrm = raw_lines.get(i).is_some_and(|l| l.contains(": \u{200e}"));
            msgs.push((i + 1, d.into(), t.into(), c["rest"].to_string(), lrm));
        } else if let Some(last) = msgs.last_mut() {
            last.3.push('\n');
            last.3.push_str(line);
        } else if i > 5 {
            // No message header in the first lines: not a chat export.
            return Ok(());
        }
    }
    if msgs.is_empty() {
        return Ok(());
    }
    let dates: Vec<(&str, bool)> = msgs
        .iter()
        .map(|(_, d, t, _, _)| (d.as_str(), t.to_ascii_lowercase().contains('m')))
        .collect();
    let (order, certain) = date_order(&dates);
    let order_name = match order {
        DateOrder::Dmy => "day-month-year",
        DateOrder::Mdy => "month-day-year",
        DateOrder::Ymd => "year-month-day",
    };
    let chat = wa_chat_name(path);
    for (index, (line, d, t, rest, lrm)) in msgs.into_iter().enumerate() {
        // `Name: text`; a line without it is a system line (encryption notice, group changes).
        // iOS puts the chat name before system notices too: a known notice text right after
        // U+200E is a system line, not a message of that person. U+200E alone is not enough,
        // iOS also marks attachments and "image omitted" of real senders with it.
        let (sender, body) = match rest.split_once(": ") {
            // A group name with a colon in a notice: `Ann changed the subject to "Trip: plan"`.
            Some((s, _)) if s.contains(['"', '“', '”', '„', '«']) && wa_system_notice(s) => {
                (None, rest.clone())
            }
            Some((_, b)) if lrm && wa_system_notice(b) => (None, b.to_string()),
            Some((s, b)) if !s.is_empty() && s.chars().count() <= 80 && !s.contains('\n') => {
                (Some(s.trim().to_string()), b.to_string())
            }
            _ => (None, rest.clone()),
        };
        let mut body = body;
        let edited = wa_edited_marker(&body);
        if let Some(at) = edited {
            body.truncate(at);
            body.truncate(body.trim_end().len());
        }
        let edited = edited.is_some();
        let attachment = wa_attachment(&body);
        let mut m = IndexMap::new();
        m.insert("chat".into(), text(chat.as_deref()));
        m.insert("sender".into(), text(sender.as_deref()));
        m.insert("text".into(), Value::Text(body.clone()));
        m.insert(
            "time".into(),
            iso_time(&d, &t, order).map_or(Value::Null, Value::Text),
        );
        m.insert("time_local".into(), Value::Text(format!("{d} {t}")));
        m.insert("attachment".into(), text(attachment.as_deref()));
        m.insert("media_omitted".into(), Value::Bool(wa_media_omitted(&body)));
        m.insert("system".into(), Value::Bool(sender.is_none()));
        m.insert("edited".into(), Value::Bool(edited));
        m.insert("line".into(), Value::Int(line as i64));
        m.insert("date_order".into(), Value::Text(order_name.into()));
        m.insert("date_order_certain".into(), Value::Bool(certain));
        emit_row(emit, index, format!("line:{line}"), m)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Telegram

/// `text` of a Telegram message: a string or a list of strings and entities `{type, text}`.
fn tg_text(v: Option<&J>) -> Option<String> {
    match v? {
        J::String(s) => Some(s.clone()),
        J::Array(parts) => Some(
            parts
                .iter()
                .map(|p| match p {
                    J::String(s) => s.clone(),
                    J::Object(o) => o
                        .get("text")
                        .and_then(J::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    _ => String::new(),
                })
                .collect(),
        ),
        _ => None,
    }
    .filter(|s| !s.is_empty())
}

fn jstr(o: &serde_json::Map<String, J>, k: &str) -> Value {
    match o.get(k) {
        Some(J::String(s)) if !s.is_empty() => Value::Text(s.clone()),
        Some(J::Number(n)) => n
            .as_i64()
            .map(Value::Int)
            .or_else(|| n.as_f64().map(Value::Float))
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn jint(o: &serde_json::Map<String, J>, k: &str) -> Value {
    match o.get(k) {
        Some(J::Number(n)) => n.as_i64().map_or(Value::Null, Value::Int),
        Some(J::String(s)) => s.trim().parse().map_or(Value::Null, Value::Int),
        _ => Value::Null,
    }
}

/// Like [`jint`], but a number with decimals is rounded (metres, metres per second).
fn jround(o: &serde_json::Map<String, J>, k: &str) -> Value {
    match (jint(o, k), o.get(k).and_then(J::as_f64)) {
        (Value::Null, Some(f)) if f.abs() < 1e15 => Value::Int(f.round() as i64),
        (v, _) => v,
    }
}

/// A path inside the export, or nothing for Telegram's placeholder "(File not included …)".
fn tg_file(o: &serde_json::Map<String, J>) -> Option<String> {
    ["photo", "file", "thumbnail"].iter().find_map(|k| {
        o.get(*k)
            .and_then(J::as_str)
            .filter(|s| !s.starts_with('(') && !s.is_empty())
            .map(str::to_string)
    })
}

fn telegram(v: &J, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    let mut chats: Vec<&serde_json::Map<String, J>> = Vec::new();
    if let Some(o) = v.as_object() {
        if o.get("messages").is_some_and(J::is_array) {
            chats.push(o);
        }
        for list in ["chats", "left_chats"] {
            if let Some(l) = o
                .get(list)
                .and_then(|c| c.get("list"))
                .and_then(J::as_array)
            {
                chats.extend(l.iter().filter_map(J::as_object));
            }
        }
    }
    let mut index = 0;
    for chat in chats {
        let Some(messages) = chat.get("messages").and_then(J::as_array) else {
            continue;
        };
        let chat_id = jstr(chat, "id");
        for msg in messages.iter().filter_map(J::as_object) {
            let mut m = IndexMap::new();
            m.insert("chat".into(), jstr(chat, "name"));
            m.insert("chat_type".into(), jstr(chat, "type"));
            m.insert("chat_id".into(), chat_id.clone());
            m.insert("message_id".into(), jint(msg, "id"));
            m.insert("type".into(), jstr(msg, "type"));
            m.insert("time".into(), jint(msg, "date_unixtime"));
            m.insert("time_local".into(), jstr(msg, "date"));
            m.insert("edited".into(), jint(msg, "edited_unixtime"));
            let service = msg.get("type").and_then(J::as_str) == Some("service");
            m.insert(
                "sender".into(),
                if service {
                    jstr(msg, "actor")
                } else {
                    jstr(msg, "from")
                },
            );
            m.insert(
                "sender_id".into(),
                if service {
                    jstr(msg, "actor_id")
                } else {
                    jstr(msg, "from_id")
                },
            );
            m.insert(
                "text".into(),
                tg_text(msg.get("text")).map_or(Value::Null, Value::Text),
            );
            m.insert("action".into(), jstr(msg, "action"));
            m.insert("reply_to".into(), jint(msg, "reply_to_message_id"));
            m.insert("forwarded_from".into(), jstr(msg, "forwarded_from"));
            m.insert(
                "attachment".into(),
                tg_file(msg).map_or(Value::Null, Value::Text),
            );
            m.insert("media_type".into(), jstr(msg, "media_type"));
            m.insert("mime_type".into(), jstr(msg, "mime_type"));
            m.insert("duration".into(), jint(msg, "duration_seconds"));
            let loc = msg.get("location_information").and_then(J::as_object);
            m.insert(
                "latitude".into(),
                loc.and_then(|l| l.get("latitude"))
                    .and_then(J::as_f64)
                    .map_or(Value::Null, Value::Float),
            );
            m.insert(
                "longitude".into(),
                loc.and_then(|l| l.get("longitude"))
                    .and_then(J::as_f64)
                    .map_or(Value::Null, Value::Float),
            );
            let contact = msg
                .get("contact_information")
                .and_then(J::as_object)
                .map(|c| {
                    [
                        c.get("first_name").and_then(J::as_str).unwrap_or(""),
                        c.get("last_name").and_then(J::as_str).unwrap_or(""),
                        c.get("phone_number").and_then(J::as_str).unwrap_or(""),
                    ]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" ")
                });
            m.insert("contact".into(), text(contact.as_deref()));
            let source_ref = format!(
                "chat:{}/message:{}",
                match &chat_id {
                    Value::Int(i) => i.to_string(),
                    Value::Text(t) => t.clone(),
                    _ => "?".into(),
                },
                msg.get("id").map(J::to_string).unwrap_or_default()
            );
            emit_row(emit, index, source_ref, m)?;
            index += 1;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Google Takeout

fn e7(v: Option<&J>) -> Value {
    v.and_then(J::as_f64)
        .filter(|x| x.abs() <= 1.8e9)
        .map_or(Value::Null, |x| Value::Float(x / 1e7))
}

/// `Records.json` as a stream: `{"locations": [ … ]}`, one row per element, never the whole
/// file in memory.
fn takeout_records(file: &mut dyn ReadSeek, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
    use std::fmt;

    struct Root<'a, 'e> {
        emit: &'a mut Emit<'e>,
        failed: &'a mut Option<ExtractError>,
        /// Records delivered; `None` until the list `locations` begins.
        read: &'a mut Option<usize>,
    }
    struct Locations<'a, 'e> {
        emit: &'a mut Emit<'e>,
        failed: &'a mut Option<ExtractError>,
        read: &'a mut Option<usize>,
    }

    impl<'de> Visitor<'de> for Root<'_, '_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a location history object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "locations" {
                    map.next_value_seed(Locations {
                        emit: &mut *self.emit,
                        failed: &mut *self.failed,
                        read: &mut *self.read,
                    })?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }
    impl<'de> DeserializeSeed<'de> for Locations<'_, '_> {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_seq(self)
        }
    }
    impl<'de> Visitor<'de> for Locations<'_, '_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list of locations")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            let mut index = 0usize;
            *self.read = Some(0);
            while let Some(v) = seq.next_element::<J>()? {
                if self.failed.is_some() {
                    continue;
                }
                let Some(o) = v.as_object() else { continue };
                let mut m = IndexMap::new();
                // Older exports have only `timestampMs`: `time` carries the same point in time,
                // so the record is dated and on the map (decision engine-F8).
                let ms = jint(o, "timestampMs");
                let time = match (jstr(o, "timestamp"), &ms) {
                    (Value::Null, Value::Int(x)) => i128::from(*x)
                        .checked_mul(1_000_000)
                        .and_then(|ns| crate::time::check_range(ns).ok())
                        .map_or(Value::Null, |ns| Value::Text(crate::time::format_iso(ns))),
                    (t, _) => t,
                };
                m.insert("time".into(), time);
                m.insert("timestamp_ms".into(), ms);
                m.insert("latitude".into(), e7(o.get("latitudeE7")));
                m.insert("longitude".into(), e7(o.get("longitudeE7")));
                m.insert("accuracy".into(), jround(o, "accuracy"));
                m.insert("altitude".into(), jround(o, "altitude"));
                m.insert("velocity".into(), jround(o, "velocity"));
                m.insert("heading".into(), jint(o, "heading"));
                m.insert("source".into(), jstr(o, "source"));
                m.insert("device_tag".into(), jstr(o, "deviceTag"));
                // Most likely activity of the first activity record.
                let best = o
                    .get("activity")
                    .and_then(J::as_array)
                    .and_then(|a| a.first())
                    .and_then(|a| a.get("activity"))
                    .and_then(J::as_array)
                    .and_then(|a| {
                        a.iter()
                            .max_by_key(|x| x.get("confidence").and_then(J::as_i64).unwrap_or(0))
                    })
                    .and_then(J::as_object);
                m.insert(
                    "activity".into(),
                    best.map_or(Value::Null, |b| jstr(b, "type")),
                );
                m.insert(
                    "activity_confidence".into(),
                    best.map_or(Value::Null, |b| jint(b, "confidence")),
                );
                if let Err(e) = emit_row(self.emit, index, format!("$.locations[{index}]"), m) {
                    *self.failed = Some(e);
                }
                index += 1;
                *self.read = Some(index);
            }
            Ok(())
        }
    }

    let mut failed = None;
    let mut read = None;
    let reader = std::io::BufReader::with_capacity(1 << 20, file);
    let mut de = serde_json::Deserializer::from_reader(reader);
    let res = de.deserialize_map(Root {
        emit,
        failed: &mut failed,
        read: &mut read,
    });
    if let Some(e) = failed {
        return Err(e);
    }
    // Damaged inside the list of locations: the records before are delivered, the rest is missing.
    if let (Err(e), Some(n)) = (&res, read) {
        return Err(ExtractError::format(
            "export",
            format!("the export is damaged after {n} record(s), the rest was not read: {e}"),
        ));
    }
    // Not the expected structure (another `Records.json`): no rows, no error.
    if let Err(e) = res
        && !e.is_data()
        && !e.is_syntax()
    {
        return Err(ExtractError::format("export", e.to_string()));
    }
    Ok(())
}

fn takeout_semantic(v: &J, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    let Some(objs) = v.get("timelineObjects").and_then(J::as_array) else {
        return Ok(());
    };
    for (index, o) in objs.iter().enumerate() {
        let mut m = IndexMap::new();
        if let Some(pv) = o.get("placeVisit").and_then(J::as_object) {
            let loc = pv.get("location").and_then(J::as_object);
            let dur = pv.get("duration").and_then(J::as_object);
            m.insert("type".into(), Value::Text("visit".into()));
            m.insert(
                "start".into(),
                dur.map_or(Value::Null, |d| jstr(d, "startTimestamp")),
            );
            m.insert(
                "end".into(),
                dur.map_or(Value::Null, |d| jstr(d, "endTimestamp")),
            );
            m.insert("latitude".into(), e7(loc.and_then(|l| l.get("latitudeE7"))));
            m.insert(
                "longitude".into(),
                e7(loc.and_then(|l| l.get("longitudeE7"))),
            );
            m.insert("place".into(), loc.map_or(Value::Null, |l| jstr(l, "name")));
            m.insert(
                "address".into(),
                loc.map_or(Value::Null, |l| jstr(l, "address")),
            );
            m.insert(
                "place_id".into(),
                loc.map_or(Value::Null, |l| jstr(l, "placeId")),
            );
            m.insert("confidence".into(), jstr(pv, "placeConfidence"));
        } else if let Some(seg) = o.get("activitySegment").and_then(J::as_object) {
            let s = seg.get("startLocation").and_then(J::as_object);
            let e = seg.get("endLocation").and_then(J::as_object);
            let dur = seg.get("duration").and_then(J::as_object);
            m.insert("type".into(), Value::Text("activity".into()));
            m.insert(
                "start".into(),
                dur.map_or(Value::Null, |d| jstr(d, "startTimestamp")),
            );
            m.insert(
                "end".into(),
                dur.map_or(Value::Null, |d| jstr(d, "endTimestamp")),
            );
            m.insert("latitude".into(), e7(s.and_then(|l| l.get("latitudeE7"))));
            m.insert("longitude".into(), e7(s.and_then(|l| l.get("longitudeE7"))));
            m.insert(
                "end_latitude".into(),
                e7(e.and_then(|l| l.get("latitudeE7"))),
            );
            m.insert(
                "end_longitude".into(),
                e7(e.and_then(|l| l.get("longitudeE7"))),
            );
            m.insert("activity".into(), jstr(seg, "activityType"));
            m.insert("distance".into(), jround(seg, "distance"));
            m.insert("confidence".into(), jstr(seg, "confidence"));
        } else {
            continue;
        }
        emit_row(emit, index, format!("$.timelineObjects[{index}]"), m)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Meta (Facebook, Instagram, Messenger)

/// Meta writes UTF-8 bytes as Latin-1 escapes (`Ã¤` for `ä`). A string whose
/// characters all fit in one byte and form valid UTF-8 is repaired; anything else stays.
pub fn meta_fix(s: &str) -> String {
    if s.is_ascii() || s.chars().any(|c| c as u32 > 0xFF) {
        return s.to_string();
    }
    let bytes: Vec<u8> = s.chars().map(|c| c as u32 as u8).collect();
    String::from_utf8(bytes).unwrap_or_else(|_| s.to_string())
}

fn mstr(o: &serde_json::Map<String, J>, k: &str) -> Value {
    o.get(k)
        .and_then(J::as_str)
        .filter(|s| !s.is_empty())
        .map_or(Value::Null, |s| Value::Text(meta_fix(s)))
}

fn meta_messages(v: &J, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    let Some(o) = v.as_object() else {
        return Ok(());
    };
    let Some(messages) = o.get("messages").and_then(J::as_array) else {
        return Ok(());
    };
    // Facebook writes `participants: [{name}]`, Instagram the same; titles may be missing.
    let participants: Vec<String> = o
        .get("participants")
        .and_then(J::as_array)
        .map(|p| {
            p.iter()
                .filter_map(|x| x.get("name").and_then(J::as_str).map(meta_fix))
                .collect()
        })
        .unwrap_or_default();
    let chat = mstr(o, "title");
    let thread = mstr(o, "thread_path");
    for (index, msg) in messages.iter().filter_map(J::as_object).enumerate() {
        let mut m = IndexMap::new();
        m.insert("chat".into(), chat.clone());
        m.insert(
            "participants".into(),
            if participants.is_empty() {
                Value::Null
            } else {
                Value::Text(participants.join(", "))
            },
        );
        m.insert("sender".into(), mstr(msg, "sender_name"));
        m.insert("text".into(), mstr(msg, "content"));
        m.insert("time".into(), jint(msg, "timestamp_ms"));
        let mut files = Vec::new();
        for k in ["photos", "videos", "audio_files", "files", "gifs"] {
            if let Some(list) = msg.get(k).and_then(J::as_array) {
                files.extend(
                    list.iter()
                        .filter_map(|f| f.get("uri").and_then(J::as_str))
                        .filter(|u| !u.starts_with("http"))
                        .map(|u| Value::Text(meta_fix(u))),
                );
            }
        }
        if let Some(u) = msg
            .get("sticker")
            .and_then(|s| s.get("uri"))
            .and_then(J::as_str)
        {
            files.push(Value::Text(meta_fix(u)));
        }
        m.insert(
            "attachment".into(),
            if files.is_empty() {
                Value::Null
            } else {
                Value::List(files)
            },
        );
        m.insert(
            "link".into(),
            msg.get("share")
                .and_then(J::as_object)
                .map_or(Value::Null, |s| mstr(s, "link")),
        );
        let reactions: Vec<String> = msg
            .get("reactions")
            .and_then(J::as_array)
            .map(|r| {
                r.iter()
                    .filter_map(J::as_object)
                    .map(|x| {
                        format!(
                            "{} {}",
                            x.get("reaction")
                                .and_then(J::as_str)
                                .map(meta_fix)
                                .unwrap_or_default(),
                            x.get("actor")
                                .and_then(J::as_str)
                                .map(meta_fix)
                                .unwrap_or_default()
                        )
                        .trim()
                        .to_string()
                    })
                    .collect()
            })
            .unwrap_or_default();
        m.insert(
            "reactions".into(),
            if reactions.is_empty() {
                Value::Null
            } else {
                Value::Text(reactions.join(", "))
            },
        );
        m.insert(
            "unsent".into(),
            Value::Bool(msg.get("is_unsent").and_then(J::as_bool).unwrap_or(false)),
        );
        m.insert("type".into(), mstr(msg, "type"));
        m.insert("thread_path".into(), thread.clone());
        emit_row(emit, index, format!("$.messages[{index}]"), m)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(
        f: impl FnOnce(&mut Emit<'_>) -> Result<(), ExtractError>,
    ) -> Vec<IndexMap<String, Value>> {
        let mut out = Vec::new();
        f(&mut |r: Row| {
            if let Value::Map(m) = r.node {
                out.push(m);
            }
            Ok(())
        })
        .expect("rows");
        out
    }

    fn t(v: &Value) -> &str {
        match v {
            Value::Text(s) => s,
            _ => "",
        }
    }

    #[test]
    fn whatsapp_ios_german() {
        let data = "[19.10.26, 08:00:00] Ann Example: Hallo\n\
[19.10.26, 08:01:12] Quorvin: Treffen am Hafen?\nzweite Zeile\n\
[20.10.26, 13:05:00] Ann Example: \u{200e}<Anhang: 00000012-PHOTO-2026-10-20-13-05-00.jpg>\n\
[20.10.26, 13:06:00] Ann Example: Bis morgen <Diese Nachricht wurde bearbeitet.>\n\
[20.10.26, 13:07:00] \u{200e}Ann Example hat die Gruppe verlassen.\n";
        let r = rows(|e| {
            whatsapp(
                data.as_bytes(),
                "Users/q/WhatsApp Chat - Ann Example/_chat.txt",
                e,
            )
        });
        assert_eq!(r.len(), 5);
        assert_eq!(t(&r[0]["chat"]), "Ann Example");
        assert_eq!(t(&r[0]["time"]), "2026-10-19T08:00:00");
        assert_eq!(t(&r[1]["text"]), "Treffen am Hafen?\nzweite Zeile");
        assert_eq!(
            t(&r[2]["attachment"]),
            "00000012-PHOTO-2026-10-20-13-05-00.jpg"
        );
        assert_eq!(r[3]["edited"], Value::Bool(true));
        assert_eq!(t(&r[3]["text"]), "Bis morgen");
        assert_eq!(r[4]["system"], Value::Bool(true));
        assert_eq!(t(&r[0]["date_order"]), "day-month-year");
        // An attachment of a real sender also starts with U+200E: it stays hers.
        assert_eq!(t(&r[2]["sender"]), "Ann Example");
        assert_eq!(r[2]["system"], Value::Bool(false));
        assert_eq!(r[0]["date_order_certain"], Value::Bool(true));
    }

    /// iOS puts the chat name before system notices: the encryption notice is no message of Ann.
    #[test]
    fn whatsapp_ios_system_notice_with_chat_name() {
        let data = "\u{feff}[19.10.26, 08:00:00] Ann Example: \u{200e}Nachrichten und Anrufe sind Ende-zu-Ende-verschlüsselt.\n\
[19.10.26, 08:00:30] Ann Example: \u{200e}Deine Sicherheitsnummer für Ann Example hat sich geändert.\n\
[19.10.26, 08:01:12] Ann Example: Nachrichten sind Ende-zu-Ende-verschlüsselt, sagt man.\n";
        let r = rows(|e| {
            whatsapp(
                data.as_bytes(),
                "Users/q/WhatsApp Chat - Ann Example/_chat.txt",
                e,
            )
        });
        assert_eq!(r.len(), 3);
        for x in &r[..2] {
            assert_eq!(x["sender"], Value::Null);
            assert_eq!(x["system"], Value::Bool(true));
        }
        assert!(t(&r[0]["text"]).starts_with("Nachrichten und Anrufe"));
        // Without U+200E the same words are a message of Ann.
        assert_eq!(t(&r[2]["sender"]), "Ann Example");
        assert_eq!(r[2]["system"], Value::Bool(false));
    }

    #[test]
    fn whatsapp_android_us() {
        let data = "10/19/26, 8:00 AM - Messages and calls are end-to-end encrypted.\n\
10/19/26, 8:01 PM - Ann: IMG-20261019-WA0001.jpg (file attached)\n\
10/20/26, 12:15 AM - Bob: <Media omitted>\n";
        let r = rows(|e| whatsapp(data.as_bytes(), "Download/WhatsApp Chat with Ann.txt", e));
        assert_eq!(r.len(), 3);
        assert_eq!(t(&r[0]["chat"]), "Ann");
        assert_eq!(r[0]["system"], Value::Bool(true));
        assert_eq!(t(&r[1]["time"]), "2026-10-19T20:01:00");
        assert_eq!(t(&r[1]["attachment"]), "IMG-20261019-WA0001.jpg");
        assert_eq!(t(&r[2]["time"]), "2026-10-20T00:15:00");
        assert_eq!(r[2]["media_omitted"], Value::Bool(true));
        assert_eq!(t(&r[0]["date_order"]), "month-day-year");
    }

    /// Only WhatsApp's own marker is cut off, whatever the text in brackets is.
    #[test]
    fn whatsapp_edited_marker() {
        let data = "19.10.26, 08:00 - Ann: see <https://docs.example.org/d/1/edit>\n\
19.10.26, 08:01 - Ann: <İEDIT>\n\
19.10.26, 08:02 - Ann: ja <This message was edited>\n\
19.10.26, 08:03 - Ann: oui <Ce message a été modifié>\n";
        let r = rows(|e| whatsapp(data.as_bytes(), "WhatsApp Chat with Ann.txt", e));
        let got: Vec<(&str, bool)> = r
            .iter()
            .map(|x| (t(&x["text"]), x["edited"] == Value::Bool(true)))
            .collect();
        assert_eq!(
            got,
            [
                ("see <https://docs.example.org/d/1/edit>", false),
                ("<İEDIT>", false),
                ("ja", true),
                ("oui", true)
            ]
        );
    }

    /// A colon in the group name does not make a sender out of a system line.
    #[test]
    fn whatsapp_android_notice_with_colon() {
        let data = "19.10.26, 08:00 - Ann changed the subject to \"Trip: plan\"\n\
19.10.26, 08:01 - Ann: \"Trip: plan\" is fine\n";
        let r = rows(|e| whatsapp(data.as_bytes(), "WhatsApp Chat with Ann.txt", e));
        assert_eq!(r[0]["sender"], Value::Null);
        assert_eq!(
            t(&r[0]["text"]),
            "Ann changed the subject to \"Trip: plan\""
        );
        assert_eq!(t(&r[1]["sender"]), "Ann");
    }

    /// A damaged or too large export is an error; another file of that name is none.
    #[test]
    fn damaged_exports_are_errors() {
        let read = |data: &str, size: Option<u64>| {
            let mut c = std::io::Cursor::new(data.as_bytes().to_vec());
            json(&mut c, size.unwrap_or(data.len() as u64), &["\"chats\""])
        };
        assert!(matches!(read("{\"chats\":{}}", None), Ok(Some(_))));
        assert!(read("{\"chats\":{\"list\":[", None).is_err());
        assert!(matches!(read("no json", None), Ok(None)));
        let big = Some(MAX_IN_MEMORY + 1);
        assert!(matches!(
            read("{\"chats\":{}}", big),
            Err(ExtractError::TooLarge { .. })
        ));
        assert!(matches!(read("{\"other\":{}}", big), Ok(None)));

        let records = |data: &str| {
            let mut c = std::io::Cursor::new(data.as_bytes().to_vec());
            let mut n = 0;
            let r = takeout_records(&mut c, &mut |_| {
                n += 1;
                Ok(())
            });
            (n, r.err().map(|e| e.to_string()))
        };
        let (n, e) = records(r#"{"locations":[{"altitude":1},{"altitude":2},{"alt#tude" 3}]}"#);
        assert_eq!(n, 2);
        assert!(e.is_some_and(|e| e.contains("after 2 record(s)")));
        assert_eq!(records(r#"[1, 2]"#), (0, None));
        assert_eq!(records("no json"), (0, None));
    }

    #[test]
    fn decimals_are_rounded() {
        let v: J = serde_json::from_str(r#"{"a":12.6,"b":7,"c":"x"}"#).expect("json");
        let o = v.as_object().expect("object");
        assert_eq!(jround(o, "a"), Value::Int(13));
        assert_eq!(jround(o, "b"), Value::Int(7));
        assert_eq!(jround(o, "c"), Value::Null);
    }

    #[test]
    fn not_a_chat() {
        let data = "just\nsome\ntext\nin\na\nfile\nwithout\nheaders\n";
        assert!(rows(|e| whatsapp(data.as_bytes(), "notes.txt", e)).is_empty());
    }

    #[test]
    fn telegram_full_export() {
        let v: J = serde_json::from_str(r#"{"chats":{"list":[{"name":"Ann","type":"personal_chat","id":42,"messages":[
            {"id":1,"type":"message","date":"2026-10-19T10:00:00","date_unixtime":"1792396800","from":"Ann","from_id":"user42",
             "text":["Hi ",{"type":"bold","text":"there"}],"photo":"photos/photo_1.jpg"},
            {"id":2,"type":"service","date_unixtime":"1792396900","actor":"Quorvin","actor_id":"user1","action":"phone_call","text":"",
             "file":"(File not included. Change data exporting settings to download.)"}]}]}}"#).expect("json");
        let r = rows(|e| telegram(&v, e));
        assert_eq!(r.len(), 2);
        assert_eq!(t(&r[0]["text"]), "Hi there");
        assert_eq!(r[0]["time"], Value::Int(1_792_396_800));
        assert_eq!(t(&r[0]["attachment"]), "photos/photo_1.jpg");
        assert_eq!(t(&r[1]["sender"]), "Quorvin");
        assert_eq!(r[1]["attachment"], Value::Null);
    }

    #[test]
    fn takeout_records_streamed() {
        let data = br#"{"locations":[{"latitudeE7":524200000,"longitudeE7":134000000,"accuracy":12,"timestamp":"2026-10-19T08:00:00Z",
            "activity":[{"activity":[{"type":"STILL","confidence":80},{"type":"WALKING","confidence":20}]}]},
            {"latitudeE7":-338600000,"longitudeE7":1512100000,"timestampMs":"1792396800000"}],"other":1}"#;
        let mut c = std::io::Cursor::new(data.to_vec());
        let r = rows(|e| takeout_records(&mut c, e));
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["latitude"], Value::Float(52.42));
        assert_eq!(t(&r[0]["activity"]), "STILL");
        assert_eq!(r[1]["longitude"], Value::Float(151.21));
        assert_eq!(r[1]["timestamp_ms"], Value::Int(1_792_396_800_000));
        // Only `timestampMs`: `time` is the same point in time.
        assert_eq!(t(&r[1]["time"]), "2026-10-19T08:00:00Z");
        assert_eq!(t(&r[0]["time"]), "2026-10-19T08:00:00Z");
    }

    #[test]
    fn meta_mojibake() {
        assert_eq!(meta_fix("Gr\u{c3}\u{bc}\u{c3}\u{9f}e"), "Grüße");
        assert_eq!(meta_fix("plain"), "plain");
        assert_eq!(meta_fix("schon richtig: ä€"), "schon richtig: ä€");
        let v: J = serde_json::from_str(
            r#"{"participants":[{"name":"Ann"},{"name":"JÃ¶rg"}],"title":"Ann",
            "messages":[{"sender_name":"JÃ¶rg","timestamp_ms":1792396800000,"content":"SchÃ¶n",
            "photos":[{"uri":"your_facebook_activity/messages/inbox/ann_1/photos/1.jpg"}]}]}"#,
        )
        .expect("json");
        let r = rows(|e| meta_messages(&v, e));
        assert_eq!(t(&r[0]["sender"]), "Jörg");
        assert_eq!(t(&r[0]["text"]), "Schön");
        assert_eq!(t(&r[0]["participants"]), "Ann, Jörg");
        assert!(matches!(&r[0]["attachment"], Value::List(l) if l.len() == 1));
    }
}
