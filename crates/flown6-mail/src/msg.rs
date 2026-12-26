//! Outlook `.msg` files (MS-OXMSG): a Compound File with the property stream
//! `__properties_version1.0`, variable-size properties in `__substg1.0_<ID><TYPE>` streams,
//! recipient storages `__recip_version1.0_#n`, attachment storages `__attach_version1.0_#n`;
//! an embedded message is the storage `__substg1.0_3701000D` of its attachment.

use crate::mapi::{self, Prop, Props};
use crate::{Attachment, Item, Locator, MailError, ReadSeek, Recipient, Result, Summary};
use std::io::Read;

type Cfb = cfb::CompoundFile<Box<dyn ReadSeek>>;

const PROPS: &str = "__properties_version1.0";
const RECIP: &str = "__recip_version1.0_#";
const ATTACH: &str = "__attach_version1.0_#";
const EMBEDDED: &str = "__substg1.0_3701000D";
const NAMEID: &str = "__nameid_version1.0";
/// Variable-size properties larger than this are not loaded (attachment data is read on demand).
const MAX_PROP: u64 = 64 << 20;
const MAX_EMBED: usize = 8;

/// Is this Compound File a message? (Old Office documents share the container.)
pub fn is_msg<R: Read + std::io::Seek + ?Sized>(r: &mut R) -> bool {
    let Ok(c) = cfb::CompoundFile::open(r) else {
        return false;
    };
    c.is_stream(format!("/{PROPS}"))
        && c.read_root_storage()
            .any(|e| e.name().starts_with("__substg1.0_"))
}

pub fn walk(reader: Box<dyn ReadSeek>, on_item: &mut dyn FnMut(Item) -> bool) -> Result<Summary> {
    let mut c =
        cfb::CompoundFile::open(reader).map_err(|e| MailError::Format(format!("MSG: {e}")))?;
    if !c.is_stream(format!("/{PROPS}")) {
        return Err(MailError::Format("MSG: no property stream".into()));
    }
    let mut sum = Summary::default();
    let mut items = Vec::new();
    read_item(&mut c, "", 32, "msg", "", None, 0, &mut items, &mut sum)?;
    for it in items {
        if !crate::deliver(on_item, it, &mut sum) {
            break;
        }
    }
    Ok(sum)
}

pub fn attachment_data(reader: Box<dyn ReadSeek>, storage: &str) -> Result<Vec<u8>> {
    let mut c =
        cfb::CompoundFile::open(reader).map_err(|e| MailError::Format(format!("MSG: {e}")))?;
    let path = format!("{storage}/__substg1.0_37010102");
    let mut s = c
        .open_stream(&path)
        .map_err(|_| MailError::NotFound(path.clone()))?;
    let mut v = Vec::new();
    s.read_to_end(&mut v)?;
    Ok(v)
}

/// Reads the item in `storage` (empty = root) and its embedded messages into `out`.
#[allow(clippy::too_many_arguments)]
fn read_item(
    c: &mut Cfb,
    storage: &str,
    header: usize,
    id: &str,
    dir: &str,
    parent: Option<&str>,
    depth: usize,
    out: &mut Vec<Item>,
    sum: &mut Summary,
) -> Result<()> {
    let mut props = read_props(c, storage, header)?;
    props.resolve_code_page();
    // Named properties: the map lies at the root, also for embedded messages.
    name_map(c).resolve(&mut props);
    let (recips, atts) = children(c, storage);
    let recipients = recips
        .iter()
        .filter_map(|s| match read_props(c, s, 8) {
            Ok(mut p) => {
                p.code_page = props.code_page;
                Some(Recipient {
                    kind: p
                        .int(mapi::RECIPIENT_TYPE)
                        .and_then(|k| i32::try_from(k).ok()),
                    name: p.text(mapi::DISPLAY_NAME),
                    address: p.text(mapi::EMAIL_ADDRESS),
                    smtp: p.text(mapi::SMTP_ADDRESS),
                })
            }
            Err(e) => {
                sum.error(format!("{s}: {e}"));
                None
            }
        })
        .collect();
    let mut attachments = Vec::new();
    for (index, s) in atts.iter().enumerate() {
        let mut p = match read_props(c, s, 8) {
            Ok(p) => p,
            Err(e) => {
                sum.error(format!("{s}: {e}"));
                Props::default()
            }
        };
        if p.code_page.is_none() {
            p.code_page = props.code_page;
        }
        let data = format!("{s}/__substg1.0_37010102");
        let size = c
            .entry(&data)
            .ok()
            .filter(|e| e.is_stream())
            .map(|e| e.len());
        let embedded = c.is_storage(format!("{s}/{EMBEDDED}"));
        attachments.push(Attachment {
            index,
            file_name: String::new(),
            path: String::new(),
            props: p,
            size,
            locator: size.map(|_| Locator::Msg { storage: s.clone() }),
            embedded,
        });
    }
    crate::name_attachments(dir, &mut attachments);
    let embeds: Vec<(usize, String, String)> = attachments
        .iter()
        .filter(|a| a.embedded)
        .map(|a| {
            (
                a.index,
                format!("{}/{EMBEDDED}", atts[a.index]),
                a.path.clone(),
            )
        })
        .collect();
    out.push(Item {
        folder: String::new(),
        id: id.to_string(),
        dir: dir.to_string(),
        embedded_in: parent.map(str::to_string),
        props,
        recipients,
        attachments,
    });
    if depth < MAX_EMBED {
        for (index, st, edir) in embeds {
            let eid = format!("{id}/att:{index}");
            if let Err(e) = read_item(c, &st, 24, &eid, &edir, Some(id), depth + 1, out, sum) {
                sum.error(format!("{eid}: {e}"));
            }
        }
    }
    Ok(())
}

/// The name-to-id map of the message (`__nameid_version1.0`: GUID and entry streams).
fn name_map(c: &mut Cfb) -> mapi::NameMap {
    let mut read = |name: &str| {
        let mut v = Vec::new();
        if let Ok(mut st) = c.open_stream(format!("/{NAMEID}/{name}")) {
            let _ = st.read_to_end(&mut v);
        }
        v
    };
    let guids = read("__substg1.0_00020102");
    let entries = read("__substg1.0_00030102");
    mapi::NameMap::parse(&guids, &entries)
}

/// Recipient and attachment storages directly below `storage`, sorted by number.
fn children(c: &Cfb, storage: &str) -> (Vec<String>, Vec<String>) {
    let base = if storage.is_empty() {
        "/".to_string()
    } else {
        storage.to_string()
    };
    let mut recips = Vec::new();
    let mut atts = Vec::new();
    if let Ok(entries) = c.read_storage(&base) {
        for e in entries {
            if !e.is_storage() {
                continue;
            }
            let full = format!("{}/{}", storage, e.name());
            if e.name().starts_with(RECIP) {
                recips.push(full);
            } else if e.name().starts_with(ATTACH) {
                atts.push(full);
            }
        }
    }
    recips.sort();
    atts.sort();
    (recips, atts)
}

/// The properties of a storage: fixed-size values from the property stream, variable-size
/// ones from their streams. Attachment data (`0x3701`) is not loaded.
fn read_props(c: &mut Cfb, storage: &str, header: usize) -> Result<Props> {
    let mut raw = Vec::new();
    c.open_stream(format!("{storage}/{PROPS}"))
        .map_err(|e| MailError::Format(format!("{storage}: {e}")))?
        .read_to_end(&mut raw)?;
    let mut p = Props::default();
    for entry in raw.get(header..).unwrap_or_default().as_chunks::<16>().0 {
        let tag = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let ty = (tag & 0xFFFF) as u16;
        let id = (tag >> 16) as u16;
        let v = &entry[8..16];
        let i32v = || i32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        let i64v = || i64::from_le_bytes([v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]]);
        let val = match ty {
            0x0002 => Some(Prop::Int(i64::from(i16::from_le_bytes([v[0], v[1]])))),
            0x0003 => Some(Prop::Int(i64::from(i32v()))),
            0x0004 => Some(Prop::Float(f64::from(f32::from_le_bytes([
                v[0], v[1], v[2], v[3],
            ])))),
            0x0005 | 0x0007 => Some(Prop::Float(f64::from_bits(i64v() as u64))),
            0x0006 | 0x0014 => Some(Prop::Int(i64v())),
            0x000B => Some(Prop::Bool(v[0] != 0)),
            0x0040 => Some(Prop::Time(i64v())),
            0x001E | 0x001F | 0x0102 if id != mapi::ATTACH_DATA => {
                stream(c, storage, id, ty).map(|b| match ty {
                    0x001F => Prop::Text(utf16(&b)),
                    0x001E => Prop::Text8(b),
                    _ => Prop::Bytes(b),
                })
            }
            _ => None,
        };
        if let Some(x) = val {
            p.insert(id, x);
        }
    }
    Ok(p)
}

fn stream(c: &mut Cfb, storage: &str, id: u16, ty: u16) -> Option<Vec<u8>> {
    let path = format!("{storage}/__substg1.0_{id:04X}{ty:04X}");
    let len = c.entry(&path).ok()?.len();
    if len > MAX_PROP {
        return None;
    }
    let mut v = Vec::with_capacity(len as usize);
    c.open_stream(&path).ok()?.read_to_end(&mut v).ok()?;
    Some(v)
}

fn utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Builds a small `.msg` in memory (tests and fixtures): subject, body, sender, one
/// recipient, one attachment and optionally an embedded message.
#[doc(hidden)]
pub mod build {
    use std::io::{Cursor, Write};

    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn put_props(
        c: &mut cfb::CompoundFile<Cursor<Vec<u8>>>,
        storage: &str,
        header: usize,
        strings: &[(u16, &str)],
        ints: &[(u16, u16, i64)],
        binaries: &[(u16, &[u8])],
    ) -> std::io::Result<()> {
        let mut props = vec![0u8; header];
        for (id, s) in strings {
            let data = utf16z(s);
            let tag = (u32::from(*id) << 16) | 0x001F;
            props.extend_from_slice(&tag.to_le_bytes());
            props.extend_from_slice(&6u32.to_le_bytes());
            props.extend_from_slice(&((data.len() + 2) as u32).to_le_bytes());
            props.extend_from_slice(&0u32.to_le_bytes());
            c.create_stream(format!("{storage}/__substg1.0_{id:04X}001F"))?
                .write_all(&data)?;
        }
        for (id, ty, v) in ints {
            let tag = (u32::from(*id) << 16) | u32::from(*ty);
            props.extend_from_slice(&tag.to_le_bytes());
            props.extend_from_slice(&6u32.to_le_bytes());
            props.extend_from_slice(&v.to_le_bytes());
        }
        for (id, b) in binaries {
            let tag = (u32::from(*id) << 16) | 0x0102;
            props.extend_from_slice(&tag.to_le_bytes());
            props.extend_from_slice(&6u32.to_le_bytes());
            props.extend_from_slice(&(b.len() as u32).to_le_bytes());
            props.extend_from_slice(&0u32.to_le_bytes());
            c.create_stream(format!("{storage}/__substg1.0_{id:04X}0102"))?
                .write_all(b)?;
        }
        c.create_stream(format!("{storage}/__properties_version1.0"))?
            .write_all(&props)?;
        Ok(())
    }

    /// A message as described above. `filetime` is used for submit and delivery time.
    pub fn message(
        subject: &str,
        body: &str,
        attachment: (&str, &[u8]),
        embedded_subject: Option<&str>,
        filetime: i64,
    ) -> std::io::Result<Vec<u8>> {
        let mut c = cfb::CompoundFile::create(Cursor::new(Vec::new()))?;
        message_into(&mut c, "", 32, subject, body, attachment, filetime)?;
        if let Some(es) = embedded_subject {
            let st = "/__attach_version1.0_#00000001";
            c.create_storage(st)?;
            put_props(
                &mut c,
                st,
                8,
                &[(0x3707, "forwarded.msg")],
                &[(0x3705, 0x0003, 5)],
                &[],
            )?;
            let es_st = format!("{st}/__substg1.0_3701000D");
            c.create_storage(&es_st)?;
            message_into(
                &mut c,
                &es_st,
                24,
                es,
                "inner body",
                ("inner.txt", b"inner"),
                filetime,
            )?;
        }
        c.flush()?;
        Ok(c.into_inner().into_inner())
    }

    /// A contact (`IPM.Contact`) with name, company, phone and e-mail address 1 – the
    /// address as named property (`PidLidEmail1EmailAddress`, tag 0x8000 via the name map).
    pub fn contact(
        given: &str,
        surname: &str,
        email: &str,
        phone: &str,
    ) -> std::io::Result<Vec<u8>> {
        let mut c = cfb::CompoundFile::create(Cursor::new(Vec::new()))?;
        let display = format!("{given} {surname}");
        put_props(
            &mut c,
            "",
            32,
            &[
                (0x001A, "IPM.Contact"),
                (0x3001, &display),
                (0x0037, &display),
                (0x3A06, given),
                (0x3A11, surname),
                (0x3A16, "Example Ltd"),
                (0x3A1C, phone),
                (0x8000, email),
            ],
            &[(0x3FFD, 0x0003, 65001)],
            &[],
        )?;
        c.create_storage("/__nameid_version1.0")?;
        let guid = crate::mapi::PSETID_ADDRESS;
        let mut entry = Vec::new();
        entry.extend_from_slice(&0x8083u32.to_le_bytes());
        entry.extend_from_slice(&(3u16 << 1).to_le_bytes());
        entry.extend_from_slice(&0u16.to_le_bytes());
        for (name, data) in [
            ("__substg1.0_00020102", guid.to_vec()),
            ("__substg1.0_00030102", entry),
            ("__substg1.0_00040102", Vec::new()),
        ] {
            c.create_stream(format!("/__nameid_version1.0/{name}"))?
                .write_all(&data)?;
        }
        c.flush()?;
        Ok(c.into_inner().into_inner())
    }

    fn message_into(
        c: &mut cfb::CompoundFile<Cursor<Vec<u8>>>,
        storage: &str,
        header: usize,
        subject: &str,
        body: &str,
        attachment: (&str, &[u8]),
        filetime: i64,
    ) -> std::io::Result<()> {
        put_props(
            c,
            storage,
            header,
            &[
                (0x0037, subject),
                (0x1000, body),
                (0x0C1A, "Quorvin Testperson"),
                (0x5D01, "quorvin@example.invalid"),
                (0x0E04, "Ann Example"),
                (0x001A, "IPM.Note"),
                (0x1035, "<synthetic-1@example.invalid>"),
            ],
            &[
                (0x0039, 0x0040, filetime),
                (0x0E06, 0x0040, filetime),
                (0x0E07, 0x0003, 0x11),
                (0x3FFD, 0x0003, 65001),
            ],
            &[],
        )?;
        let r = format!("{storage}/__recip_version1.0_#00000000");
        c.create_storage(&r)?;
        put_props(
            c,
            &r,
            8,
            &[(0x3001, "Ann Example"), (0x39FE, "ann@example.invalid")],
            &[(0x0C15, 0x0003, 1)],
            &[],
        )?;
        let a = format!("{storage}/__attach_version1.0_#00000000");
        c.create_storage(&a)?;
        put_props(
            c,
            &a,
            8,
            &[(0x3707, attachment.0), (0x370E, "text/plain")],
            &[
                (0x3705, 0x0003, 1),
                (0x0E20, 0x0003, attachment.1.len() as i64),
            ],
            &[(0x3701, attachment.1)],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_built_message() {
        let data = build::message(
            "Quarterly report",
            "Hello Ann",
            ("report.txt", b"numbers"),
            Some("Forwarded one"),
            132_223_104_000_000_000,
        )
        .expect("build");
        assert_eq!(
            crate::detect(&mut Cursor::new(data.clone())),
            Some(crate::Format::Msg)
        );
        let mut items = Vec::new();
        let sum = walk(Box::new(Cursor::new(data.clone())), &mut |i| {
            items.push(i);
            true
        })
        .expect("walk");
        assert_eq!(sum.error_count, 0, "{:?}", sum.errors);
        assert_eq!(items.len(), 2);
        let m = &items[0];
        assert_eq!(
            m.props.text(mapi::SUBJECT).as_deref(),
            Some("Quarterly report")
        );
        assert_eq!(m.props.body_text().as_deref(), Some("Hello Ann"));
        assert_eq!(
            m.props.unix_time(mapi::CLIENT_SUBMIT_TIME),
            Some(1_577_836_800)
        );
        assert_eq!(
            m.recipients[0].display().as_deref(),
            Some("Ann Example <ann@example.invalid>")
        );
        assert_eq!(m.attachments.len(), 2);
        assert_eq!(m.attachments[0].path, "report.txt");
        assert_eq!(m.attachments[0].size, Some(7));
        assert!(m.attachments[1].embedded);
        assert_eq!(m.attachments[1].path, "forwarded.msg");
        let inner = &items[1];
        assert_eq!(inner.embedded_in.as_deref(), Some("msg"));
        assert_eq!(
            inner.props.text(mapi::SUBJECT).as_deref(),
            Some("Forwarded one")
        );
        assert_eq!(inner.attachments[0].path, "forwarded.msg/inner.txt");
        let loc = inner.attachments[0].locator.clone().expect("locator");
        let got = crate::attachment_data(Box::new(Cursor::new(data.clone())), &loc).expect("data");
        assert_eq!(got, b"inner");
        let loc = m.attachments[0].locator.clone().expect("locator");
        let got = crate::attachment_data(Box::new(Cursor::new(data)), &loc).expect("data");
        assert_eq!(got, b"numbers");
    }

    #[test]
    fn contact_with_named_address() {
        let data = build::contact("Ann", "Example", "ann@example.invalid", "+999 30 1234567")
            .expect("build");
        let mut items = Vec::new();
        walk(Box::new(Cursor::new(data)), &mut |i| {
            items.push(i);
            true
        })
        .expect("walk");
        let p = &items[0].props;
        assert_eq!(
            mapi::item_kind(p.text(mapi::MESSAGE_CLASS).as_deref()),
            "contact"
        );
        assert_eq!(
            p.text(mapi::MOBILE_PHONE).as_deref(),
            Some("+999 30 1234567")
        );
        assert_eq!(
            p.named_text(mapi::LID_EMAIL1_ADDRESS).as_deref(),
            Some("ann@example.invalid")
        );
    }

    #[test]
    fn office_document_is_not_a_message() {
        let mut c = cfb::CompoundFile::create(Cursor::new(Vec::new())).expect("cfb");
        std::io::Write::write_all(&mut c.create_stream("/WordDocument").expect("s"), b"x")
            .expect("w");
        c.flush().expect("flush");
        let data = c.into_inner().into_inner();
        assert_eq!(crate::detect(&mut Cursor::new(data)), None);
    }
}
