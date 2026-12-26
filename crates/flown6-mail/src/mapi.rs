//! MAPI properties as plain values, the property IDs FLOW reads, and the derived message
//! fields (body text, HTML, times) shared by PST and MSG.
//!
//! Property IDs and types: MS-OXPROPS, MS-OXCMSG, MS-OXOMSG (Microsoft Open Specifications).

use std::collections::BTreeMap;

/// A property value. Strings are decoded; `Text8` keeps the raw bytes of a `PtypString8` so
/// that the code page of the message can be applied ([`Props::text`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Prop {
    Int(i64),
    Float(f64),
    Bool(bool),
    /// `PtypTime`: FILETIME (100 ns since 1601-01-01 UTC).
    Time(i64),
    Text(String),
    /// `PtypString8`, bytes in the code page of the message.
    Text8(Vec<u8>),
    Bytes(Vec<u8>),
    Guid([u8; 16]),
    Multi(Vec<Prop>),
}

/// Properties of a message, attachment or recipient by property ID.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Props {
    pub map: BTreeMap<u16, Prop>,
    /// Named properties with a numeric id (`PidLid…`) by property set and id; their tag
    /// (0x8000 and up) differs per file and is resolved through the name-to-id map.
    pub named: BTreeMap<(Guid, u32), Prop>,
    /// Code page for `PtypString8` (`PidTagMessageCodepage`/`PidTagInternetCodepage`, else 1252).
    pub code_page: Option<u32>,
}

/// A GUID as stored (little-endian `Data1..3`, then `Data4`).
pub type Guid = [u8; 16];

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
    let a = d1.to_le_bytes();
    let b = d2.to_le_bytes();
    let c = d3.to_le_bytes();
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4], d4[5],
        d4[6], d4[7],
    ]
}

const OUTLOOK: [u8; 8] = [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
/// Property sets (MS-OXPROPS 1.3.2).
pub const PS_MAPI: Guid = guid(0x0002_0328, 0, 0, OUTLOOK);
pub const PS_PUBLIC_STRINGS: Guid = guid(0x0002_0329, 0, 0, OUTLOOK);
pub const PSETID_APPOINTMENT: Guid = guid(0x0006_2002, 0, 0, OUTLOOK);
pub const PSETID_TASK: Guid = guid(0x0006_2003, 0, 0, OUTLOOK);
pub const PSETID_ADDRESS: Guid = guid(0x0006_2004, 0, 0, OUTLOOK);
pub const PSETID_COMMON: Guid = guid(0x0006_2008, 0, 0, OUTLOOK);

// Named properties (MS-OXPROPS), numeric ids.
pub const LID_EMAIL1_ADDRESS: (Guid, u32) = (PSETID_ADDRESS, 0x8083);
pub const LID_EMAIL2_ADDRESS: (Guid, u32) = (PSETID_ADDRESS, 0x8093);
pub const LID_EMAIL3_ADDRESS: (Guid, u32) = (PSETID_ADDRESS, 0x80A3);
pub const LID_EMAIL1_DISPLAY: (Guid, u32) = (PSETID_ADDRESS, 0x8080);
pub const LID_WORK_ADDRESS: (Guid, u32) = (PSETID_ADDRESS, 0x801B);
pub const LID_HOME_ADDRESS: (Guid, u32) = (PSETID_ADDRESS, 0x801A);
pub const LID_IM_ADDRESS: (Guid, u32) = (PSETID_ADDRESS, 0x8062);
pub const LID_APPT_START: (Guid, u32) = (PSETID_APPOINTMENT, 0x820D);
pub const LID_APPT_END: (Guid, u32) = (PSETID_APPOINTMENT, 0x820E);
pub const LID_LOCATION: (Guid, u32) = (PSETID_APPOINTMENT, 0x8208);
pub const LID_BUSY_STATUS: (Guid, u32) = (PSETID_APPOINTMENT, 0x8205);
pub const LID_ALL_DAY: (Guid, u32) = (PSETID_APPOINTMENT, 0x8215);
pub const LID_RECURRING: (Guid, u32) = (PSETID_APPOINTMENT, 0x8223);
pub const LID_TASK_STATUS: (Guid, u32) = (PSETID_TASK, 0x8101);
pub const LID_TASK_PERCENT: (Guid, u32) = (PSETID_TASK, 0x8102);
pub const LID_TASK_START: (Guid, u32) = (PSETID_TASK, 0x8104);
pub const LID_TASK_DUE: (Guid, u32) = (PSETID_TASK, 0x8105);
pub const LID_TASK_DONE_DATE: (Guid, u32) = (PSETID_TASK, 0x810F);
pub const LID_TASK_COMPLETE: (Guid, u32) = (PSETID_TASK, 0x811C);
pub const LID_COMMON_START: (Guid, u32) = (PSETID_COMMON, 0x8516);
pub const LID_COMMON_END: (Guid, u32) = (PSETID_COMMON, 0x8517);
pub const LID_REMINDER_TIME: (Guid, u32) = (PSETID_COMMON, 0x8502);

/// The name-to-id map of a store or message (MS-PST 2.4.7, MS-OXMSG 2.2.3): which named
/// property a tag 0x8000+n stands for. Same three streams in PST and MSG.
#[derive(Debug, Clone, Default)]
pub struct NameMap {
    /// Tag → (property set, numeric id); string names are not needed and left out.
    pub by_tag: BTreeMap<u16, (Guid, u32)>,
}

impl NameMap {
    /// From `PidTagNameidStreamGuid` (0x0002), `…StreamEntry` (0x0003).
    pub fn parse(guids: &[u8], entries: &[u8]) -> NameMap {
        let mut by_tag = BTreeMap::new();
        for e in entries.as_chunks::<8>().0 {
            let id = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
            let gk = u16::from_le_bytes([e[4], e[5]]);
            let idx = u16::from_le_bytes([e[6], e[7]]);
            if gk & 1 == 1 {
                continue; // string name
            }
            let set = match gk >> 1 {
                1 => PS_MAPI,
                2 => PS_PUBLIC_STRINGS,
                0 => continue,
                n => {
                    let at = usize::from(n - 3) * 16;
                    match guids
                        .get(at..at + 16)
                        .and_then(|g| <Guid>::try_from(g).ok())
                    {
                        Some(g) => g,
                        None => continue,
                    }
                }
            };
            if let Some(tag) = 0x8000u16.checked_add(idx) {
                by_tag.insert(tag, (set, id));
            }
        }
        NameMap { by_tag }
    }

    /// Moves the named properties (tags 0x8000 and up) of `p` from `map` to `named`.
    pub fn resolve(&self, p: &mut Props) {
        let tags: Vec<u16> = p.map.range(0x8000..).map(|(k, _)| *k).collect();
        for tag in tags {
            if let Some(key) = self.by_tag.get(&tag)
                && let Some(v) = p.map.remove(&tag)
            {
                p.named.insert(*key, v);
            }
        }
    }
}

/// Kind of an item by its message class (MS-OXOCAL, MS-OXOCNTC, MS-OXOTASK …):
/// `contact`, `appointment`, `task`, `note`, `journal`, otherwise `message`.
pub fn item_kind(class: Option<&str>) -> &'static str {
    let c = class.unwrap_or("").to_ascii_lowercase();
    let is = |p: &str| c == p || c.starts_with(&format!("{p}."));
    if is("ipm.contact") || is("ipm.distlist") {
        "contact"
    } else if is("ipm.appointment") {
        "appointment"
    } else if is("ipm.task") {
        "task"
    } else if is("ipm.stickynote") {
        "note"
    } else if is("ipm.activity") {
        "journal"
    } else {
        "message"
    }
}

// Message
pub const IMPORTANCE: u16 = 0x0017;
pub const MESSAGE_CLASS: u16 = 0x001A;
pub const SENSITIVITY: u16 = 0x0036;
pub const SUBJECT: u16 = 0x0037;
pub const CLIENT_SUBMIT_TIME: u16 = 0x0039;
pub const SENT_REPRESENTING_NAME: u16 = 0x0042;
pub const SENT_REPRESENTING_EMAIL: u16 = 0x0065;
pub const CONVERSATION_TOPIC: u16 = 0x0070;
pub const CONVERSATION_INDEX: u16 = 0x0071;
pub const TRANSPORT_HEADERS: u16 = 0x007D;
pub const SENDER_NAME: u16 = 0x0C1A;
pub const SENDER_EMAIL: u16 = 0x0C1F;
pub const DISPLAY_BCC: u16 = 0x0E02;
pub const DISPLAY_CC: u16 = 0x0E03;
pub const DISPLAY_TO: u16 = 0x0E04;
pub const MESSAGE_DELIVERY_TIME: u16 = 0x0E06;
pub const MESSAGE_FLAGS: u16 = 0x0E07;
pub const MESSAGE_SIZE: u16 = 0x0E08;
pub const BODY: u16 = 0x1000;
pub const RTF_COMPRESSED: u16 = 0x1009;
pub const BODY_HTML: u16 = 0x1013;
pub const INTERNET_MESSAGE_ID: u16 = 0x1035;
pub const REFERENCES: u16 = 0x1039;
pub const IN_REPLY_TO: u16 = 0x1042;
pub const CREATION_TIME: u16 = 0x3007;
pub const LAST_MODIFICATION_TIME: u16 = 0x3008;
pub const DISPLAY_NAME: u16 = 0x3001;
pub const MESSAGE_CODEPAGE: u16 = 0x3FFD;
pub const INTERNET_CODEPAGE: u16 = 0x3FDE;
pub const SENDER_SMTP: u16 = 0x5D01;
pub const START_DATE: u16 = 0x0060;
pub const END_DATE: u16 = 0x0061;
// Contact (MS-OXOCNTC)
pub const GIVEN_NAME: u16 = 0x3A06;
pub const SURNAME: u16 = 0x3A11;
pub const MIDDLE_NAME: u16 = 0x3A44;
pub const NICKNAME: u16 = 0x3A4F;
pub const COMPANY_NAME: u16 = 0x3A16;
pub const JOB_TITLE: u16 = 0x3A17;
pub const DEPARTMENT: u16 = 0x3A18;
pub const BUSINESS_PHONE: u16 = 0x3A08;
pub const HOME_PHONE: u16 = 0x3A09;
pub const MOBILE_PHONE: u16 = 0x3A1C;
pub const BUSINESS_FAX: u16 = 0x3A24;
pub const OTHER_PHONE: u16 = 0x3A1F;
pub const BIRTHDAY: u16 = 0x3A42;
pub const POSTAL_ADDRESS: u16 = 0x3A15;
pub const SENT_REPRESENTING_SMTP: u16 = 0x5D02;
// Recipient
pub const RECIPIENT_TYPE: u16 = 0x0C15;
pub const EMAIL_ADDRESS: u16 = 0x3003;
pub const SMTP_ADDRESS: u16 = 0x39FE;
// Attachment
pub const ATTACH_SIZE: u16 = 0x0E20;
pub const ATTACH_DATA: u16 = 0x3701;
pub const ATTACH_FILENAME: u16 = 0x3704;
pub const ATTACH_METHOD: u16 = 0x3705;
pub const ATTACH_LONG_FILENAME: u16 = 0x3707;
pub const ATTACH_MIME_TAG: u16 = 0x370E;
pub const ATTACH_CONTENT_ID: u16 = 0x3712;

/// `PidTagAttachMethod` values.
pub const AF_BY_VALUE: i64 = 1;
pub const AF_EMBEDDED_MESSAGE: i64 = 5;
pub const AF_STORAGE: i64 = 6;

/// `PidTagMessageFlags`: read, unsent (draft), has attachments.
pub const MSGFLAG_READ: i64 = 0x01;
pub const MSGFLAG_UNSENT: i64 = 0x08;
pub const MSGFLAG_HASATTACH: i64 = 0x10;

impl Props {
    pub fn get(&self, id: u16) -> Option<&Prop> {
        self.map.get(&id)
    }

    pub fn insert(&mut self, id: u16, v: Prop) {
        self.map.insert(id, v);
    }

    /// A string property, `PtypString8` decoded with the code page of the message.
    pub fn text(&self, id: u16) -> Option<String> {
        match self.get(id)? {
            Prop::Text(s) => Some(trim_nul(s).to_string()),
            Prop::Text8(b) => Some(trim_nul(&decode(b, self.code_page)).to_string()),
            _ => None,
        }
        .filter(|s| !s.is_empty())
    }

    /// A named string property.
    pub fn named_text(&self, key: (Guid, u32)) -> Option<String> {
        match self.named.get(&key)? {
            Prop::Text(s) => Some(trim_nul(s).to_string()),
            Prop::Text8(b) => Some(trim_nul(&decode(b, self.code_page)).to_string()),
            _ => None,
        }
        .filter(|s| !s.is_empty())
    }

    /// A named integer or boolean property.
    pub fn named_int(&self, key: (Guid, u32)) -> Option<i64> {
        match self.named.get(&key)? {
            Prop::Int(v) => Some(*v),
            Prop::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    /// A named time property as Unix seconds.
    pub fn named_time(&self, key: (Guid, u32)) -> Option<i64> {
        match self.named.get(&key)? {
            Prop::Time(ft) => filetime_to_unix(*ft),
            _ => None,
        }
    }

    pub fn int(&self, id: u16) -> Option<i64> {
        match self.get(id)? {
            Prop::Int(v) => Some(*v),
            Prop::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    pub fn bytes(&self, id: u16) -> Option<&[u8]> {
        match self.get(id)? {
            Prop::Bytes(b) | Prop::Text8(b) => Some(b),
            _ => None,
        }
    }

    /// A time property as Unix seconds (UTC).
    pub fn unix_time(&self, id: u16) -> Option<i64> {
        match self.get(id)? {
            Prop::Time(ft) => filetime_to_unix(*ft),
            _ => None,
        }
    }

    /// A subject as a PST stores it (MS-PST 2.5.3.1.1.1) starts with U+0001 and a character that
    /// gives the length of the prefix (`Re: `); both are bookkeeping and not part of the subject.
    pub fn strip_subject_marker(&mut self) {
        match self.map.get_mut(&SUBJECT) {
            Some(Prop::Text(s)) if s.starts_with('\u{1}') => {
                *s = s.chars().skip(2).collect();
            }
            Some(Prop::Text8(b)) if b.first() == Some(&1) => {
                b.drain(..b.len().min(2));
            }
            _ => {}
        }
    }

    /// Sets the code page from the message's own properties.
    pub fn resolve_code_page(&mut self) {
        let cp = self
            .int(MESSAGE_CODEPAGE)
            .or_else(|| self.int(INTERNET_CODEPAGE))
            .and_then(|c| u32::try_from(c).ok());
        if cp.is_some() {
            self.code_page = cp;
        }
    }

    /// Plain-text body: `PidTagBody`, else from the compressed RTF, else from the HTML.
    pub fn body_text(&self) -> Option<String> {
        if let Some(b) = self.text(BODY) {
            return Some(b);
        }
        if let Some(rtf) = self.rtf() {
            let t = crate::rtf::to_text(&rtf);
            if !t.trim().is_empty() {
                return Some(t);
            }
        }
        self.body_html().map(|h| html_to_text(&h))
    }

    /// HTML body: `PidTagHtml` (binary in the internet code page, or a string), else HTML
    /// encapsulated in the RTF body (`\fromhtml1`).
    pub fn body_html(&self) -> Option<String> {
        let cp = self
            .int(INTERNET_CODEPAGE)
            .and_then(|c| u32::try_from(c).ok())
            .or(self.code_page);
        let html = match self.get(BODY_HTML) {
            Some(Prop::Bytes(b)) => Some(decode(b, cp)),
            Some(Prop::Text(s)) => Some(s.clone()),
            Some(Prop::Text8(b)) => Some(decode(b, cp)),
            _ => None,
        };
        html.map(|s| trim_nul(&s).to_string())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.rtf().and_then(|r| crate::rtf::html_from_rtf(&r)))
    }

    /// The RTF body, decompressed (`PidTagRtfCompressed`, MS-OXRTFCP).
    pub fn rtf(&self) -> Option<String> {
        let raw = self.bytes(RTF_COMPRESSED)?;
        let rtf = crate::rtf::decompress(raw).ok()?;
        Some(decode(
            &rtf,
            Some(crate::rtf::code_page(&rtf).unwrap_or(1252)),
        ))
    }
}

fn trim_nul(s: &str) -> &str {
    s.trim_end_matches('\0')
}

/// FILETIME → Unix seconds; `None` for 0 and values outside the years 1601..=9999.
pub fn filetime_to_unix(ft: i64) -> Option<i64> {
    const EPOCH_DIFF: i64 = 11_644_473_600;
    if ft <= 0 || ft >= 2_650_467_744_000_000_000 {
        return None;
    }
    Some(ft / 10_000_000 - EPOCH_DIFF)
}

/// Decodes bytes in a Windows code page (default 1252).
pub fn decode(b: &[u8], code_page: Option<u32>) -> String {
    let cp = code_page.unwrap_or(1252);
    if cp == 1200 {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let enc = encoding_for(cp).unwrap_or(encoding_rs::WINDOWS_1252);
    let (s, _, _) = enc.decode(b);
    s.into_owned()
}

/// encoding_rs for a Windows code page.
fn encoding_for(cp: u32) -> Option<&'static encoding_rs::Encoding> {
    use encoding_rs as e;
    Some(match cp {
        65001 => e::UTF_8,
        20127 | 1252 | 28591 => e::WINDOWS_1252,
        874 => e::WINDOWS_874,
        932 => e::SHIFT_JIS,
        936 | 54936 => e::GB18030,
        949 => e::EUC_KR,
        950 => e::BIG5,
        1250 => e::WINDOWS_1250,
        1251 => e::WINDOWS_1251,
        1253 => e::WINDOWS_1253,
        1254 => e::WINDOWS_1254,
        1255 => e::WINDOWS_1255,
        1256 => e::WINDOWS_1256,
        1257 => e::WINDOWS_1257,
        1258 => e::WINDOWS_1258,
        20866 => e::KOI8_R,
        21866 => e::KOI8_U,
        28592 => e::ISO_8859_2,
        28593 => e::ISO_8859_3,
        28594 => e::ISO_8859_4,
        28595 => e::ISO_8859_5,
        28596 => e::ISO_8859_6,
        28597 => e::ISO_8859_7,
        28598 => e::ISO_8859_8,
        28603 => e::ISO_8859_13,
        28605 => e::ISO_8859_15,
        50220..=50222 => e::ISO_2022_JP,
        51932 => e::EUC_JP,
        51949 => e::EUC_KR,
        10000 => e::MACINTOSH,
        _ => return None,
    })
}

/// Very small HTML → text: drops tags, `<script>`/`<style>` content and decodes the common
/// entities. Only for messages that have no other text body.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    // `<script`, `<style`, `<head` without a closing tag in the rest: not searched again (many
    // unclosed ones would otherwise make this quadratic).
    let mut unclosed = [false; 3];
    let mut i = 0;
    let b = html.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            let rest = &lower[i..];
            for (k, skip) in ["<script", "<style", "<head"].into_iter().enumerate() {
                if !unclosed[k] && rest.starts_with(skip) {
                    let close = format!("</{}", &skip[1..]);
                    match rest.find(&close) {
                        Some(end) => i += end,
                        None => unclosed[k] = true,
                    }
                }
            }
            let tag_end = html[i..].find('>').map_or(b.len(), |e| i + e + 1);
            let tag = &lower[i..tag_end.min(lower.len())];
            if tag.starts_with("<br")
                || tag.starts_with("<p")
                || tag.starts_with("</p")
                || tag.starts_with("<div")
                || tag.starts_with("</div")
                || tag.starts_with("<tr")
                || tag.starts_with("<li")
            {
                out.push('\n');
            }
            i = tag_end;
            continue;
        }
        let next = html[i..].find('<').map_or(b.len(), |n| i + n);
        out.push_str(&decode_entities(&html[i..next]));
        i = next;
    }
    // Collapse runs of blank lines.
    let mut text = String::new();
    let mut blank = 0;
    for line in out.lines() {
        let l = line.trim_end();
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(l);
        text.push('\n');
    }
    text.trim().to_string()
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        // Searched in the bytes: the 12th may lie inside a character. A `;` byte is always one.
        let Some(end) = rest.bytes().take(12).position(|c| c == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_map() {
        // GUID stream: one GUID (index 3 = PSETID_Address); entries: Email1 (0x8083) as tag
        // 0x8005, a string name (skipped), PS_MAPI 0x1234 as tag 0x8006.
        let guids = PSETID_ADDRESS.to_vec();
        let mut entries = Vec::new();
        entries.extend_from_slice(&0x8083u32.to_le_bytes());
        entries.extend_from_slice(&(3u16 << 1).to_le_bytes());
        entries.extend_from_slice(&5u16.to_le_bytes());
        entries.extend_from_slice(&0u32.to_le_bytes());
        entries.extend_from_slice(&((3u16 << 1) | 1).to_le_bytes());
        entries.extend_from_slice(&7u16.to_le_bytes());
        entries.extend_from_slice(&0x1234u32.to_le_bytes());
        entries.extend_from_slice(&(1u16 << 1).to_le_bytes());
        entries.extend_from_slice(&6u16.to_le_bytes());
        let m = NameMap::parse(&guids, &entries);
        assert_eq!(m.by_tag.len(), 2);
        let mut p = Props::default();
        p.insert(0x8005, Prop::Text("ann@example.invalid".into()));
        p.insert(0x8007, Prop::Text("unmapped".into()));
        m.resolve(&mut p);
        assert_eq!(
            p.named_text(LID_EMAIL1_ADDRESS).as_deref(),
            Some("ann@example.invalid")
        );
        assert!(p.get(0x8005).is_none() && p.get(0x8007).is_some());
        assert_eq!(item_kind(Some("IPM.Contact")), "contact");
        assert_eq!(item_kind(Some("IPM.Appointment.Occurrence")), "appointment");
        assert_eq!(item_kind(Some("IPM.Schedule.Meeting.Request")), "message");
        assert_eq!(item_kind(None), "message");
    }

    #[test]
    fn filetime() {
        // 2020-01-01T00:00:00Z
        assert_eq!(
            filetime_to_unix(132_223_104_000_000_000),
            Some(1_577_836_800)
        );
        assert_eq!(filetime_to_unix(0), None);
    }

    #[test]
    fn code_pages() {
        assert_eq!(decode(&[0xE4], Some(1252)), "ä");
        assert_eq!(decode(&[0xE4], Some(1251)), "д");
        assert_eq!(decode("ä".as_bytes(), Some(65001)), "ä");
        let mut p = Props::default();
        p.insert(SUBJECT, Prop::Text8(vec![0x47, 0x72, 0xFC, 0xDF, 0x65, 0]));
        assert_eq!(p.text(SUBJECT).as_deref(), Some("Grüße"));
    }

    #[test]
    fn html() {
        let t = html_to_text(
            "<html><head><style>p{}</style></head><body><p>Hi &amp; bye</p><br>x&#228;</body></html>",
        );
        assert_eq!(t, "Hi & bye\n\nxä");
    }

    /// The window for an entity after `&` may end inside a character.
    #[test]
    fn ampersand_before_multibyte_text() {
        for s in [
            "Müller & Söhne, Köln",
            "A&nbsp;12345ü",
            "&äöüäöüäöü",
            "&",
            "a & 日本語日本語",
        ] {
            assert_eq!(html_to_text(s), s.replace("&nbsp;", " "));
        }
    }

    /// Many unclosed `<script`: linear, not quadratic.
    #[test]
    fn unclosed_script_tags_are_linear() {
        let html = "<script x".repeat(200_000) + ">end";
        let t = std::time::Instant::now();
        let _ = html_to_text(&("<script>a".repeat(200_000)));
        assert_eq!(html_to_text(&html), "end");
        assert!(t.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn subject_marker_of_a_pst() {
        let mut p = Props::default();
        p.insert(SUBJECT, Prop::Text("\u{1}\u{5}Re: Köln".into()));
        p.strip_subject_marker();
        assert_eq!(p.text(SUBJECT).as_deref(), Some("Re: Köln"));
        p.insert(SUBJECT, Prop::Text8(b"\x01\x01Plan".to_vec()));
        p.strip_subject_marker();
        assert_eq!(p.text(SUBJECT).as_deref(), Some("Plan"));
        p.insert(SUBJECT, Prop::Text("Plan".into()));
        p.strip_subject_marker();
        assert_eq!(p.text(SUBJECT).as_deref(), Some("Plan"));
    }
}
