//! Outlook stores and messages in the source kind `email` (ADR 0085): PST and OST yield one
//! row per item of every folder, an MSG one row; embedded messages (forwarded as attachment)
//! are rows of their own. The columns are those of RFC 5322 messages (see `email.rs`) plus:
//!
//! `folder` (folder path in the store, e.g. `Top of Personal Folders/Inbox`), `item_id`
//! (`nid:0x00200024`, MSG: `msg`; embedded: `<parent>/att:<n>`), `embedded_in`,
//! `message_class` (`IPM.Note`, `IPM.Contact`, `IPM.Appointment` …), `read`, `draft`,
//! `importance` (0 low, 1 normal, 2 high), `sensitivity`, `conversation_topic`,
//! `created`, `modified`, `sent_representing`, `body_rtf` (decompressed RTF),
//! `attachment` (list of the paths of all attachments as files in the image, under `[mail]/…`;
//! as a `media_ref` field every one becomes a medium of the record) and in
//! `attachments` per entry also `path`, `method`, `embedded`, `content_id`.
//!
//! `date` is the submit time (`PidTagClientSubmitTime`), `received` the delivery time; both
//! ISO 8601 UTC. An item without a submit time (e.g. a draft) gets a substitute in `date`, and only
//! then `date_source` names it: the `Date` line of the internet headers, else the delivery time,
//! else the creation time. `headers` come from the internet headers stored with received mail.

use super::{Emit, ExtractCtx, ExtractError, Row};
use crate::value::Value;
use flown6_image::ReadSeek;
use flown6_image::mailbox::mail_path;
use flown6_mail::{Format, Item, mapi};
use indexmap::IndexMap;

/// Rows of an Outlook file, or `None` if the file is none (then RFC 5322/mbox applies).
pub fn rows_if_outlook(
    file: &mut dyn ReadSeek,
    spec: &flown6_catalog::Source,
    ctx: &ExtractCtx<'_>,
    emit: &mut Emit<'_>,
) -> Result<Option<()>, ExtractError> {
    let mut head = [0u8; 8];
    let mut got = 0;
    while got < head.len() {
        match file.read(&mut head[got..])? {
            0 => break,
            n => got += n,
        }
    }
    file.seek(std::io::SeekFrom::Start(0))?;
    let format = match flown6_mail::sniff(&head[..got]) {
        None => return Ok(None),
        Some(Format::Pst) => Format::Pst,
        Some(Format::Msg) => match flown6_mail::detect(file) {
            Some(f) => f,
            // A Compound File that is not a message (old Office document under a mail glob).
            None => return Ok(Some(())),
        },
    };
    let container = ctx.entry.path.clone();
    let mut index = 0usize;
    let mut failed: Option<ExtractError> = None;
    // `where: { item_kind: … }` (contacts, calendar …): skip other items of a store before they
    // are opened. Only a speed-up; the general `where` still applies to every row.
    let kind_re = spec
        .where_
        .get("item_kind")
        .and_then(|r| regex::Regex::new(r).ok());
    let keep = |class: &str| {
        kind_re
            .as_ref()
            .is_none_or(|re| re.is_match(mapi::item_kind(Some(class))))
    };
    let filter: Option<&dyn Fn(&str) -> bool> = kind_re.as_ref().map(|_| &keep as _);
    // One record's row (source panel): open only that message of the store. Its position
    // among all items is then unknown (`index` None) instead of wrong.
    let only = ctx.only_ref.and_then(flown6_mail::item_nid);
    let mut on_item = |item: flown6_mail::Item| {
        let row = Row {
            source_ref: item.id.clone(),
            node: item_node(&item, &container),
            key: None,
            index: only.is_none().then_some(index),
        };
        index += 1;
        match emit(row) {
            Ok(()) => true,
            Err(e) => {
                failed = Some(e);
                false
            }
        }
    };
    let summary = match only {
        Some(nid) => flown6_mail::walk_message_borrowed(file, format, nid, &mut on_item),
        None => flown6_mail::walk_borrowed(file, format, filter, &mut on_item),
    }
    .map_err(|e| ExtractError::format("email", e.to_string()))?;
    if let Some(e) = failed {
        return Err(e);
    }
    if summary.unread_nested > 0 {
        ctx.report.borrow_mut().note(format!(
            "Outlook: {} message(s) attached to an attached message are listed as attachments, but not read",
            summary.unread_nested
        ));
    }
    if summary.error_count > 0 || summary.partial_count > 0 {
        // The readable items are delivered; the rest is a file error with the reasons.
        let reasons = summary
            .errors
            .iter()
            .chain(&summary.partial)
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ExtractError::format(
            "email",
            if summary.error_count > 0 {
                format!(
                    "{} item(s) not readable, {} only partly readable (remaining ones delivered): {reasons}",
                    summary.error_count, summary.partial_count
                )
            } else {
                format!(
                    "{} item(s) only partly readable (all delivered, parts missing): {reasons}",
                    summary.partial_count
                )
            },
        ));
    }
    Ok(Some(()))
}

fn text(v: Option<String>) -> Value {
    v.map_or(Value::Null, Value::Text)
}

fn iso(secs: Option<i64>) -> Value {
    secs.map_or(Value::Null, |s| {
        Value::Text(mail_parser::DateTime::from_timestamp(s).to_rfc3339())
    })
}

/// `date_source`: where `date` comes from when the item has no submit time.
const DATE_FROM_HEADER: &str = "mail header (Date)";
const DATE_FROM_DELIVERY: &str = "delivery time";
const DATE_FROM_CREATION: &str = "creation time";

/// The row of an item.
fn item_node(item: &Item, container: &str) -> Value {
    let p = &item.props;
    // Internet headers of received mail: reply-to, ids and the raw header lines.
    let headers = p.text(mapi::TRANSPORT_HEADERS).and_then(|h| {
        let mut block = h.into_bytes();
        block.extend_from_slice(b"\r\n\r\n");
        super::email::parse_message(&block)
    });
    let hget = |k: &str| match &headers {
        Some(Value::Map(m)) => m.get(k).cloned().filter(|v| !matches!(v, Value::Null)),
        _ => None,
    };
    let mut m = IndexMap::new();
    let sender_name = p.text(mapi::SENDER_NAME);
    let sender_addr = p
        .text(mapi::SENDER_SMTP)
        .or_else(|| p.text(mapi::SENDER_EMAIL).filter(|a| a.contains('@')))
        .or_else(|| match hget("from_address") {
            Some(Value::Text(t)) => Some(t),
            _ => None,
        });
    let from = match (&sender_name, &sender_addr) {
        (Some(n), Some(a)) if n != a => Some(format!("{n} <{a}>")),
        (Some(n), _) => Some(n.clone()),
        (None, Some(a)) => Some(a.clone()),
        (None, None) => None,
    };
    m.insert("from".into(), text(from));
    m.insert("from_name".into(), text(sender_name));
    m.insert("from_address".into(), text(sender_addr));
    let by_kind = |k: i32, fallback: u16| {
        let list: Vec<String> = item
            .recipients
            .iter()
            .filter(|r| r.kind.map(|x| x & 0x0FFF_FFFF) == Some(k))
            .filter_map(|r| r.display())
            .collect();
        if list.is_empty() {
            text(p.text(fallback))
        } else {
            Value::Text(list.join(", "))
        }
    };
    m.insert("to".into(), by_kind(1, mapi::DISPLAY_TO));
    m.insert("cc".into(), by_kind(2, mapi::DISPLAY_CC));
    m.insert("bcc".into(), by_kind(3, mapi::DISPLAY_BCC));
    m.insert("reply_to".into(), hget("reply_to").unwrap_or(Value::Null));
    m.insert("subject".into(), text(p.text(mapi::SUBJECT)));
    let header_date = || match hget("date") {
        Some(Value::Text(t)) => crate::time::parse_iso(&t).ok().and_then(|(local, off)| {
            let ns = local - i128::from(off.unwrap_or(0)) * 1_000_000_000;
            i64::try_from(ns.div_euclid(1_000_000_000)).ok()
        }),
        _ => None,
    };
    let (date, source) = match p.unix_time(mapi::CLIENT_SUBMIT_TIME) {
        Some(t) => (Some(t), None),
        None => [
            (header_date(), DATE_FROM_HEADER),
            (p.unix_time(mapi::MESSAGE_DELIVERY_TIME), DATE_FROM_DELIVERY),
            (p.unix_time(mapi::CREATION_TIME), DATE_FROM_CREATION),
        ]
        .into_iter()
        .find(|(t, _)| t.is_some())
        .map_or((None, None), |(t, s)| (t, Some(s))),
    };
    m.insert("date".into(), iso(date));
    m.insert("date_source".into(), text(source.map(str::to_string)));
    m.insert(
        "message_id".into(),
        p.text(mapi::INTERNET_MESSAGE_ID)
            .map(Value::Text)
            .or_else(|| hget("message_id"))
            .unwrap_or(Value::Null),
    );
    m.insert(
        "in_reply_to".into(),
        p.text(mapi::IN_REPLY_TO)
            .map(Value::Text)
            .or_else(|| hget("in_reply_to"))
            .unwrap_or(Value::Null),
    );
    m.insert(
        "references".into(),
        p.text(mapi::REFERENCES)
            .map(Value::Text)
            .or_else(|| hget("references"))
            .unwrap_or(Value::Null),
    );
    m.insert("body".into(), text(p.body_text()));
    m.insert("body_html".into(), text(p.body_html()));
    m.insert("body_rtf".into(), text(p.rtf()));
    let mut atts = Vec::new();
    let mut names = Vec::new();
    let mut files = Vec::new();
    for a in &item.attachments {
        names.push(a.file_name.clone());
        let path = a.size.map(|_| mail_path(container, &a.path));
        if let Some(p) = &path {
            files.push(Value::Text(p.clone()));
        }
        let mut x = IndexMap::new();
        x.insert("name".into(), Value::Text(a.file_name.clone()));
        x.insert(
            "content_type".into(),
            text(a.props.text(mapi::ATTACH_MIME_TAG)),
        );
        x.insert(
            "size".into(),
            a.size
                .and_then(|s| i64::try_from(s).ok())
                .or_else(|| a.props.int(mapi::ATTACH_SIZE))
                .map_or(Value::Null, Value::Int),
        );
        x.insert("path".into(), text(path));
        x.insert("method".into(), a.method().map_or(Value::Null, Value::Int));
        x.insert("embedded".into(), Value::Bool(a.embedded));
        x.insert(
            "content_id".into(),
            text(a.props.text(mapi::ATTACH_CONTENT_ID)),
        );
        atts.push(Value::Map(x));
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
    // All attachments that are files (for a `media_ref` field: each becomes a medium of the
    // record, canonical layer 4.4).
    m.insert(
        "attachment".into(),
        if files.is_empty() {
            Value::Null
        } else {
            Value::List(files)
        },
    );
    m.insert(
        "headers".into(),
        hget("headers").unwrap_or_else(|| Value::Map(IndexMap::new())),
    );
    m.insert(
        "received".into(),
        iso(p.unix_time(mapi::MESSAGE_DELIVERY_TIME)),
    );
    m.insert(
        "size".into(),
        p.int(mapi::MESSAGE_SIZE).map_or(Value::Null, Value::Int),
    );
    m.insert("folder".into(), Value::Text(item.folder.clone()));
    m.insert("item_id".into(), Value::Text(item.id.clone()));
    m.insert("embedded_in".into(), text(item.embedded_in.clone()));
    m.insert("message_class".into(), text(p.text(mapi::MESSAGE_CLASS)));
    let flags = p.int(mapi::MESSAGE_FLAGS);
    m.insert(
        "read".into(),
        flags.map_or(Value::Null, |f| Value::Bool(f & mapi::MSGFLAG_READ != 0)),
    );
    m.insert(
        "draft".into(),
        flags.map_or(Value::Null, |f| Value::Bool(f & mapi::MSGFLAG_UNSENT != 0)),
    );
    m.insert(
        "importance".into(),
        p.int(mapi::IMPORTANCE).map_or(Value::Null, Value::Int),
    );
    m.insert(
        "sensitivity".into(),
        p.int(mapi::SENSITIVITY).map_or(Value::Null, Value::Int),
    );
    m.insert(
        "conversation_topic".into(),
        text(p.text(mapi::CONVERSATION_TOPIC)),
    );
    m.insert("created".into(), iso(p.unix_time(mapi::CREATION_TIME)));
    m.insert(
        "modified".into(),
        iso(p.unix_time(mapi::LAST_MODIFICATION_TIME)),
    );
    m.insert("sent_representing".into(), representing(p));
    kind_fields(item, &mut m);
    Value::Map(m)
}

/// The mailbox an item was sent for: `Name <address>`, the name or the address.
fn representing(p: &mapi::Props) -> Value {
    let name = p.text(mapi::SENT_REPRESENTING_NAME);
    let addr = p.text(mapi::SENT_REPRESENTING_SMTP).or_else(|| {
        p.text(mapi::SENT_REPRESENTING_EMAIL)
            .filter(|a| a.contains('@'))
    });
    text(match (name, addr) {
        (Some(n), Some(a)) if n != a => Some(format!("{n} <{a}>")),
        (n, a) => n.or(a),
    })
}

/// Fields of contacts, appointments and tasks (MS-OXOCNTC, MS-OXOCAL, MS-OXOTASK); `item_kind`
/// tells which apply. Empty for messages.
fn kind_fields(item: &Item, m: &mut IndexMap<String, Value>) {
    let p = &item.props;
    let kind = mapi::item_kind(p.text(mapi::MESSAGE_CLASS).as_deref());
    m.insert("item_kind".into(), Value::Text(kind.into()));
    let mut put = |k: &str, v: Value| {
        m.insert(k.into(), v);
    };
    let int = |v: Option<i64>| v.map_or(Value::Null, Value::Int);
    let flag = |v: Option<i64>| v.map_or(Value::Null, |x| Value::Bool(x != 0));
    match kind {
        "contact" => {
            put("display_name", text(p.text(mapi::DISPLAY_NAME)));
            put("given_name", text(p.text(mapi::GIVEN_NAME)));
            put("middle_name", text(p.text(mapi::MIDDLE_NAME)));
            put("surname", text(p.text(mapi::SURNAME)));
            put("nickname", text(p.text(mapi::NICKNAME)));
            put("company", text(p.text(mapi::COMPANY_NAME)));
            put("job_title", text(p.text(mapi::JOB_TITLE)));
            put("department", text(p.text(mapi::DEPARTMENT)));
            put("phone_mobile", text(p.text(mapi::MOBILE_PHONE)));
            put("phone_business", text(p.text(mapi::BUSINESS_PHONE)));
            put("phone_home", text(p.text(mapi::HOME_PHONE)));
            put("phone_other", text(p.text(mapi::OTHER_PHONE)));
            put("fax", text(p.text(mapi::BUSINESS_FAX)));
            let mails: Vec<String> = [
                mapi::LID_EMAIL1_ADDRESS,
                mapi::LID_EMAIL2_ADDRESS,
                mapi::LID_EMAIL3_ADDRESS,
            ]
            .into_iter()
            .filter_map(|k| p.named_text(k))
            .collect();
            put("email", text(mails.first().cloned()));
            put(
                "emails",
                if mails.is_empty() {
                    Value::Null
                } else {
                    Value::Text(mails.join(", "))
                },
            );
            put("im_address", text(p.named_text(mapi::LID_IM_ADDRESS)));
            put("birthday", iso(p.unix_time(mapi::BIRTHDAY)));
            put("home_address", text(p.named_text(mapi::LID_HOME_ADDRESS)));
            put(
                "work_address",
                text(
                    p.named_text(mapi::LID_WORK_ADDRESS)
                        .or_else(|| p.text(mapi::POSTAL_ADDRESS)),
                ),
            );
        }
        "appointment" => {
            let start = p
                .named_time(mapi::LID_APPT_START)
                .or_else(|| p.named_time(mapi::LID_COMMON_START))
                .or_else(|| p.unix_time(mapi::START_DATE));
            let end = p
                .named_time(mapi::LID_APPT_END)
                .or_else(|| p.named_time(mapi::LID_COMMON_END))
                .or_else(|| p.unix_time(mapi::END_DATE));
            put("start", iso(start));
            put("end", iso(end));
            put("location", text(p.named_text(mapi::LID_LOCATION)));
            // The organizer is the mailbox the item is sent for (MS-OXOCAL); no named property.
            put("organizer", representing(p));
            put("all_day", flag(p.named_int(mapi::LID_ALL_DAY)));
            put("recurring", flag(p.named_int(mapi::LID_RECURRING)));
            put("busy_status", int(p.named_int(mapi::LID_BUSY_STATUS)));
            put("reminder", iso(p.named_time(mapi::LID_REMINDER_TIME)));
        }
        "task" => {
            put(
                "start",
                iso(p
                    .named_time(mapi::LID_TASK_START)
                    .or_else(|| p.unix_time(mapi::START_DATE))),
            );
            put(
                "due",
                iso(p
                    .named_time(mapi::LID_TASK_DUE)
                    .or_else(|| p.unix_time(mapi::END_DATE))),
            );
            put("completed", flag(p.named_int(mapi::LID_TASK_COMPLETE)));
            put("completed_at", iso(p.named_time(mapi::LID_TASK_DONE_DATE)));
            put(
                "percent_complete",
                match p.named.get(&mapi::LID_TASK_PERCENT) {
                    Some(mapi::Prop::Float(f)) => Value::Float(f * 100.0),
                    _ => Value::Null,
                },
            );
            put("task_status", int(p.named_int(mapi::LID_TASK_STATUS)));
            put("reminder", iso(p.named_time(mapi::LID_REMINDER_TIME)));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Organizer of an appointment: the mailbox it is sent for.
    #[test]
    fn appointment_organizer() {
        let mut props = mapi::Props::default();
        let mut put = |k, v: &str| props.insert(k, mapi::Prop::Text(v.into()));
        put(mapi::MESSAGE_CLASS, "IPM.Appointment");
        put(mapi::SENT_REPRESENTING_NAME, "Quorvin Testperson");
        put(mapi::SENT_REPRESENTING_SMTP, "quorvin@example.invalid");
        let item = Item {
            folder: "Calendar".into(),
            id: "nid:0x00200024".into(),
            dir: "Calendar/x".into(),
            embedded_in: None,
            props,
            recipients: Vec::new(),
            attachments: Vec::new(),
        };
        let Value::Map(m) = item_node(&item, "a.pst") else {
            panic!("map")
        };
        assert_eq!(
            m["organizer"],
            Value::Text("Quorvin Testperson <quorvin@example.invalid>".into())
        );
    }

    /// Without a submit time `date` is a substitute and `date_source` names it; a real submit
    /// time is not marked.
    #[test]
    fn substitute_for_the_submit_time_is_marked() {
        // 2020-01-01T00:00:00Z plus `hours`, as FILETIME.
        let time = |hours: i64| mapi::Prop::Time(132_223_104_000_000_000 + hours * 36_000_000_000);
        let headers = |date: &str| {
            mapi::Prop::Text(format!("From: a@example.invalid\r\n{date}Subject: x\r\n"))
        };
        let row = |set: Vec<(u16, mapi::Prop)>| {
            let mut props = mapi::Props::default();
            for (k, v) in set {
                props.insert(k, v);
            }
            let item = Item {
                folder: "Inbox".into(),
                id: "nid:0x00200024".into(),
                dir: "Inbox/x".into(),
                embedded_in: None,
                props,
                recipients: Vec::new(),
                attachments: Vec::new(),
            };
            let Value::Map(m) = item_node(&item, "a.pst") else {
                panic!("map")
            };
            (m["date"].clone(), m["date_source"].clone())
        };
        let t = |s: &str| Value::Text(s.into());
        let (submit, delivery, creation) = (
            (mapi::CLIENT_SUBMIT_TIME, time(1)),
            (mapi::MESSAGE_DELIVERY_TIME, time(2)),
            (mapi::CREATION_TIME, time(3)),
        );
        let header = (
            mapi::TRANSPORT_HEADERS,
            headers("Date: Wed, 1 Jan 2020 06:00:00 +0200\r\n"),
        );
        assert_eq!(
            row(vec![
                submit,
                header.clone(),
                delivery.clone(),
                creation.clone()
            ]),
            (t("2020-01-01T01:00:00Z"), Value::Null)
        );
        assert_eq!(
            row(vec![header, delivery.clone(), creation.clone()]),
            (t("2020-01-01T04:00:00Z"), t("mail header (Date)"))
        );
        // Headers without a usable date.
        let empty = (mapi::TRANSPORT_HEADERS, headers(""));
        assert_eq!(
            row(vec![empty, delivery, creation.clone()]),
            (t("2020-01-01T02:00:00Z"), t("delivery time"))
        );
        assert_eq!(
            row(vec![creation]),
            (t("2020-01-01T03:00:00Z"), t("creation time"))
        );
        assert_eq!(row(vec![]), (Value::Null, Value::Null));
    }

    #[test]
    fn msg_row() {
        let data = flown6_mail::msg::build::message(
            "Quarterly report",
            "Hello Ann",
            ("report.txt", b"numbers"),
            Some("Forwarded one"),
            132_223_104_000_000_000,
        )
        .expect("build");
        let mut items = Vec::new();
        flown6_mail::walk(
            Box::new(std::io::Cursor::new(data)),
            Format::Msg,
            &mut |i| {
                items.push(i);
                true
            },
        )
        .expect("walk");
        let Value::Map(m) = item_node(&items[0], "Users/a/Desktop/q.msg") else {
            panic!("map")
        };
        assert_eq!(m["subject"], Value::Text("Quarterly report".into()));
        assert_eq!(
            m["from"],
            Value::Text("Quorvin Testperson <quorvin@example.invalid>".into())
        );
        assert_eq!(
            m["to"],
            Value::Text("Ann Example <ann@example.invalid>".into())
        );
        assert_eq!(m["date"], Value::Text("2020-01-01T00:00:00Z".into()));
        assert_eq!(m["date_source"], Value::Null);
        assert_eq!(m["read"], Value::Bool(true));
        assert_eq!(
            m["attachment"],
            Value::List(vec![Value::Text(
                "[mail]/Users/a/Desktop/q.msg/report.txt".into()
            )])
        );
        assert_eq!(
            m["attachment_names"],
            Value::Text("report.txt, forwarded.msg".into())
        );
        let Value::Map(e) = item_node(&items[1], "Users/a/Desktop/q.msg") else {
            panic!("map")
        };
        assert_eq!(e["embedded_in"], Value::Text("msg".into()));
        assert_eq!(
            e["attachment"],
            Value::List(vec![Value::Text(
                "[mail]/Users/a/Desktop/q.msg/forwarded.msg/inner.txt".into()
            )])
        );
    }
}
