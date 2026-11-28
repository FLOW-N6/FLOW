//! email extractor: one message per file (`.eml` = RFC 5322, `.emlx` = Apple Mail: first
//! line is the length of the message in bytes, then the message, then a plist with flags and
//! times). Columns:
//!
//! `from`, `from_name`, `from_address`, `to`, `cc`, `bcc`, `reply_to` (addresses as
//! `Name <address>`, several separated by `, `), `subject`, `date` (ISO 8601 with offset, as in the
//! header), `message_id`, `in_reply_to`, `references`, `body` (text; derived from it for pure
//! HTML), `body_html`, `attachments` (list: `name`, `content_type`, `size`),
//! `attachment_names`, `headers` (all header lines, name → raw value, repeated ones as a list),
//! `emlx` (the plist at the end of an `.emlx`, otherwise null), `received` (ISO 8601: the
//! `date-received` of the `.emlx` plist, else the date of the topmost `Received:` header, i.e. the
//! last hop that delivered the message; iOS 17+ writes `.emlx` without length line and plist),
//! `size` (bytes of the message).
//!
//! Outlook PST/OST/MSG files (recognised by content) are read by `outlook.rs` (ADR 0085).
//!
//! Location: `message`. Decoding (transfer encoding, character sets, MIME words) is done by
//! `mail-parser`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, MAX_IN_MEMORY, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use mail_parser::{AddressList, MessageParser};

pub struct EmailExtractor;

/// Splits an `.emlx` into message and plist. Other files are entirely message.
pub fn split_emlx(data: &[u8]) -> (&[u8], Option<&[u8]>) {
    let Some(nl) = data.iter().take(24).position(|b| *b == b'\n') else {
        return (data, None);
    };
    let head = String::from_utf8_lossy(&data[..nl]);
    let Ok(len) = head.trim().parse::<usize>() else {
        return (data, None);
    };
    let start = nl + 1;
    let end = start.saturating_add(len).min(data.len());
    let rest = &data[end..];
    (&data[start..end], (!rest.is_empty()).then_some(rest))
}

fn addr_text(a: Option<AddressList<'_>>) -> Value {
    let Some(a) = a else {
        return Value::Null;
    };
    let parts: Vec<String> = a
        .mailboxes()
        .map(|x| match (x.name(), x.address()) {
            (Some(n), Some(ad)) if !n.is_empty() => format!("{n} <{ad}>"),
            (_, Some(ad)) => ad.to_string(),
            (Some(n), None) => n.to_string(),
            (None, None) => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        Value::Null
    } else {
        Value::Text(parts.join(", "))
    }
}

fn opt(s: Option<impl Into<String>>) -> Value {
    s.map_or(Value::Null, |x| Value::Text(x.into()))
}

/// Reads a message into the node (shared with the decoder `email`).
pub fn parse_message(data: &[u8]) -> Option<Value> {
    let (msg_bytes, trailer) = split_emlx(data);
    let msg = MessageParser::default().parse(msg_bytes)?;
    let mut m = IndexMap::new();
    let from = msg.from();
    let first = from.as_ref().and_then(AddressList::first);
    m.insert("from".into(), addr_text(from));
    m.insert("from_name".into(), opt(first.and_then(|a| a.name())));
    m.insert("from_address".into(), opt(first.and_then(|a| a.address())));
    m.insert("to".into(), addr_text(msg.to()));
    m.insert("cc".into(), addr_text(msg.cc()));
    m.insert("bcc".into(), addr_text(msg.bcc()));
    m.insert("reply_to".into(), addr_text(msg.reply_to()));
    m.insert("subject".into(), opt(msg.subject()));
    m.insert("date".into(), opt(msg.date().map(|d| d.to_rfc3339())));
    m.insert("message_id".into(), opt(msg.message_id()));
    m.insert(
        "in_reply_to".into(),
        opt(msg
            .in_reply_to()
            .map(|l| l.iter().collect::<Vec<_>>().join(" "))),
    );
    m.insert(
        "references".into(),
        opt(msg
            .references()
            .map(|l| l.iter().collect::<Vec<_>>().join(" "))),
    );
    m.insert("body".into(), opt(msg.body_text(0).map(|c| c.into_owned())));
    m.insert(
        "body_html".into(),
        opt(msg.body_html(0).map(|c| c.into_owned())),
    );
    let mut atts = Vec::new();
    let mut names = Vec::new();
    for p in msg.attachments() {
        let name = p.attachment_name().map(str::to_string);
        if let Some(n) = &name {
            names.push(n.clone());
        }
        let ct = p.content_type().map(|c| match c.subtype() {
            Some(s) => format!("{}/{s}", c.ctype()),
            None => c.ctype().to_string(),
        });
        let mut a = IndexMap::new();
        a.insert("name".into(), opt(name));
        a.insert("content_type".into(), opt(ct));
        a.insert("size".into(), Value::Int(p.decoded_len() as i64));
        atts.push(Value::Map(a));
    }
    m.insert("attachments".into(), Value::List(atts));
    m.insert(
        "attachment_names".into(),
        if names.is_empty() {
            Value::Null
        } else {
            Value::Text(names.join(", "))
        },
    );
    let mut headers: IndexMap<String, Value> = IndexMap::new();
    for h in msg.headers() {
        let raw = msg_bytes
            .get(h.offset_start() as usize..h.offset_end() as usize)
            .map(|b| String::from_utf8_lossy(b).trim().to_string())
            .unwrap_or_default();
        let name = h.name().to_string();
        match headers.get_mut(&name) {
            Some(Value::List(l)) => l.push(Value::Text(raw)),
            Some(prev) => {
                let p = std::mem::replace(prev, Value::Null);
                *prev = Value::List(vec![p, Value::Text(raw)]);
            }
            None => {
                headers.insert(name, Value::Text(raw));
            }
        }
    }
    m.insert("headers".into(), Value::Map(headers));
    let emlx = trailer
        .and_then(|t| super::plist::parse_plist(t).ok())
        .unwrap_or(Value::Null);
    let received = match &emlx {
        Value::Map(p) => match p.get("date-received") {
            Some(Value::Int(t)) => Some(mail_parser::DateTime::from_timestamp(*t)),
            Some(Value::Float(t)) => Some(mail_parser::DateTime::from_timestamp(*t as i64)),
            _ => None,
        },
        _ => None,
    }
    .or_else(|| msg.headers().all_received().find_map(|r| r.date()));
    m.insert("received".into(), opt(received.map(|d| d.to_rfc3339())));
    m.insert("emlx".into(), emlx);
    m.insert("size".into(), Value::Int(msg_bytes.len() as i64));
    Some(Value::Map(m))
}

impl Extractor for EmailExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        // Companion files of mail programs in mailbox folders (Thunderbird: `.msf` index,
        // filter rules, logs) are not messages.
        let name = ctx.entry.path.rsplit('/').next().unwrap_or("");
        if let Some((_, ext)) = name.rsplit_once('.')
            && NOT_MAIL_EXT.contains(&ext.to_ascii_lowercase().as_str())
        {
            return Ok(());
        }
        // Outlook PST/OST/MSG (ADR 0085): one row per item, see `outlook.rs`.
        if super::outlook::rows_if_outlook(file, spec, ctx, emit)?.is_some() {
            return Ok(());
        }
        // mbox: read message by message. Mailboxes are often several GiB in size; read entirely into
        // memory, everything after the memory limit was silently lost.
        let mut head = [0u8; 5];
        let mut got = 0;
        while got < head.len() {
            match file.read(&mut head[got..])? {
                0 => break,
                n => got += n,
            }
        }
        file.seek(std::io::SeekFrom::Start(0))?;
        if is_mbox(&head[..got]) {
            let mut i = 0usize;
            let mut unreadable = 0usize;
            let too_large = mbox_stream(file, MAX_IN_MEMORY as usize, &mut |offset, msg| {
                let index = i;
                i += 1;
                let Some(mut node) = parse_message(msg) else {
                    if msg.iter().any(|b| !b.is_ascii_whitespace() && *b != 0) {
                        unreadable += 1;
                    }
                    return Ok(());
                };
                if let Value::Map(m) = &mut node {
                    m.insert("mbox_offset".into(), Value::Int(offset as i64));
                    let status = mozilla_status(msg);
                    m.insert(
                        "mozilla_status".into(),
                        status.map_or(Value::Null, |s| Value::Int(i64::from(s))),
                    );
                    // X-Mozilla-Status 0x0008: deleted (still present until the folder is compacted).
                    m.insert(
                        "deleted".into(),
                        Value::Bool(status.is_some_and(|s| s & 0x0008 != 0)),
                    );
                }
                emit(Row {
                    source_ref: format!("mbox@{offset}"),
                    node,
                    key: None,
                    index: Some(index),
                })
            })?;
            // What was skipped is reported, never dropped silently.
            let mut skipped = Vec::new();
            if too_large > 0 {
                skipped.push(format!(
                    "{too_large} messages larger than {MAX_IN_MEMORY} bytes skipped"
                ));
            }
            if unreadable > 0 {
                skipped.push(format!("{unreadable} unreadable messages skipped"));
            }
            if !skipped.is_empty() {
                return Err(ExtractError::format(
                    "email",
                    format!("{} (remaining ones delivered)", skipped.join(", ")),
                ));
            }
            return Ok(());
        }
        // A single message beyond the memory limit would be parsed truncated: an error instead.
        let data = read_all(file, "email", ctx.entry.size)?;
        if data.is_empty() || data.iter().all(|&b| b == 0) {
            return Ok(());
        }
        let node = parse_message(&data)
            .ok_or_else(|| ExtractError::format("email", "no readable message"))?;
        emit(Row {
            source_ref: "message".to_string(),
            node,
            key: None,
            index: None,
        })
    }
}

/// Extensions of companion files in mailbox folders that are not messages.
const NOT_MAIL_EXT: &[&str] = &[
    "msf", "dat", "html", "htm", "json", "sqlite", "mab", "js", "ini", "log", "tmp", "lock", "bak",
];

/// mbox (RFC 4155): the file starts with a separator line `From …`.
fn is_mbox(data: &[u8]) -> bool {
    data.starts_with(b"From ")
}

/// Splits an mbox into messages: each starts after a line `From …` at the start of the file or after
/// an empty line. Yields (offset of the separator line, message without separator line).
pub fn mbox_messages(data: &[u8]) -> Vec<(usize, &[u8])> {
    let mut starts = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let line_end = data[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(data.len(), |i| pos + i + 1);
        let line = &data[pos..line_end];
        let after_blank =
            pos == 0 || data[..pos].ends_with(b"\n\n") || data[..pos].ends_with(b"\n\r\n");
        if after_blank && line.starts_with(b"From ") && line.len() < 512 {
            starts.push((pos, line_end));
        }
        pos = line_end;
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &(sep, body)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map_or(data.len(), |&(next, _)| next);
        let mut msg = &data[body.min(end)..end];
        // The empty line before the next separator line belongs to the format, not to the message.
        while let Some(rest) = msg.strip_suffix(b"\n") {
            msg = rest.strip_suffix(b"\r").unwrap_or(rest);
            if !msg.ends_with(b"\n") {
                break;
            }
        }
        if !msg.is_empty() {
            out.push((sep, msg));
        }
    }
    out
}

/// Receiver of [`mbox_stream`]: (offset of the separator line, message without separator line).
pub type MboxSink<'a> = dyn FnMut(u64, &[u8]) -> Result<(), ExtractError> + 'a;

/// Like [`mbox_messages`], but from a reader and without holding the file in memory: calls `f`
/// per message with (offset of the separator line, message without separator line). Messages over
/// `max_message` bytes are skipped; their number is the result.
pub fn mbox_stream(
    file: &mut dyn std::io::Read,
    max_message: usize,
    f: &mut MboxSink<'_>,
) -> Result<usize, ExtractError> {
    use std::io::{BufRead, Read};
    /// At most this much of a line at once (a "line" without a line break can be arbitrarily long).
    const CHUNK: u64 = 64 << 10;
    let mut r = std::io::BufReader::with_capacity(1 << 20, file);
    let mut line: Vec<u8> = Vec::new();
    let mut msg: Vec<u8> = Vec::new();
    // Offset of the separator line of the current message; `dropped`: it is too large.
    let mut sep: Option<u64> = None;
    let mut dropped = false;
    let mut too_large = 0usize;
    let mut pos = 0u64;
    let mut line_start = true;
    let mut after_blank = true;
    let mut flush = |sep: Option<u64>, dropped: bool, msg: &[u8]| -> Result<(), ExtractError> {
        let (Some(sep), false) = (sep, dropped) else {
            return Ok(());
        };
        // The empty line before the next separator line belongs to the format, not to the message.
        let mut msg = msg;
        while let Some(rest) = msg.strip_suffix(b"\n") {
            msg = rest.strip_suffix(b"\r").unwrap_or(rest);
            if !msg.ends_with(b"\n") {
                break;
            }
        }
        if msg.is_empty() {
            return Ok(());
        }
        f(sep, msg)
    };
    loop {
        line.clear();
        let n = (&mut r).take(CHUNK).read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if line_start && after_blank && line.starts_with(b"From ") && line.len() < 512 {
            flush(sep, dropped, &msg)?;
            msg.clear();
            sep = Some(pos);
            dropped = false;
        } else if sep.is_some() && !dropped {
            if msg.len() + line.len() > max_message {
                dropped = true;
                too_large += 1;
                msg = Vec::new();
            } else {
                msg.extend_from_slice(&line);
            }
        }
        after_blank = line_start && (line == b"\n" || line == b"\r\n");
        line_start = line.ends_with(b"\n");
        pos += n as u64;
    }
    flush(sep, dropped, &msg)?;
    Ok(too_large)
}

/// Value of `X-Mozilla-Status` (hexadecimal) in the header of a message.
fn mozilla_status(msg: &[u8]) -> Option<u16> {
    let head_end = msg
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| msg.windows(2).position(|w| w == b"\n\n"))
        .unwrap_or(msg.len().min(8192));
    let head = &msg[..head_end];
    for line in head.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.len() > 18 && line[..18].eq_ignore_ascii_case(b"X-Mozilla-Status: ") {
            let v = std::str::from_utf8(&line[18..]).ok()?.trim();
            return u16::from_str_radix(v, 16).ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mbox_splits_messages_and_reads_mozilla_status() {
        let mbox = b"From - Mon Oct 19 08:00:00 2026\r\n\
X-Mozilla-Status: 0001\r\n\
From: Ada <ada@example.org>\r\n\
Subject: First\r\n\
\r\n\
Hello\r\n\
>From the harbour\r\n\
\r\n\
From - Mon Oct 19 09:00:00 2026\r\n\
X-Mozilla-Status: 0009\r\n\
From: Bob <bob@example.org>\r\n\
Subject: Second\r\n\
\r\n\
Bye\r\n";
        assert!(is_mbox(mbox));
        let msgs = mbox_messages(mbox);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].0, 0);
        assert_eq!(mozilla_status(msgs[0].1), Some(1));
        assert_eq!(mozilla_status(msgs[1].1), Some(9));
        let Some(Value::Map(m)) = parse_message(msgs[1].1) else {
            panic!()
        };
        assert_eq!(m.get("subject"), Some(&Value::Text("Second".into())));
        let Some(Value::Map(m)) = parse_message(msgs[0].1) else {
            panic!()
        };
        assert!(matches!(m.get("body"), Some(Value::Text(t)) if t.contains(">From the harbour")));
    }

    fn streamed(data: &[u8], max: usize) -> (Vec<(usize, Vec<u8>)>, usize) {
        let mut out = Vec::new();
        let skipped = mbox_stream(&mut &data[..], max, &mut |off, m| {
            out.push((off as usize, m.to_vec()));
            Ok(())
        })
        .expect("stream");
        (out, skipped)
    }

    /// Reading message by message splits exactly like splitting in memory – also with
    /// lines longer than a read buffer, `From ` in the middle of the text and without a line end at
    /// the end.
    #[test]
    fn streaming_mbox_matches_in_memory_split() {
        let long = "x".repeat(200_000);
        let cases: Vec<Vec<u8>> = vec![
            b"From a\nSubject: 1\n\nBody\n\nFrom b\nSubject: 2\n\nBye".to_vec(),
            b"From a\r\nSubject: 1\r\n\r\nline\r\nFrom not a separator\r\n\r\n\r\n\r\nFrom b\r\n\r\nx\r\n\r\n".to_vec(),
            format!("From a\nSubject: 1\n\n{long}\nFrom inside\n\nFrom b\nS: 2\n\n{long}From c\n\nFrom d\nlast\n")
                .into_bytes(),
            format!("From a\nSubject: 1\n\n{long}\n\nFrom b\n\nFrom c\nS: 3\n").into_bytes(),
            b"From a\n".to_vec(),
        ];
        for data in cases {
            let want: Vec<(usize, Vec<u8>)> = mbox_messages(&data)
                .into_iter()
                .map(|(o, m)| (o, m.to_vec()))
                .collect();
            let (got, skipped) = streamed(&data, usize::MAX);
            assert_eq!(skipped, 0);
            assert_eq!(got.len(), want.len());
            assert!(got == want, "{}", String::from_utf8_lossy(&data[..60]));
        }
        // A message that is too large is skipped and counted; the others come through.
        let data = format!("From a\nSubject: 1\n\n{long}\n\nFrom b\nSubject: 2\n\nklein\n");
        let (got, skipped) = streamed(data.as_bytes(), 1000);
        assert_eq!(skipped, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, b"Subject: 2\n\nklein");
    }

    #[test]
    fn mbox_file_is_read_through_the_extractor() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("Inbox"),
            "From - Mon Oct 19 08:00:00 2026\nX-Mozilla-Status: 0009\nFrom: a@example.org\nSubject: Eins\n\nHallo\n\nFrom - Mon Oct 19 09:00:00 2026\nFrom: b@example.org\nSubject: Zwei\n\nTschau\n",
        )
        .expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("Inbox").expect("entry").clone();
        let spec: Source = serde_yaml::from_str("kind: email\npath_glob: Inbox").expect("spec");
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
        let mut f = img.open("Inbox").expect("open");
        let mut rows = Vec::new();
        EmailExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                rows.push(r);
                Ok(())
            })
            .expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].source_ref, "mbox@0");
        let Value::Map(m) = &rows[0].node else {
            panic!()
        };
        assert_eq!(m["subject"], Value::Text("Eins".into()));
        assert_eq!(m["deleted"], Value::Bool(true));
        let Value::Map(m) = &rows[1].node else {
            panic!()
        };
        assert_eq!(m["subject"], Value::Text("Zwei".into()));
        assert_eq!(rows[1].index, Some(1));
    }

    const MSG: &str = "From: =?UTF-8?Q?J=C3=B6rg_Beispiel?= <joerg@example.org>\r\n\
To: Ada <ada@example.org>, bob@example.org\r\n\
Subject: =?UTF-8?B?R3LDvMOfZQ==?=\r\n\
Date: Tue, 4 Nov 2025 10:15:00 +0100\r\n\
Message-ID: <abc@example.org>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Sch=C3=B6ne Gr=C3=BC=C3=9Fe\r\n\
--b\r\n\
Content-Type: application/pdf; name=\"plan.pdf\"\r\n\
Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b--\r\n";

    #[test]
    fn received_from_plist_else_topmost_received_header() {
        // iOS 17+: .emlx without length line and plist, only RFC 5322.
        let hops = "Received: from mx.example.org by in.example.net; Wed, 29 Nov 2023 19:41:07 +0100\r\n\
Received: from out.example.com by mx.example.org; Wed, 29 Nov 2023 19:40:00 +0100\r\n";
        let Some(Value::Map(m)) = parse_message(format!("{hops}{MSG}").as_bytes()) else {
            panic!("parse");
        };
        assert_eq!(
            m["received"],
            Value::Text("2023-11-29T19:41:07+01:00".into())
        );
        // Without Received headers and plist: no receive time.
        let Some(Value::Map(m)) = parse_message(MSG.as_bytes()) else {
            panic!("parse");
        };
        assert_eq!(m["received"], Value::Null);
        // The plist wins over the header.
        let plist = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>date-received</key><integer>1765015200</integer></dict></plist>\n";
        let body = format!("{hops}{MSG}");
        let emlx = format!("{}\n{body}{plist}", body.len());
        let Some(Value::Map(m)) = parse_message(emlx.as_bytes()) else {
            panic!("parse");
        };
        assert_eq!(m["received"], Value::Text("2025-12-06T10:00:00Z".into()));
    }

    #[test]
    fn eml_and_emlx() {
        let plist = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>flags</key><integer>8590195713</integer></dict></plist>\n";
        let emlx = format!("{}\n{MSG}{plist}", MSG.len());
        for (data, has_plist) in [(MSG.to_string(), false), (emlx, true)] {
            let Some(Value::Map(m)) = parse_message(data.as_bytes()) else {
                panic!("parse");
            };
            assert_eq!(
                m["from"],
                Value::Text("Jörg Beispiel <joerg@example.org>".into())
            );
            assert_eq!(m["from_address"], Value::Text("joerg@example.org".into()));
            assert_eq!(
                m["to"],
                Value::Text("Ada <ada@example.org>, bob@example.org".into())
            );
            assert_eq!(m["subject"], Value::Text("Grüße".into()));
            assert_eq!(m["date"], Value::Text("2025-11-04T10:15:00+01:00".into()));
            assert_eq!(m["message_id"], Value::Text("abc@example.org".into()));
            assert_eq!(m["body"], Value::Text("Schöne Grüße".into()));
            assert_eq!(m["attachment_names"], Value::Text("plan.pdf".into()));
            assert_eq!(
                matches!(m["emlx"], Value::Map(_)),
                has_plist,
                "{:?}",
                m["emlx"]
            );
        }
    }
}
