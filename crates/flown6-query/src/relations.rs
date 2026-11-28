//! Relations (ADR 0030): who was in contact with whom, via which identifier, on which device and at
//! which place. An analysis, not a new data source: every connection leads to the records it was
//! derived from; anything not stated as such in the source (persons, places, device users) is marked
//! as "derived".
//!
//! Structure:
//!
//! 1. **Facts** ([`Base`]): one pass over the records of the selection (global filters).
//!    - Communication: messages (`views.chat`), calls (category `calls`), email (category
//!      `email`); sender → recipient, otherwise sender → the other participants of the conversation.
//!      The messages of a conversation appear once each in [`Base::msgs`], grouped by
//!      (conversation, sender, recipient); the pairs with the participants are only formed when
//!      assembling each group (the counts multiply, not the rows).
//!    - Contacts (category `contacts`): contact entry ↔ phone number/email.
//!    - Places: device ↔ grid cell (0.002°, about 200 m) from the derived table `locations`.
//! 2. **Assembly** ([`Graph`]) per level and time range: persons via union-find from contacts and
//!    device user, adjacent grid cells merged into places, curation from the sidecar.
//! 3. **Excerpt** (focus, most important, neighbours, path, common, search): the browser never gets
//!    the whole graph.
//!
//! Identifiers ([`party`]): phone numbers (`tel:+…`, international with `+`/`00`, otherwise the digits
//! as in the source – country codes are not guessed: "079 …" stays `tel:0791…`), email
//! (`mail:`, lower case), WhatsApp JID (`tel:+…`), the device user (`@self`), otherwise a name that
//! is only valid within its app (`name:<package>:<name>`).
//!
//! The same logic exists for the HTML export in `web/src/relations.ts`; `web/scripts/compare.mjs`
//! compares the two. Reading the rows from the case file and the caches of an open case are in
//! `flown6_view::relations`.

use crate::query;
use flown6_case::relations::Curation;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Focus: at most this many starting entities, neighbours per entity (of which places) and nodes.
const FOCUS_SEEDS: usize = 40;
const FOCUS_EXPAND: usize = 6;
const FOCUS_PLACES: usize = 3;
const FOCUS_NODES: usize = 80;
/// "Most important": default and upper limit.
const TOP_DEFAULT: usize = 40;
const TOP_MAX: usize = 200;
/// Neighbours per request, common neighbours, search hits, length of a path.
const NEIGHBOR_MAX: usize = 500;
const COMMON_MAX: usize = 50;
const SEARCH_MAX: usize = 30;
const PATH_DEPTH: usize = 6;
/// Evidence items per page.
pub const EVIDENCE_MAX: usize = 200;

/// From this many records on, the pass reads in ID sections over several connections.
static SPLIT_MIN_ROWS: AtomicI64 = AtomicI64::new(20_000);

/// Set the threshold for the split pass (tests: 0 = always, `i64::MAX` = never).
pub fn set_split_min_rows(n: i64) {
    SPLIT_MIN_ROWS.store(n, Ordering::SeqCst);
}

/// The threshold of the split pass ([`set_split_min_rows`]).
pub fn split_min_rows() -> i64 {
    SPLIT_MIN_ROWS.load(Ordering::SeqCst)
}

const NONE: u32 = u32::MAX;
const NO_TS: i64 = i64::MIN;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Party {
    pub key: String,
    pub kind: &'static str,
    pub raw: String,
}

fn self_word(s: &str) -> bool {
    matches!(
        s.to_lowercase().as_str(),
        "me" | "ich"
            | "owner"
            | "self"
            | "local user"
            | "lokaler benutzer"
            | "device owner"
            | "gerätenutzer"
            | "you"
            | "du"
    )
}

fn placeholder(s: &str) -> bool {
    matches!(
        s.to_lowercase().as_str(),
        "unknown"
            | "unbekannt"
            | "n/a"
            | "null"
            | "none"
            | "-"
            | "?"
            | "private number"
            | "unbekannte nummer"
            | "anonymous"
            | "no caller id"
    )
}

/// Remove control and direction characters, collapse whitespace.
pub fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control()
                && !('\u{200b}'..='\u{200f}').contains(c)
                && !('\u{202a}'..='\u{202e}').contains(c)
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Normalized identifier of a field value; `None` for empty values, placeholders and groups.
pub fn party(value: &str, app: &str) -> Option<Party> {
    let raw = clean(value);
    if raw.is_empty() || placeholder(&raw) {
        return None;
    }
    // "Name <identifier>"
    if let Some(open) = raw.rfind('<')
        && raw.ends_with('>')
    {
        let inner = &raw[open + 1..raw.len() - 1];
        let outer = raw[..open].trim().trim_matches('"');
        if self_word(outer) {
            return Some(me(&raw));
        }
        if let Some(mut p) = party(inner, app) {
            p.raw = raw.clone();
            return Some(p);
        }
    }
    if self_word(&raw) {
        return Some(me(&raw));
    }
    let v = raw
        .trim_start_matches("mailto:")
        .trim_start_matches("tel:")
        .trim_start_matches("sms:");
    let lower = v.to_lowercase();
    if lower.ends_with("@g.us") || lower.ends_with("@broadcast") || lower.ends_with("@newsletter") {
        return None;
    }
    if let Some((num, dom)) = lower.split_once('@') {
        let num = num.split(':').next().unwrap_or(num);
        if matches!(dom, "s.whatsapp.net" | "c.us" | "whatsapp.net")
            && (6..=15).contains(&num.len())
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(Party {
                key: format!("tel:+{num}"),
                kind: "tel",
                raw,
            });
        }
        if !num.is_empty() && dom.contains('.') && !lower.contains(' ') {
            return Some(Party {
                key: format!("mail:{lower}"),
                kind: "mail",
                raw,
            });
        }
    }
    if let Some(key) = phone(v) {
        return Some(Party {
            key,
            kind: "tel",
            raw,
        });
    }
    Some(Party {
        key: format!("name:{app}:{}", raw.to_lowercase()),
        kind: "name",
        raw,
    })
}

fn me(raw: &str) -> Party {
    Party {
        key: "@self".into(),
        kind: "self",
        raw: raw.to_string(),
    }
}

/// Phone number from digits and separators; `+`/`00` = international, otherwise as in the source.
pub fn phone(v: &str) -> Option<String> {
    let v = v.trim();
    if v.is_empty()
        || !v
            .chars()
            .all(|c| c.is_ascii_digit() || " -./()+".contains(c))
        || !v
            .chars()
            .next()
            .is_some_and(|c| c == '+' || c.is_ascii_digit())
    {
        return None;
    }
    let compact: String = v
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect();
    let (intl, digits) = if let Some(d) = compact.strip_prefix('+') {
        (true, d.to_string())
    } else if let Some(d) = compact.strip_prefix("00") {
        (true, d.to_string())
    } else {
        (false, compact.clone())
    };
    if digits.contains('+') || digits.len() < 3 || digits.len() > 15 {
        return None;
    }
    Some(if intl {
        format!("tel:+{digits}")
    } else {
        format!("tel:{digits}")
    })
}

fn text(v: &J) -> Option<String> {
    match v {
        J::String(s) => Some(s.clone()),
        J::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn outgoing(v: &J) -> bool {
    match v {
        J::Bool(b) => *b,
        J::Number(n) => n.as_i64() == Some(1),
        J::String(s) => matches!(
            s.trim().to_lowercase().as_str(),
            "outgoing"
                | "out"
                | "sent"
                | "ausgehend"
                | "1"
                | "true"
                | "from_me"
                // Android SMS/MMS boxes of messages the owner wrote.
                | "draft"
                | "outbox"
                | "failed"
                | "queued"
        ),
        _ => false,
    }
}

/// Split a list field ("a, b; c", lines, JSON list) into single values; commas inside "<…>" do not split.
fn list_values(v: &J, out: &mut Vec<String>) {
    match v {
        J::Array(items) => {
            for x in items {
                match x {
                    J::String(s) => out.push(s.clone()),
                    J::Number(n) => out.push(n.to_string()),
                    J::Object(o) => {
                        for k in ["address", "email", "value", "number"] {
                            if let Some(J::String(s)) = o.get(k) {
                                out.push(s.clone());
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        J::String(s) => {
            if s.trim_start_matches([' ', '\t', '\n', '\r'])
                .starts_with('[')
                && let Ok(list @ J::Array(_)) = serde_json::from_str::<J>(s)
            {
                return list_values(&list, out);
            }
            let mut depth = 0u32;
            let mut current = String::new();
            for c in s.chars() {
                if c == '<' {
                    depth += 1;
                } else if c == '>' {
                    depth = depth.saturating_sub(1);
                }
                if (c == ',' || c == ';' || c == '\n') && depth == 0 {
                    if !current.is_empty() {
                        out.push(std::mem::take(&mut current));
                    }
                    continue;
                }
                current.push(c);
            }
            if !current.is_empty() {
                out.push(current);
            }
        }
        J::Number(n) => out.push(n.to_string()),
        _ => {}
    }
}

/// Fields of the other party of a call, in this order (identifiers before names).
const CALL_PARTNER: [&str; 15] = [
    "number",
    "phone",
    "phone_number",
    "address",
    "e164_number",
    "raw_number",
    "original_number",
    "formatted_number",
    "remote_user",
    "partner_jid",
    "target",
    "contact",
    "party_name",
    "contact_name",
    "target_name",
];
const CALL_DIRECTION: [&str; 3] = ["outgoing", "direction", "call_type"];
const EMAIL_FROM: [&str; 4] = ["from_address", "sender_address", "from", "sender"];
const EMAIL_TO: [&str; 6] = [
    "to",
    "recipient_address",
    "recipient",
    "receiver",
    "cc",
    "bcc",
];
const CONTACT_NAME: [&str; 4] = ["display_name", "name", "real_name", "nickname"];
const CONTACT_IDS: [&str; 12] = [
    "phone",
    "phone_number",
    "number",
    "phones",
    "canonized_phone",
    "e164_number",
    "email",
    "emails",
    "jid",
    "whatsapp_id",
    "identifier",
    "addresses",
];
const CONTACT_SELF: [&str; 2] = ["is_me", "is_owner"];
/// Without a field from [`CONTACT_NAME`]: first and last name.
const CONTACT_NAME_PARTS: [&str; 3] = ["first_name", "given_name", "last_name"];

/// Direction of a call: 1 = outgoing, 2 = incoming, 0 = unknown.
fn call_direction(v: &Map<String, J>) -> u8 {
    for f in CALL_DIRECTION {
        let flag = f == "outgoing";
        match v.get(f) {
            Some(J::Bool(b)) if flag => return if *b { 1 } else { 2 },
            Some(J::Number(n)) if flag => match n.as_i64() {
                Some(1) => return 1,
                Some(0) => return 2,
                _ => {}
            },
            Some(J::String(s)) => {
                let s = clean(s).to_lowercase();
                if flag && (s == "1" || s == "true") {
                    return 1;
                }
                if flag && (s == "0" || s == "false") {
                    return 2;
                }
                if s.contains("out")
                    || s.contains("ausgehend")
                    || s == "sent"
                    || s == "dialed"
                    || s == "dialled"
                {
                    return 1;
                }
                if s == "in"
                    || [
                        "incoming",
                        "eingehend",
                        "missed",
                        "verpasst",
                        "received",
                        "rejected",
                    ]
                    .iter()
                    .any(|w| s.contains(w))
                {
                    return 2;
                }
            }
            _ => {}
        }
    }
    0
}

/// A name that names a human – not a number and not an address.
fn meaningful_name(s: &str) -> bool {
    !s.is_empty()
        && !s.contains('@')
        && !s
            .chars()
            .all(|c| c.is_ascii_digit() || " +().-/".contains(c))
}

/// Most frequent key; on a tie the smallest.
fn top_key<'a>(counts: impl Iterator<Item = (&'a String, &'a i64)>) -> Option<&'a String> {
    let mut best: Option<(&String, i64)> = None;
    for (k, n) in counts {
        if best.is_none_or(|(bk, bn)| *n > bn || (*n == bn && k < bk)) {
            best = Some((k, *n));
        }
    }
    best.map(|(k, _)| k)
}

const K_TEL: u8 = 0;
const K_MAIL: u8 = 1;
const K_NAME: u8 = 2;
const K_SELF: u8 = 3;
const K_CONTACT: u8 = 4;
const K_DEVICE: u8 = 5;
const K_CELL: u8 = 6;

const F_MSG: u8 = 0;
const F_CALL: u8 = 1;
const F_MAIL: u8 = 2;
const F_PLACE: u8 = 3;
const F_CONTACT: u8 = 4;
const F_LOCAL: u8 = 5;

/// Edge kinds: index into `Edge::kinds`; the output follows [`KIND_ORDER`].
const KINDS: [&str; 6] = ["message", "call", "email", "place", "uses", "owns"];
const KIND_ORDER: [usize; 6] = [0, 1, 2, 4, 3, 5];
const E_USES: usize = 4;
const E_OWNS: usize = 5;

fn edge_kind(fact: u8) -> usize {
    match fact {
        F_MSG => 0,
        F_CALL => 1,
        F_MAIL => 2,
        F_PLACE => 3,
        _ => E_USES,
    }
}

/// A fact: two endpoints (index into [`Base::keys`]) and exactly one record as evidence.
#[derive(Clone, Copy)]
pub struct Fact {
    a: u32,
    b: u32,
    kind: u8,
    /// `a` → `b` directed.
    directed: bool,
    /// Milliseconds UTC or [`NO_TS`].
    ts: i64,
    art: i64,
    /// Conversation or [`NONE`]. Messages from `views.chat` are in [`Base::msgs`]; here only the
    /// reference version used by the tests carries a conversation.
    thread: u32,
}

/// Messages of a conversation from one sender to one recipient ([`NONE`]: to all other
/// participants of the conversation): one section in [`Base::msgs`].
#[derive(Clone, Copy)]
struct Group {
    thread: u32,
    from: u32,
    to: u32,
    /// [`F_MSG`] or [`F_MAIL`].
    kind: u8,
    /// Start in [`Base::msgs`]; the end is the start of the next group.
    start: usize,
}

/// What a description contributes to the relations.
#[derive(Clone)]
pub struct Def {
    pub chat: Option<flown6_catalog::ChatView>,
    pub app: String,
    /// `calls`, `email`, `contacts` or empty (only `views.chat`).
    pub category: String,
    /// Fields from `data` that a row can contribute.
    fields: Vec<String>,
}

impl Def {
    /// `None` if the description contributes nothing.
    pub fn of(chat: Option<&flown6_catalog::ChatView>, app: &str, category: &str) -> Option<Def> {
        let category = match category {
            "calls" | "email" | "contacts" => category,
            _ if chat.is_some() => "",
            _ => return None,
        };
        let mut fields: Vec<String> = vec![];
        if let Some(c) = chat {
            fields.extend([c.thread.clone(), c.sender.clone()]);
            fields.extend(c.direction.iter().chain(&c.recipient).cloned());
        }
        let own: &[&[&str]] = match category {
            "calls" => &[&CALL_PARTNER, &CALL_DIRECTION],
            "email" => &[&EMAIL_FROM, &EMAIL_TO],
            "contacts" => &[
                &CONTACT_IDS,
                &CONTACT_NAME,
                &CONTACT_SELF,
                &CONTACT_NAME_PARTS,
            ],
            _ => &[],
        };
        fields.extend(own.iter().flat_map(|l| l.iter().map(|f| f.to_string())));
        Some(Def {
            chat: chat.cloned(),
            app: app.to_string(),
            category: category.to_string(),
            fields,
        })
    }
}

/// Reads only the fields `0` from `data` (a JSON object); the parser skips all other values
/// without building them (texts, attachments: most of a message).
struct Fields<'a>(&'a [String]);

impl<'de> serde::de::DeserializeSeed<'de> for Fields<'_> {
    type Value = Map<String, J>;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Fields<'_> {
    type Value = Map<String, J>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut out = Map::new();
        while let Some(field) = map.next_key_seed(Field(self.0))? {
            match field {
                Some(name) => {
                    out.insert(name.clone(), map.next_value::<J>()?);
                }
                None => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(out)
    }
}

/// Key of an object: the wanted field or `None`.
struct Field<'a>(&'a [String]);

impl<'de, 'a> serde::de::DeserializeSeed<'de> for Field<'a> {
    type Value = Option<&'a String>;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}

impl<'a> serde::de::Visitor<'_> for Field<'a> {
    type Value = Option<&'a String>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a field name")
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(self.0.iter().find(|f| f.as_str() == v))
    }
}

/// Facts and node metadata of the selection. Immutable; the assembly runs over it.
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub struct Base {
    keys: Vec<String>,
    kinds: Vec<u8>,
    index: HashMap<String, u32>,
    /// Identifiers: spellings with count; contacts and device users: names.
    raws: Vec<HashMap<String, i64>>,
    apps: Vec<BTreeSet<String>>,
    /// Device of a contact entry (index into `devices`), otherwise [`NONE`].
    node_dev: Vec<u32>,
    devices: Vec<String>,
    facts: Vec<Fact>,
    threads: Vec<String>,
    /// Messages of the conversations: (time in ms or [`NO_TS`], record), per group by time.
    msgs: Vec<(i64, i64)>,
    /// Sorted by (conversation, sender, recipient, kind).
    groups: Vec<Group>,
    /// Conversation → participants (senders and recipients), ascending.
    members: Vec<Vec<u32>>,
    /// Node → its groups as sender, by conversation ([`Base::sent`]).
    sent_start: Vec<u32>,
    sent_groups: Vec<u32>,
    /// Node → conversations it takes part in, ascending ([`Base::member_of`]).
    member_start: Vec<u32>,
    member_threads: Vec<u32>,
    /// Grid cell → (count, sum of latitudes, sum of longitudes) in millionths of a degree.
    cells: HashMap<u32, (i64, i64, i64)>,
    /// Messages and emails with a sender.
    pub messages: i64,
    /// Serial number of this pass ([`base_for`]). Preparation and graphs refer by index to exactly
    /// these facts; a new pass over the same selection numbers nodes, conversations and groups
    /// differently (the sections arrive in varying order).
    pub id: u64,
}

impl Base {
    fn group_msgs(&self, g: usize) -> &[(i64, i64)] {
        let end = self.groups.get(g + 1).map_or(self.msgs.len(), |n| n.start);
        &self.msgs[self.groups[g].start..end]
    }

    /// Groups with the sender `node`, ascending (i.e. by conversation).
    fn sent(&self, node: u32) -> &[u32] {
        match self.sent_start.get(node as usize..node as usize + 2) {
            Some(r) => &self.sent_groups[r[0] as usize..r[1] as usize],
            None => &[],
        }
    }

    /// Conversations `node` takes part in, ascending.
    fn member_of(&self, node: u32) -> &[u32] {
        match self.member_start.get(node as usize..node as usize + 2) {
            Some(r) => &self.member_threads[r[0] as usize..r[1] as usize],
            None => &[],
        }
    }
}

struct Pending {
    from: u32,
    to: u32,
    thread: u32,
    ts: i64,
    art: i64,
    kind: u8,
}

/// Builds [`Base`] from rows; the order of the rows does not change the result.
pub struct Builder {
    b: Base,
    /// Shared: every row needs its definition alongside `&mut self` without copying it.
    pub defs: HashMap<String, Arc<Def>>,
    pub prefixes: Vec<String>,
    thread_ix: HashMap<String, u32>,
    dev_ix: HashMap<String, u32>,
    pending: Vec<Pending>,
    /// (conversation, device user): the device user received messages there ([`R_TO_SELF`]).
    joined: Vec<(u32, u32)>,
}

/// Device (source of a merged case) for a path; empty without sources.
pub fn device_of<'a>(prefixes: &[String], path: &'a str) -> &'a str {
    prefixes
        .iter()
        .find(|p| {
            path.len() > p.len() && path.starts_with(p.as_str()) && path.as_bytes()[p.len()] == b'/'
        })
        .map(|p| &path[..p.len()])
        .unwrap_or("")
}

/// The fields from `data` the description needs; `None` if `data` is not a JSON object.
fn parse_fields(def: &Def, data: &str) -> Option<Map<String, J>> {
    let mut json = serde_json::Deserializer::from_str(data);
    let v = serde::de::DeserializeSeed::deserialize(Fields(&def.fields), &mut json).ok()?;
    json.end().ok()?;
    Some(v)
}

/// Identifier in the log: the device user instead of an index into [`Log::parties`].
const P_SELF: u32 = u32::MAX - 1;

/// Kinds of rows in the log ([`LogRow::op`]).
const R_MSG: u8 = 0;
const R_CHAT_MAIL: u8 = 1;
const R_CALL_OUT: u8 = 2;
const R_CALL_IN: u8 = 3;
const R_CALL: u8 = 4;
const R_MAIL: u8 = 5;
const R_CONTACT: u8 = 6;
const R_OWN: u8 = 7;
/// Bit in [`LogRow::op`]: the row has a time.
const R_TIMED: u8 = 0x80;
/// Bit in [`LogRow::op`] of a message: received by the device user (incoming message of a
/// description with a direction). The device user then takes part in the conversation; without a
/// recipient field the message goes to the other participants, which in a one-to-one
/// conversation is the device user alone and in a group all members.
const R_TO_SELF: u8 = 0x40;

/// A row from `artifacts`, as far as it contributes to the relations. Meaning of `a`, `b`, `c`:
///
/// - Message ([`R_MSG`], [`R_CHAT_MAIL`]): sender, recipient (or [`NONE`]), conversation.
/// - Call: `a` = other party.
/// - Email with recipient list ([`R_MAIL`]): sender; recipients = `extra[b..b + c]`.
/// - Contact ([`R_CONTACT`], [`R_OWN`] = entry of the device user): `a` = name (index into
///   [`Log::texts`]) or [`NONE`]; `extra[b]` = `record_key` (index into `texts`), followed by `c`
///   identifiers.
#[derive(Clone, Copy)]
struct LogRow {
    /// Time in the unit of the source ([`Log::unit`]); only valid with [`R_TIMED`].
    ts: i64,
    art: i64,
    a: u32,
    b: u32,
    c: u32,
    op: u8,
}

/// Log: the rows of one description from one device, parsed and with its own tables for
/// identifiers and conversations. [`Builder::replay`] replays it into a pass – fully or for a
/// time range – without reading `data` again. The cache ([`LogCache`]) holds the logs per
/// description: a different scope reassembles the facts from them.
#[derive(Default)]
pub struct Log {
    app: String,
    dev: String,
    /// Divisor from [`LogRow::ts`] to milliseconds (column `ts`: nanoseconds).
    unit: i64,
    /// Identifiers: key, kind ([`K_TEL`], [`K_MAIL`], [`K_NAME`]), spelling.
    parties: Vec<(String, u8, String)>,
    threads: Vec<String>,
    texts: Vec<String>,
    extra: Vec<u32>,
    rows: Vec<LogRow>,
}

impl Log {
    /// Approximate memory use in bytes.
    pub fn bytes(&self) -> usize {
        const TEXT: usize = std::mem::size_of::<String>();
        std::mem::size_of::<Log>()
            + self.app.len()
            + self.dev.len()
            + self.rows.capacity() * std::mem::size_of::<LogRow>()
            + self.extra.capacity() * 4
            + self
                .parties
                .iter()
                .map(|p| p.0.len() + p.2.len() + 2 * TEXT + 8)
                .sum::<usize>()
            + self
                .threads
                .iter()
                .chain(&self.texts)
                .map(|t| t.len() + TEXT)
                .sum::<usize>()
    }
}

/// Writes a [`Log`]: parses rows as the source states them and remembers each spelling of an
/// identifier only once (most rows repeat a few senders).
pub struct LogWriter {
    did: String,
    log: Log,
    /// Field value → identifier, [`P_SELF`] or [`NONE`] (not a participant).
    party_ix: HashMap<String, u32>,
    thread_ix: HashMap<String, u32>,
}

impl LogWriter {
    /// The finished log and its description, trimmed to size.
    pub fn finish(mut self) -> (String, Log) {
        self.log.rows.shrink_to_fit();
        self.log.extra.shrink_to_fit();
        (self.did, self.log)
    }

    fn new(did: &str, app: &str, dev: &str, unit: i64) -> LogWriter {
        LogWriter {
            did: did.to_string(),
            log: Log {
                app: app.to_string(),
                dev: dev.to_string(),
                unit,
                ..Log::default()
            },
            party_ix: HashMap::new(),
            thread_ix: HashMap::new(),
        }
    }

    fn party(&mut self, value: &str) -> u32 {
        if let Some(p) = self.party_ix.get(value) {
            return *p;
        }
        let p = match party(value, &self.log.app) {
            None => NONE,
            Some(p) if p.kind == "self" => P_SELF,
            Some(p) => {
                let kind = match p.kind {
                    "tel" => K_TEL,
                    "mail" => K_MAIL,
                    _ => K_NAME,
                };
                self.log.parties.push((p.key, kind, p.raw));
                self.log.parties.len() as u32 - 1
            }
        };
        self.party_ix.insert(value.to_string(), p);
        p
    }

    fn field_party(&mut self, v: &Map<String, J>, field: &str) -> u32 {
        match v.get(field) {
            Some(J::String(s)) => self.party(s),
            Some(J::Number(n)) => self.party(&n.to_string()),
            _ => NONE,
        }
    }

    /// Key and kind of an identifier ([`K_SELF`] for the device user).
    fn key_kind(&self, p: u32) -> (&str, u8) {
        if p == P_SELF {
            ("@self", K_SELF)
        } else {
            let (key, kind, _) = &self.log.parties[p as usize];
            (key, *kind)
        }
    }

    fn push(&mut self, op: u8, id: i64, ts: Option<i64>, a: u32, b: u32, c: u32) {
        self.log.rows.push(LogRow {
            ts: ts.unwrap_or(0),
            art: id,
            a,
            b,
            c,
            op: if ts.is_some() { op | R_TIMED } else { op },
        });
    }

    /// One row from `artifacts`: the fields from `data`, the time in the unit of the source.
    fn add(&mut self, def: &Def, id: i64, v: &Map<String, J>, ts: Option<i64>, record_key: &str) {
        match def.category.as_str() {
            "contacts" => self.contact(v, id, record_key),
            "calls" => self.call(v, id, ts),
            "email" => {
                if !self.email(v, id, ts) {
                    self.chat(v, def, id, ts, R_CHAT_MAIL);
                }
            }
            _ => self.chat(v, def, id, ts, R_MSG),
        }
    }

    fn chat(&mut self, v: &Map<String, J>, def: &Def, id: i64, ts: Option<i64>, op: u8) {
        let Some(chat) = &def.chat else { return };
        let out = chat
            .direction
            .as_ref()
            .is_some_and(|f| v.get(f).is_some_and(outgoing));
        let from = if out {
            P_SELF
        } else {
            self.field_party(v, &chat.sender)
        };
        if from == NONE {
            return;
        }
        let mut to = match &chat.recipient {
            Some(f) => self.field_party(v, f),
            None => NONE,
        };
        let name = v.get(&chat.thread).and_then(text).unwrap_or_default();
        // Incoming: the device user received it. Without a stated recipient the message goes to the
        // other participants of the conversation (ADR 0030) – in a group all members, not the
        // device user alone. Without a conversation there are no participants to go by.
        let op = if !out && chat.direction.is_some() {
            if to == NONE && name.is_empty() {
                to = P_SELF;
            }
            op | R_TO_SELF
        } else {
            op
        };
        // Merged case: conversations of the same name from different sources are kept apart.
        let thread = match self.thread_ix.get(&name) {
            Some(i) => *i,
            None => {
                let i = self.log.threads.len() as u32;
                self.log.threads.push(if self.log.dev.is_empty() {
                    format!("{}|{name}", self.did)
                } else {
                    format!(
                        "{}|{}",
                        self.did,
                        flown6_case::derived::merged_thread(&self.log.dev, &name)
                    )
                });
                self.thread_ix.insert(name, i);
                i
            }
        };
        self.push(op, id, ts, from, to, thread);
    }

    fn call(&mut self, v: &Map<String, J>, id: i64, ts: Option<i64>) {
        let Some(partner) = CALL_PARTNER
            .iter()
            .map(|f| self.field_party(v, f))
            .find(|p| *p != NONE && *p != P_SELF)
        else {
            return;
        };
        let op = match call_direction(v) {
            1 => R_CALL_OUT,
            2 => R_CALL_IN,
            _ => R_CALL,
        };
        self.push(op, id, ts, partner, NONE, NONE);
    }

    /// `false`: the row does not name sender and recipient; then `views.chat` counts.
    fn email(&mut self, v: &Map<String, J>, id: i64, ts: Option<i64>) -> bool {
        let Some(from) = EMAIL_FROM
            .iter()
            .map(|f| self.field_party(v, f))
            .find(|p| *p != NONE)
        else {
            return false;
        };
        let mut to: Vec<u32> = vec![];
        for f in EMAIL_TO {
            let mut values = vec![];
            if let Some(x) = v.get(f) {
                list_values(x, &mut values);
            }
            for value in values {
                let p = self.party(&value);
                if p == NONE {
                    continue;
                }
                let (key, kind) = self.key_kind(p);
                if kind != K_NAME
                    && key != self.key_kind(from).0
                    && !to.iter().any(|x| self.key_kind(*x).0 == key)
                {
                    to.push(p);
                }
            }
        }
        if to.is_empty() {
            return false;
        }
        let start = self.log.extra.len() as u32;
        self.log.extra.extend(&to);
        self.push(R_MAIL, id, ts, from, start, to.len() as u32);
        true
    }

    fn contact(&mut self, v: &Map<String, J>, id: i64, record_key: &str) {
        let mut ids: Vec<u32> = vec![];
        for f in CONTACT_IDS {
            let mut values = vec![];
            if let Some(x) = v.get(f) {
                list_values(x, &mut values);
            }
            for value in values {
                let p = self.party(&value);
                if p == NONE {
                    continue;
                }
                let (key, kind) = self.key_kind(p);
                if (kind == K_TEL || kind == K_MAIL)
                    && !ids.iter().any(|x| self.key_kind(*x).0 == key)
                {
                    ids.push(p);
                }
            }
        }
        if ids.is_empty() {
            return;
        }
        let field = |f: &str| {
            v.get(f)
                .and_then(text)
                .map(|s| clean(&s))
                .filter(|s| !s.is_empty())
        };
        let name = CONTACT_NAME
            .iter()
            .find_map(|f| field(f))
            .unwrap_or_else(|| {
                [
                    field("first_name").or_else(|| field("given_name")),
                    field("last_name"),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
            });
        let own = CONTACT_SELF.iter().any(|f| v.get(*f).is_some_and(outgoing));
        let mut intern = |s: String| {
            self.log.texts.push(s);
            self.log.texts.len() as u32 - 1
        };
        let name = if name.is_empty() { NONE } else { intern(name) };
        let key = intern(record_key.to_string());
        let start = self.log.extra.len() as u32;
        self.log.extra.push(key);
        self.log.extra.extend(&ids);
        let op = if own { R_OWN } else { R_CONTACT };
        self.push(op, id, None, name, start, ids.len() as u32);
    }
}

/// Mapping of a log's tables to the nodes and conversations of a pass.
struct Replay<'a> {
    log: &'a Log,
    /// Identifier → node, as soon as a row names it.
    nodes: Vec<u32>,
    /// Identifier → how often named (spellings are counted at the end in one step).
    counts: Vec<i64>,
    threads: Vec<u32>,
    /// Conversation of the log → the device user is already recorded as its participant.
    joined: Vec<bool>,
    own: u32,
}

impl Replay<'_> {
    /// Node of a party; the device user belongs to the device of the log.
    fn node(&mut self, b: &mut Builder, p: u32) -> u32 {
        if p == P_SELF {
            if self.own == NONE {
                b.dev(&self.log.dev);
                self.own = b.node(&self_key(&self.log.dev), K_SELF);
            }
            return self.own;
        }
        let i = p as usize;
        if self.nodes[i] == NONE {
            let (key, kind, _) = &self.log.parties[i];
            let n = b.node(key, *kind);
            if !b.b.apps[n as usize].contains(&self.log.app) {
                b.b.apps[n as usize].insert(self.log.app.clone());
            }
            self.nodes[i] = n;
        }
        self.counts[i] += 1;
        self.nodes[i]
    }
}

fn self_key(dev: &str) -> String {
    if dev.is_empty() {
        "@self".into()
    } else {
        format!("@self:{dev}")
    }
}

fn device_key(dev: &str) -> String {
    if dev.is_empty() {
        "geraet".into()
    } else {
        format!("geraet:{dev}")
    }
}

impl Builder {
    /// `prefixes` = sources of a merged case (one device per source).
    pub fn new(defs: HashMap<String, Def>, prefixes: Vec<String>) -> Builder {
        Builder {
            b: Base::default(),
            defs: defs.into_iter().map(|(k, v)| (k, Arc::new(v))).collect(),
            prefixes,
            thread_ix: HashMap::new(),
            dev_ix: HashMap::new(),
            pending: vec![],
            joined: vec![],
        }
    }

    fn node(&mut self, key: &str, kind: u8) -> u32 {
        if let Some(i) = self.b.index.get(key) {
            return *i;
        }
        let i = self.b.keys.len() as u32;
        self.b.keys.push(key.to_string());
        self.b.kinds.push(kind);
        self.b.raws.push(HashMap::new());
        self.b.apps.push(BTreeSet::new());
        self.b.node_dev.push(NONE);
        self.b.index.insert(key.to_string(), i);
        i
    }

    fn dev(&mut self, dev: &str) -> u32 {
        if let Some(i) = self.dev_ix.get(dev) {
            return *i;
        }
        let i = self.b.devices.len() as u32;
        self.b.devices.push(dev.to_string());
        self.dev_ix.insert(dev.to_string(), i);
        self.node(&device_key(dev), K_DEVICE);
        self.node(&self_key(dev), K_SELF);
        i
    }

    #[allow(clippy::too_many_arguments)]
    fn fact(
        &mut self,
        kind: u8,
        a: u32,
        b: u32,
        directed: bool,
        ts: Option<i64>,
        art: i64,
        thread: u32,
    ) {
        if a != b {
            self.b.facts.push(Fact {
                a,
                b,
                kind,
                directed,
                ts: ts.unwrap_or(NO_TS),
                art,
                thread,
            });
        }
    }

    /// One row from `artifacts`: description, `data` (JSON), time (ms), path, `record_key`.
    pub fn add_row(
        &mut self,
        id: i64,
        did: &str,
        data: &str,
        ts: Option<i64>,
        path: &str,
        record_key: &str,
    ) {
        let Some(def) = self.defs.get(did).cloned() else {
            return;
        };
        let Some(v) = parse_fields(&def, data) else {
            return;
        };
        let dev = device_of(&self.prefixes, path);
        let mut w = LogWriter::new(did, &def.app, dev, 1);
        w.add(&def, id, &v, ts, record_key);
        self.replay(&w.log, None, None);
    }

    /// Replays the rows of `log` as if they were read here. With `from`/`to` (unit of the
    /// source) only the rows with `from <= ts < to` – the same as the clauses `a.ts >= ?` and
    /// `a.ts < ?` of the query; rows without a time are then dropped.
    pub fn replay(&mut self, log: &Log, from: Option<i64>, to: Option<i64>) {
        let ranged = from.is_some() || to.is_some();
        let mut rp = Replay {
            log,
            nodes: vec![NONE; log.parties.len()],
            counts: vec![0; log.parties.len()],
            threads: vec![NONE; log.threads.len()],
            joined: vec![false; log.threads.len()],
            own: NONE,
        };
        for r in &log.rows {
            let timed = r.op & R_TIMED != 0;
            if ranged && (!timed || from.is_some_and(|t| r.ts < t) || to.is_some_and(|t| r.ts >= t))
            {
                continue;
            }
            let ts = timed.then(|| r.ts / log.unit);
            match r.op & !(R_TIMED | R_TO_SELF) {
                op @ (R_MSG | R_CHAT_MAIL) => {
                    let thread = match rp.threads[r.c as usize] {
                        NONE => {
                            let name = &log.threads[r.c as usize];
                            let i = match self.thread_ix.get(name) {
                                Some(i) => *i,
                                None => {
                                    let i = self.b.threads.len() as u32;
                                    self.b.threads.push(name.clone());
                                    self.thread_ix.insert(name.clone(), i);
                                    i
                                }
                            };
                            rp.threads[r.c as usize] = i;
                            i
                        }
                        i => i,
                    };
                    let from = rp.node(self, r.a);
                    let to = if r.b == NONE {
                        NONE
                    } else {
                        rp.node(self, r.b)
                    };
                    if r.op & R_TO_SELF != 0 && !rp.joined[r.c as usize] {
                        rp.joined[r.c as usize] = true;
                        let own = rp.node(self, P_SELF);
                        self.joined.push((thread, own));
                    }
                    self.b.messages += 1;
                    self.pending.push(Pending {
                        from,
                        to,
                        thread,
                        ts: ts.unwrap_or(NO_TS),
                        art: r.art,
                        kind: if op == R_MSG { F_MSG } else { F_MAIL },
                    });
                }
                op @ (R_CALL_OUT | R_CALL_IN | R_CALL) => {
                    let partner = rp.node(self, r.a);
                    let own = rp.node(self, P_SELF);
                    match op {
                        R_CALL_OUT => self.fact(F_CALL, own, partner, true, ts, r.art, NONE),
                        R_CALL_IN => self.fact(F_CALL, partner, own, true, ts, r.art, NONE),
                        _ => self.fact(F_CALL, own, partner, false, ts, r.art, NONE),
                    }
                }
                R_MAIL => {
                    let from = rp.node(self, r.a);
                    for p in &log.extra[r.b as usize..(r.b + r.c) as usize] {
                        let b = rp.node(self, *p);
                        self.fact(F_MAIL, from, b, true, ts, r.art, NONE);
                    }
                    self.b.messages += 1;
                }
                op => {
                    let d = self.dev(&log.dev);
                    let (holder, kind) = if op == R_OWN {
                        (self.node(&self_key(&log.dev), K_SELF), F_LOCAL)
                    } else {
                        let record_key = &log.texts[log.extra[r.b as usize] as usize];
                        let n = self.node(&format!("kontakt:{record_key}"), K_CONTACT);
                        self.b.node_dev[n as usize] = d;
                        (n, F_CONTACT)
                    };
                    if r.a != NONE {
                        *self.b.raws[holder as usize]
                            .entry(log.texts[r.a as usize].clone())
                            .or_default() += 1;
                    }
                    for p in &log.extra[r.b as usize + 1..(r.b + 1 + r.c) as usize] {
                        let b = rp.node(self, *p);
                        self.fact(kind, holder, b, false, None, r.art, NONE);
                    }
                }
            }
        }
        for (i, count) in rp.counts.iter().enumerate() {
            if *count > 0 {
                *self.b.raws[rp.nodes[i] as usize]
                    .entry(log.parties[i].2.clone())
                    .or_default() += count;
            }
        }
    }

    /// A map point from `locations`: device ↔ grid cell.
    pub fn add_location(&mut self, id: i64, lat: f64, lon: f64, ts: Option<i64>, path: &str) {
        let dev = device_of(&self.prefixes, path).to_string();
        self.place(id, lat, lon, ts, &dev);
    }

    /// A map point of the device `dev`.
    pub fn place(&mut self, id: i64, lat: f64, lon: f64, ts: Option<i64>, dev: &str) {
        if !lat.is_finite() || !lon.is_finite() {
            return;
        }
        self.dev(dev);
        let device = self.node(&device_key(dev), K_DEVICE);
        let key = format!(
            "ort:{}_{}",
            (lat * 500.0).floor() as i64,
            (lon * 500.0).floor() as i64
        );
        let cell = self.node(&key, K_CELL);
        let c = self.b.cells.entry(cell).or_default();
        c.0 += 1;
        c.1 += (lat * 1e6 + 0.5).floor() as i64;
        c.2 += (lon * 1e6 + 0.5).floor() as i64;
        self.fact(F_PLACE, device, cell, false, ts, id, NONE);
    }

    /// Empty pass with the same descriptions and sources, for one section of a split query;
    /// [`Builder::absorb`] merges the sections.
    pub fn fork(&self) -> Builder {
        Builder {
            b: Base::default(),
            defs: self.defs.clone(),
            prefixes: self.prefixes.clone(),
            thread_ix: HashMap::new(),
            dev_ix: HashMap::new(),
            pending: vec![],
            joined: vec![],
        }
    }

    /// Takes over the rows of `other` as if they had been read here.
    pub fn absorb(&mut self, other: Builder) {
        let Builder {
            b: o,
            pending,
            joined,
            ..
        } = other;
        let devs: Vec<u32> = o.devices.iter().map(|d| self.dev(d)).collect();
        let map: Vec<u32> = o
            .keys
            .iter()
            .zip(&o.kinds)
            .map(|(key, kind)| self.node(key, *kind))
            .collect();
        for (i, (raws, apps)) in o.raws.into_iter().zip(o.apps).enumerate() {
            let n = map[i] as usize;
            if self.b.raws[n].is_empty() {
                self.b.raws[n] = raws;
            } else {
                for (raw, count) in raws {
                    *self.b.raws[n].entry(raw).or_default() += count;
                }
            }
            if self.b.apps[n].is_empty() {
                self.b.apps[n] = apps;
            } else {
                self.b.apps[n].extend(apps);
            }
            if o.node_dev[i] != NONE {
                self.b.node_dev[n] = devs[o.node_dev[i] as usize];
            }
        }
        let threads: Vec<u32> = o
            .threads
            .into_iter()
            .map(|t| match self.thread_ix.get(&t) {
                Some(i) => *i,
                None => {
                    let i = self.b.threads.len() as u32;
                    self.b.threads.push(t.clone());
                    self.thread_ix.insert(t, i);
                    i
                }
            })
            .collect();
        self.b.facts.extend(o.facts.into_iter().map(|f| Fact {
            a: map[f.a as usize],
            b: map[f.b as usize],
            ..f
        }));
        self.pending.extend(pending.into_iter().map(|m| Pending {
            from: map[m.from as usize],
            to: if m.to == NONE {
                NONE
            } else {
                map[m.to as usize]
            },
            thread: threads[m.thread as usize],
            ..m
        }));
        self.joined.extend(
            joined
                .into_iter()
                .map(|(t, n)| (threads[t as usize], map[n as usize])),
        );
        for (cell, v) in o.cells {
            let c = self.b.cells.entry(map[cell as usize]).or_default();
            c.0 += v.0;
            c.1 += v.1;
            c.2 += v.2;
        }
        self.b.messages += o.messages;
    }

    pub fn finish(mut self) -> Base {
        // Every source is a device, even without communication; without sources the case is the device.
        if self.prefixes.is_empty() {
            self.dev("");
        } else {
            for p in self.prefixes.clone() {
                self.dev(&p);
            }
        }
        // Messages per group (conversation, sender, recipient, kind) by time: the assembly counts a
        // group within the time range with two searches and only then maps it onto the participants.
        let mut pending = std::mem::take(&mut self.pending);
        pending.sort_unstable_by_key(|m| (m.thread, m.from, m.to, m.kind, m.ts, m.art));
        let b = &mut self.b;
        b.msgs.reserve_exact(pending.len());
        for m in &pending {
            let same = b.groups.last().is_some_and(|g| {
                (g.thread, g.from, g.to, g.kind) == (m.thread, m.from, m.to, m.kind)
            });
            if !same {
                b.groups.push(Group {
                    thread: m.thread,
                    from: m.from,
                    to: m.to,
                    kind: m.kind,
                    start: b.msgs.len(),
                });
            }
            b.msgs.push((m.ts, m.art));
        }
        drop(pending);
        // Participants per conversation: senders and recipients of its groups (every message is in
        // a group) and the device user where it received messages, ascending and once each.
        b.members = vec![vec![]; b.threads.len()];
        for (thread, own) in std::mem::take(&mut self.joined) {
            b.members[thread as usize].push(own);
        }
        for g in &b.groups {
            let list = &mut b.members[g.thread as usize];
            list.push(g.from);
            if g.to != NONE {
                list.push(g.to);
            }
        }
        for list in &mut b.members {
            list.sort_unstable();
            list.dedup();
        }
        let n = b.keys.len();
        // Groups and conversations per node; both lists are built in ascending order.
        let mut start = vec![0u32; n + 1];
        for g in &b.groups {
            start[g.from as usize + 1] += 1;
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut next = start.clone();
        b.sent_groups = vec![0; b.groups.len()];
        for (i, g) in b.groups.iter().enumerate() {
            b.sent_groups[next[g.from as usize] as usize] = i as u32;
            next[g.from as usize] += 1;
        }
        b.sent_start = start;
        let mut start = vec![0u32; n + 1];
        for list in &b.members {
            for x in list {
                start[*x as usize + 1] += 1;
            }
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut next = start.clone();
        b.member_threads = vec![0; start[n] as usize];
        for (thread, list) in b.members.iter().enumerate() {
            for x in list {
                b.member_threads[next[*x as usize] as usize] = thread as u32;
                next[*x as usize] += 1;
            }
        }
        b.member_start = start;
        self.b
    }
}

/// Hash for pairs of small numbers (edges): mixes the written values multiplicatively. The
/// standard hash costs several times as much in the pass over all facts.
#[derive(Default)]
struct PairHasher(u64);

impl std::hash::Hasher for PairHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u32(u32::from(*b));
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0.rotate_left(27) ^ u64::from(v)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

struct Uf(Vec<u32>);

impl Uf {
    fn find(&mut self, x: u32) -> u32 {
        let mut root = x;
        while self.0[root as usize] != root {
            root = self.0[root as usize];
        }
        let mut cur = x;
        while cur != root {
            let next = self.0[cur as usize];
            self.0[cur as usize] = root;
            cur = next;
        }
        root
    }

    fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b) as usize] = a.min(b);
        }
    }
}

/// Person ID for a base key (`@self…`, contact, identifier).
fn person_id(key: &str) -> String {
    match key.strip_prefix("@self") {
        Some(dev) => format!("person:nutzer{dev}"),
        None => format!("person:{key}"),
    }
}

/// Base key of a curation entity (person or identifier).
fn key_of_entity(id: &str) -> String {
    if id == "person:nutzer" || id.starts_with("person:nutzer:") {
        format!("@self{}", &id["person:nutzer".len()..])
    } else {
        id.strip_prefix("person:").unwrap_or(id).to_string()
    }
}

#[derive(Default)]
struct Ent {
    id: String,
    ty: &'static str,
    subtype: &'static str,
    label: String,
    custom: Option<String>,
    secondary: Option<String>,
    enriched: bool,
    focus: Vec<&'static str>,
    pinned: bool,
    note: String,
    weight: i64,
    first: Option<i64>,
    last: Option<i64>,
    members: Vec<(String, String)>,
    variants: Vec<String>,
    names: Vec<String>,
    apps: Vec<String>,
    place: Option<(f64, f64)>,
    contacts: i64,
}

#[derive(Default)]
struct Edge {
    a: u32,
    b: u32,
    kinds: [i64; 6],
    total: i64,
    forward: i64,
    backward: i64,
    first: Option<i64>,
    last: Option<i64>,
    /// Conversations from facts with a conversation (only the reference version of the tests); the
    /// conversations from [`Base::msgs`] are counted by [`Graph::threads_of`].
    threads: HashSet<u32>,
    enriched: bool,
}

/// The assembled graph of one level and one time range.
pub struct Graph {
    person_level: bool,
    ents: Vec<Ent>,
    by_id: HashMap<String, u32>,
    /// Base node → entity of this level.
    node_ent: Vec<u32>,
    /// Fact → edge (or [`NONE`]: outside the time range, hidden, folded).
    fact_edge: Vec<u32>,
    edges: Vec<Edge>,
    /// Entity → (neighbour, edge), strongest first.
    adj: Vec<Vec<(u32, u32)>>,
    messages: i64,
    /// What counted during assembly; evidence and conversations of an edge are recomputed with it.
    filter: Filter,
    /// Entity → rank of its ID in text order (sorting without text comparison).
    ent_rank: Vec<u32>,
    /// Entity → its base nodes ([`Graph::nodes_of`]).
    ent_start: Vec<u32>,
    ent_nodes: Vec<u32>,
    /// Edge → number of conversations from [`Base::msgs`]; only counted on output
    /// ([`UNCOUNTED`]), since an excerpt shows only a few of the edges.
    msg_threads: Vec<AtomicU32>,
}

const UNCOUNTED: u32 = u32::MAX;

struct Person {
    id: String,
    members: Vec<u32>,
}

/// Preparation for all graphs over the same facts and the same curation: persons, places,
/// the IDs of both levels, excluded and hidden items. Depends neither on the level nor on the
/// time range; a new time range of the view only rebuilds the edges.
pub struct Prep {
    persons: Vec<Person>,
    /// Base node → person or [`NONE`].
    person_of: Vec<u32>,
    /// Leading grid cell of a place → (count, sum of latitudes, sum of longitudes).
    places: HashMap<u32, (i64, i64, i64)>,
    /// IDs of the entities of both levels.
    ids: Vec<String>,
    /// Person → index of its ID.
    person_ids: Vec<u32>,
    curated: HashMap<String, flown6_case::relations::EntityCuration>,
    excluded: Vec<bool>,
    /// Base node → entity on the identifier level or the person level (index into the IDs).
    kid: Vec<u32>,
    pid: Vec<u32>,
    /// Node has an entity, and neither its identifier nor its person is excluded.
    ok: Vec<bool>,
    /// Rank of each ID in its text order.
    rank: Vec<u32>,
    hidden: HashSet<(u32, u32)>,
}

/// Selection of a graph's facts: time range, excluded and hidden items.
struct Filter {
    prep: Arc<Prep>,
    from: Option<i64>,
    to: Option<i64>,
}

impl Filter {
    fn pair(&self, a: u32, b: u32) -> (u32, u32) {
        if self.prep.rank[a as usize] <= self.prep.rank[b as usize] {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// The connection between the nodes `x` and `y` (both with an entity) is hidden.
    fn hides(&self, x: u32, y: u32) -> bool {
        let p = &self.prep;
        !p.hidden.is_empty()
            && (p
                .hidden
                .contains(&self.pair(p.kid[x as usize], p.kid[y as usize]))
                || p.hidden
                    .contains(&self.pair(p.pid[x as usize], p.pid[y as usize])))
    }

    /// Section of a group's time-sorted messages that lies within the time range.
    fn window(&self, msgs: &[(i64, i64)]) -> (usize, usize) {
        if self.from.is_none() && self.to.is_none() {
            return (0, msgs.len());
        }
        let lo = msgs.partition_point(|m| m.0 == NO_TS || self.from.is_some_and(|t| m.0 < t));
        let hi = match self.to {
            Some(t) => lo + msgs[lo..].partition_point(|m| m.0 <= t),
            None => msgs.len(),
        };
        (lo, hi)
    }
}

fn round5(v: f64) -> f64 {
    (v * 1e5 + 0.5).floor() / 1e5
}

impl Prep {
    pub fn new(base: &Base, cur: &Curation) -> Prep {
        let n = base.keys.len();
        let key = |i: u32| base.keys[i as usize].as_str();
        let ident = |i: u32| base.kinds[i as usize] <= K_NAME;

        // ── Persons: union-find over contact entries, device users and their identifiers ──
        let mut detached: HashSet<u32> = HashSet::new();
        let mut merges: Vec<(u32, u32)> = vec![];
        let mut preferred: HashSet<String> = cur.entities.iter().map(|e| e.id.clone()).collect();
        for m in &cur.merges {
            let Some(member) = base.index.get(&key_of_entity(&m.member)).copied() else {
                continue;
            };
            match &m.target {
                None => {
                    detached.insert(member);
                }
                Some(t) => {
                    let target_key = key_of_entity(t);
                    if let Some(target) = base.index.get(&target_key).copied() {
                        merges.push((member, target));
                        preferred.insert(t.clone());
                        preferred.insert(person_id(&target_key));
                    }
                }
            }
        }
        // An identifier in several contacts of the same device with different names (landline
        // of a family) does not join those contacts; the same name twice does.
        let contact_name = |c: u32| {
            top_key(
                base.raws[c as usize]
                    .iter()
                    .filter(|(k, _)| meaningful_name(k)),
            )
            .map(|s| s.to_lowercase())
        };
        let mut holders: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        for f in &base.facts {
            if f.kind == F_CONTACT {
                holders
                    .entry((f.b, base.node_dev[f.a as usize]))
                    .or_default()
                    .push(f.a);
            }
        }
        let mut ambiguous: HashSet<u32> = HashSet::new();
        for ((id, _), contacts) in &holders {
            let names: HashSet<String> = contacts.iter().filter_map(|c| contact_name(*c)).collect();
            if names.len() > 1 {
                ambiguous.insert(*id);
            }
        }
        let mut uf = Uf((0..n as u32).collect());
        let mut in_uf = vec![false; n];
        let mut merged = vec![false; n];
        for f in &base.facts {
            if f.kind == F_CONTACT || f.kind == F_LOCAL {
                in_uf[f.a as usize] = true;
                if !detached.contains(&f.b) && (f.kind == F_LOCAL || !ambiguous.contains(&f.b)) {
                    in_uf[f.b as usize] = true;
                    uf.union(f.a, f.b);
                }
            }
        }
        for (i, k) in base.kinds.iter().enumerate() {
            if *k == K_SELF {
                in_uf[i] = true;
            }
        }
        for (member, target) in &merges {
            for x in [*member, *target] {
                in_uf[x as usize] = true;
                merged[x as usize] = true;
            }
            uf.union(*member, *target);
        }
        let mut components: HashMap<u32, Vec<u32>> = HashMap::new();
        for i in 0..n as u32 {
            if in_uf[i as usize] {
                components.entry(uf.find(i)).or_default().push(i);
            }
        }
        let mut persons: Vec<Person> = vec![];
        let mut person_of = vec![NONE; n];
        for mut members in components.into_values() {
            if !members.iter().any(|m| {
                matches!(base.kinds[*m as usize], K_SELF | K_CONTACT) || merged[*m as usize]
            }) {
                continue;
            }
            members.sort_by(|a, b| key(*a).cmp(key(*b)));
            let id = match members.iter().find(|m| base.kinds[**m as usize] == K_SELF) {
                Some(own) => person_id(key(*own)),
                // Stable across recomputations: an ID with curation or a merge stays.
                None => members
                    .iter()
                    .map(|m| person_id(key(*m)))
                    .find(|c| preferred.contains(c))
                    .unwrap_or_else(|| {
                        person_id(key(*members
                            .iter()
                            .find(|m| ident(**m))
                            .unwrap_or(&members[0])))
                    }),
            };
            for m in &members {
                person_of[*m as usize] = persons.len() as u32;
            }
            persons.push(Person { id, members });
        }

        // ── Places: adjacent grid cells, strongest first (leader algorithm) ──
        let mut cells: Vec<(u32, i64)> = base.cells.iter().map(|(c, v)| (*c, v.0)).collect();
        cells.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| key(x.0).cmp(key(y.0))));
        let coords = |c: u32| -> (i64, i64) {
            let mut it = key(c)[4..]
                .split('_')
                .map(|s| s.parse::<i64>().unwrap_or(0));
            (it.next().unwrap_or(0), it.next().unwrap_or(0))
        };
        let mut leaders: HashMap<(i64, i64), (usize, u32)> = HashMap::new();
        let mut place_of: HashMap<u32, u32> = HashMap::new();
        let mut places: HashMap<u32, (i64, i64, i64)> = HashMap::new();
        for (order, (cell, _)) in cells.iter().enumerate() {
            let (y, x) = coords(*cell);
            let mut best: Option<(usize, u32)> = None;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if let Some(l) = leaders.get(&(y + dy, x + dx))
                        && best.is_none_or(|b| l.0 < b.0)
                    {
                        best = Some(*l);
                    }
                }
            }
            let leader = match best {
                Some((_, l)) => l,
                None => {
                    leaders.insert((y, x), (order, *cell));
                    *cell
                }
            };
            place_of.insert(*cell, leader);
            let sum = places.entry(leader).or_default();
            let c = base.cells[cell];
            sum.0 += c.0;
            sum.1 += c.1;
            sum.2 += c.2;
        }

        // ── Entity per base node on both levels (for excluding and hiding) ──
        let mut ids: Vec<String> = vec![];
        let mut id_ix: HashMap<String, u32> = HashMap::new();
        let mut intern = |s: &str| -> u32 {
            if let Some(i) = id_ix.get(s) {
                return *i;
            }
            ids.push(s.to_string());
            id_ix.insert(s.to_string(), ids.len() as u32 - 1);
            ids.len() as u32 - 1
        };
        let mut kid = vec![NONE; n];
        let mut pid = vec![NONE; n];
        for i in 0..n {
            let person = person_of[i];
            match base.kinds[i] {
                K_SELF | K_CONTACT => {
                    if person != NONE {
                        kid[i] = intern(&persons[person as usize].id);
                        pid[i] = kid[i];
                    }
                }
                K_CELL => {
                    kid[i] = intern(key(place_of.get(&(i as u32)).copied().unwrap_or(i as u32)));
                    pid[i] = kid[i];
                }
                K_DEVICE => {
                    kid[i] = intern(key(i as u32));
                    pid[i] = kid[i];
                }
                _ => {
                    kid[i] = intern(key(i as u32));
                    pid[i] = if person != NONE {
                        intern(&persons[person as usize].id)
                    } else {
                        kid[i]
                    };
                }
            }
        }
        let person_ids: Vec<u32> = persons.iter().map(|p| intern(&p.id)).collect();
        let curated: HashMap<&str, &flown6_case::relations::EntityCuration> =
            cur.entities.iter().map(|e| (e.id.as_str(), e)).collect();
        let excluded: Vec<bool> = ids
            .iter()
            .map(|id| {
                curated
                    .get(id.as_str())
                    .is_some_and(|e| e.focus.as_deref() == Some("exclude"))
            })
            .collect();
        // Rank of each ID in its text order: `pair` runs several times per fact and would otherwise
        // compare two strings each time (the IDs are unique, the order stays the same).
        let rank: Vec<u32> = {
            let mut order: Vec<u32> = (0..ids.len() as u32).collect();
            order.sort_by(|a, b| ids[*a as usize].cmp(&ids[*b as usize]));
            let mut rank = vec![0u32; ids.len()];
            for (pos, i) in order.iter().enumerate() {
                rank[*i as usize] = pos as u32;
            }
            rank
        };
        let pair = |a: u32, b: u32| {
            if rank[a as usize] <= rank[b as usize] {
                (a, b)
            } else {
                (b, a)
            }
        };
        let hidden: HashSet<(u32, u32)> = cur
            .hidden
            .iter()
            .filter_map(|h| Some(pair(*id_ix.get(&h.a)?, *id_ix.get(&h.b)?)))
            .collect();
        let ok: Vec<bool> = (0..n)
            .map(|i| kid[i] != NONE && !excluded[kid[i] as usize] && !excluded[pid[i] as usize])
            .collect();
        let curated = cur
            .entities
            .iter()
            .map(|e| (e.id.clone(), e.clone()))
            .collect();
        Prep {
            persons,
            person_of,
            places,
            ids,
            person_ids,
            curated,
            excluded,
            kid,
            pid,
            ok,
            rank,
            hidden,
        }
    }
}

impl Graph {
    /// `annotated` = artifacts with a tag or comment (focus "marked").
    pub fn build(
        base: &Base,
        cur: &Curation,
        person_level: bool,
        from: Option<i64>,
        to: Option<i64>,
        annotated: &HashSet<i64>,
    ) -> Graph {
        let prep = Arc::new(Prep::new(base, cur));
        Graph::assemble(base, prep, person_level, from, to, annotated)
    }

    /// Graph of one level and one time range over the preparation `prep` (from the same facts).
    pub fn assemble(
        base: &Base,
        prep: Arc<Prep>,
        person_level: bool,
        from: Option<i64>,
        to: Option<i64>,
        annotated: &HashSet<i64>,
    ) -> Graph {
        let n = base.keys.len();
        let key = |i: u32| base.keys[i as usize].as_str();
        let ident = |i: u32| base.kinds[i as usize] <= K_NAME;
        let filter = Filter {
            prep: prep.clone(),
            from,
            to,
        };
        let Prep {
            persons,
            person_of,
            places,
            ids,
            person_ids,
            curated,
            excluded,
            kid,
            pid,
            hidden,
            ..
        } = &*prep;
        let pair = |a: u32, b: u32| filter.pair(a, b);
        let level = if person_level { pid } else { kid };

        // ── Edges ──
        let mut edges: Vec<Edge> = vec![];
        let mut edge_ix: HashMap<(u32, u32), u32, std::hash::BuildHasherDefault<PairHasher>> =
            HashMap::default();
        let mut fact_edge = vec![NONE; base.facts.len()];
        let mut marked: HashSet<u32> = HashSet::new();
        // Consecutive facts often hit the same edge and conversation (messages of a chat):
        // remembering the last one saves the lookup.
        let mut last: Option<((u32, u32), u32)> = None;
        let mut last_thread = (NONE, NONE);
        for (i, f) in base.facts.iter().enumerate() {
            if f.kind <= F_PLACE
                && (from.is_some() || to.is_some())
                && (f.ts == NO_TS || from.is_some_and(|t| f.ts < t) || to.is_some_and(|t| f.ts > t))
            {
                continue;
            }
            let (ka, kb, pa, pb) = (
                kid[f.a as usize],
                kid[f.b as usize],
                pid[f.a as usize],
                pid[f.b as usize],
            );
            if ka == NONE || kb == NONE || [ka, kb, pa, pb].iter().any(|x| excluded[*x as usize]) {
                continue;
            }
            if !hidden.is_empty()
                && (hidden.contains(&pair(ka, kb)) || hidden.contains(&pair(pa, pb)))
            {
                continue;
            }
            let (a, b) = (level[f.a as usize], level[f.b as usize]);
            if a == b {
                continue;
            }
            let (lo, hi) = pair(a, b);
            let e = match last {
                Some((k, e)) if k == (lo, hi) => e,
                _ => {
                    let e = *edge_ix.entry((lo, hi)).or_insert_with(|| {
                        edges.push(Edge {
                            a: lo,
                            b: hi,
                            ..Edge::default()
                        });
                        edges.len() as u32 - 1
                    });
                    last = Some(((lo, hi), e));
                    e
                }
            };
            fact_edge[i] = e;
            let edge = &mut edges[e as usize];
            edge.kinds[edge_kind(f.kind)] += 1;
            edge.total += 1;
            if f.directed {
                if a == lo {
                    edge.forward += 1;
                } else {
                    edge.backward += 1;
                }
            }
            if f.ts != NO_TS {
                edge.first = Some(edge.first.map_or(f.ts, |t| t.min(f.ts)));
                edge.last = Some(edge.last.map_or(f.ts, |t| t.max(f.ts)));
            }
            if f.thread != NONE && last_thread != (e, f.thread) {
                edge.threads.insert(f.thread);
                last_thread = (e, f.thread);
            }
            if !annotated.is_empty() && annotated.contains(&f.art) {
                marked.insert(a);
                marked.insert(b);
            }
        }
        // Messages of the conversations: per sender over its groups. A group counts with its number
        // within the time range for each target (recipient or other participants); collected per
        // target entity in an array, the edge is only looked up at the end of the sender.
        // Same result as one fact per message and target, without holding those facts.
        #[derive(Clone, Copy)]
        struct Sum {
            kinds: [i64; 3],
            first: i64,
            last: i64,
            marked: bool,
        }
        const EMPTY: Sum = Sum {
            kinds: [0; 3],
            first: i64::MAX,
            last: i64::MIN,
            marked: false,
        };
        let senders: Vec<u32> = (0..n as u32)
            .filter(|x| !base.sent(*x).is_empty() && filter.prep.ok[*x as usize])
            .collect();
        // Sums of the senders `nodes` per (sender entity, target entity); `sums` is empty again afterwards.
        let scan = |nodes: &[u32], sums: &mut Vec<Sum>, out: &mut Vec<(u32, u32, Sum)>| {
            let mut touched: Vec<u32> = vec![];
            for &x in nodes {
                let a = level[x as usize];
                for g in base.sent(x) {
                    let group = &base.groups[*g as usize];
                    let msgs = base.group_msgs(*g as usize);
                    let (lo, hi) = filter.window(msgs);
                    if lo == hi {
                        continue;
                    }
                    let msgs = &msgs[lo..hi];
                    let count = msgs.len() as i64;
                    let timed = msgs.partition_point(|m| m.0 == NO_TS);
                    let (first, last) = if timed < msgs.len() {
                        (msgs[timed].0, msgs[msgs.len() - 1].0)
                    } else {
                        (i64::MAX, i64::MIN)
                    };
                    let noted =
                        !annotated.is_empty() && msgs.iter().any(|m| annotated.contains(&m.1));
                    let kind = edge_kind(group.kind);
                    let one = [group.to];
                    let targets: &[u32] = if group.to == NONE {
                        &base.members[group.thread as usize]
                    } else {
                        &one
                    };
                    for &y in targets {
                        if y == x || !filter.prep.ok[y as usize] || filter.hides(x, y) {
                            continue;
                        }
                        let b = level[y as usize];
                        if b == a {
                            continue;
                        }
                        let s = &mut sums[b as usize];
                        if s.kinds == [0; 3] {
                            touched.push(b);
                        }
                        s.kinds[kind] += count;
                        s.first = s.first.min(first);
                        s.last = s.last.max(last);
                        s.marked |= noted;
                    }
                }
                for b in touched.drain(..) {
                    out.push((a, b, std::mem::replace(&mut sums[b as usize], EMPTY)));
                }
            }
        };
        // The senders are spread over several threads (large group chats have many millions of
        // pairs); the edges are then built in one pass. Tests force the split with threshold 0
        // ([`set_split_min_rows`]).
        let forced = SPLIT_MIN_ROWS.load(Ordering::SeqCst) == 0;
        let piece = if forced { 2 } else { 64 };
        let workers = if base.msgs.len() < 100_000 && !forced {
            1
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .clamp(if forced { 2 } else { 1 }, 8)
                .min(senders.len().div_ceil(piece))
        };
        let mut summed: Vec<(u32, u32, Sum)> = vec![];
        if workers < 2 {
            scan(&senders, &mut vec![EMPTY; ids.len()], &mut summed);
        } else {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let parts: Vec<Vec<(u32, u32, Sum)>> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..workers)
                    .map(|_| {
                        s.spawn(|| {
                            let mut sums = vec![EMPTY; ids.len()];
                            let mut out = vec![];
                            loop {
                                let at = next.fetch_add(piece, Ordering::Relaxed);
                                if at >= senders.len() {
                                    return out;
                                }
                                let end = (at + piece).min(senders.len());
                                scan(&senders[at..end], &mut sums, &mut out);
                            }
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                    .collect()
            });
            summed = parts.into_iter().flatten().collect();
        }
        for (a, b, s) in summed {
            let (lo, hi) = pair(a, b);
            let e = *edge_ix.entry((lo, hi)).or_insert_with(|| {
                edges.push(Edge {
                    a: lo,
                    b: hi,
                    ..Edge::default()
                });
                edges.len() as u32 - 1
            });
            let edge = &mut edges[e as usize];
            let total: i64 = s.kinds.iter().sum();
            for (k, count) in s.kinds.iter().enumerate() {
                edge.kinds[k] += count;
            }
            edge.total += total;
            if a == lo {
                edge.forward += total;
            } else {
                edge.backward += total;
            }
            if s.first != i64::MAX {
                edge.first = Some(edge.first.map_or(s.first, |t| t.min(s.first)));
                edge.last = Some(edge.last.map_or(s.last, |t| t.max(s.last)));
            }
            if s.marked {
                marked.insert(a);
                marked.insert(b);
            }
        }
        // Device ↔ device user: derived, without evidence.
        for dev in &base.devices {
            let (Some(d), Some(s)) = (
                base.index.get(&device_key(dev)),
                base.index.get(&self_key(dev)),
            ) else {
                continue;
            };
            let (a, b) = (level[*d as usize], level[*s as usize]);
            if a == NONE
                || b == NONE
                || excluded[a as usize]
                || excluded[b as usize]
                || hidden.contains(&pair(a, b))
            {
                continue;
            }
            let (lo, hi) = pair(a, b);
            let e = *edge_ix.entry((lo, hi)).or_insert_with(|| {
                edges.push(Edge {
                    a: lo,
                    b: hi,
                    ..Edge::default()
                });
                edges.len() as u32 - 1
            });
            edges[e as usize].kinds[E_OWNS] += 1;
            edges[e as usize].enriched = true;
        }

        // ── Entities: persons, devices and all endpoints ──
        let mut ent_of = vec![NONE; ids.len()];
        let mut ents: Vec<Ent> = vec![];
        let mut ensure = |i: u32, ents: &mut Vec<Ent>| {
            if ent_of[i as usize] == NONE && !excluded[i as usize] {
                ent_of[i as usize] = ents.len() as u32;
                ents.push(Ent {
                    id: ids[i as usize].clone(),
                    ..Ent::default()
                });
            }
        };
        for p in person_ids {
            ensure(*p, &mut ents);
        }
        for dev in &base.devices {
            if let Some(d) = base.index.get(&device_key(dev)) {
                ensure(level[*d as usize], &mut ents);
            }
        }
        for e in &edges {
            ensure(e.a, &mut ents);
            ensure(e.b, &mut ents);
        }
        let label_of = |node: u32| {
            top_key(base.raws[node as usize].iter())
                .cloned()
                .unwrap_or_default()
        };
        let person_label = |p: &Person| {
            let mut names: HashMap<&String, i64> = HashMap::new();
            for m in &p.members {
                if matches!(base.kinds[*m as usize], K_SELF | K_CONTACT) {
                    for (k, c) in &base.raws[*m as usize] {
                        *names.entry(k).or_default() += c;
                    }
                }
            }
            names
        };
        for (pi, p) in persons.iter().enumerate() {
            let e = ent_of[person_ids[pi] as usize];
            if e == NONE {
                continue;
            }
            let ent = &mut ents[e as usize];
            let names = person_label(p);
            let own = p
                .members
                .iter()
                .find(|m| base.kinds[**m as usize] == K_SELF);
            ent.ty = "person";
            ent.contacts = p
                .members
                .iter()
                .filter(|m| base.kinds[**m as usize] == K_CONTACT)
                .count() as i64;
            ent.subtype = if own.is_some() {
                "user"
            } else if ent.contacts > 0 {
                "contact"
            } else {
                "manual"
            };
            ent.label = top_key(
                names
                    .iter()
                    .filter(|(k, _)| meaningful_name(k))
                    .map(|(k, c)| (*k, c)),
            )
            .cloned()
            .unwrap_or_default();
            let mut sorted: Vec<(&String, i64)> = names.iter().map(|(k, c)| (*k, *c)).collect();
            sorted.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(y.0)));
            ent.names = sorted.iter().take(8).map(|(k, _)| (*k).clone()).collect();
            ent.members = p
                .members
                .iter()
                .filter(|m| ident(**m))
                .map(|m| (key(*m).to_string(), label_of(*m)))
                .collect();
            ent.secondary =
                own.map(|s| key(*s)["@self".len()..].trim_start_matches(':').to_string());
            ent.enriched = true;
            if own.is_some() {
                ent.focus.push("user");
            }
        }
        for i in 0..n {
            let e = level[i];
            if e == NONE || ent_of[e as usize] == NONE {
                continue;
            }
            let ent = &mut ents[ent_of[e as usize] as usize];
            match base.kinds[i] {
                K_DEVICE => {
                    ent.ty = "device";
                    ent.label = key(i as u32)
                        .strip_prefix("geraet:")
                        .unwrap_or("")
                        .to_string();
                    ent.focus.push("device");
                }
                K_CELL => {
                    if ent.ty.is_empty() {
                        ent.ty = "place";
                        ent.enriched = true;
                        let (count, lat, lon) = places
                            .get(&base.index[&ent.id])
                            .copied()
                            .unwrap_or((1, 0, 0));
                        ent.place = Some((
                            round5(lat as f64 / count as f64 / 1e6),
                            round5(lon as f64 / count as f64 / 1e6),
                        ));
                    }
                }
                K_TEL | K_MAIL | K_NAME if !person_level || person_of[i] == NONE => {
                    ent.ty = "identifier";
                    ent.subtype = ["tel", "mail", "name"][base.kinds[i] as usize];
                    ent.label = label_of(i as u32);
                    let mut raws: Vec<&String> = base.raws[i].keys().collect();
                    raws.sort();
                    ent.variants = raws.into_iter().take(20).cloned().collect();
                    ent.apps = base.apps[i].iter().cloned().collect();
                    if person_of[i] != NONE {
                        let p = &persons[person_of[i] as usize];
                        ent.secondary = Some(
                            top_key(
                                person_label(p)
                                    .iter()
                                    .filter(|(k, _)| meaningful_name(k))
                                    .map(|(k, c)| (*k, c)),
                            )
                            .cloned()
                            .unwrap_or_default(),
                        );
                    }
                }
                _ => {}
            }
        }
        for ent in ents.iter_mut() {
            if let Some(c) = curated.get(ent.id.as_str()) {
                ent.custom = c.label.clone();
                ent.note = c.note.clone();
                ent.pinned = c.focus.as_deref() == Some("pin");
                if ent.pinned {
                    ent.focus.push("pinned");
                }
            }
        }
        for m in &marked {
            if ent_of[*m as usize] != NONE {
                ents[ent_of[*m as usize] as usize].focus.push("marked");
            }
        }
        // Rewrite edges onto entities, neighbourhood and weights.
        let mut adj: Vec<Vec<(u32, u32)>> = vec![vec![]; ents.len()];
        for (i, e) in edges.iter_mut().enumerate() {
            e.a = ent_of[e.a as usize];
            e.b = ent_of[e.b as usize];
            adj[e.a as usize].push((e.b, i as u32));
            adj[e.b as usize].push((e.a, i as u32));
            for x in [e.a, e.b] {
                let ent = &mut ents[x as usize];
                ent.weight += e.total;
                if let Some(t) = e.first {
                    ent.first = Some(ent.first.map_or(t, |f| f.min(t)));
                }
                if let Some(t) = e.last {
                    ent.last = Some(ent.last.map_or(t, |l| l.max(t)));
                }
            }
        }
        // Rank of the ID instead of the ID itself: the same order without text comparison.
        let mut ent_rank = vec![0u32; ents.len()];
        for (i, e) in ent_of.iter().enumerate() {
            if *e != NONE {
                ent_rank[*e as usize] = filter.prep.rank[i];
            }
        }
        for list in adj.iter_mut() {
            list.sort_unstable_by_key(|x| {
                (
                    std::cmp::Reverse(edges[x.1 as usize].total),
                    ent_rank[x.0 as usize],
                )
            });
        }
        let node_ent: Vec<u32> = level
            .iter()
            .map(|e| {
                if *e == NONE {
                    NONE
                } else {
                    ent_of[*e as usize]
                }
            })
            .collect();
        let by_id = ents
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i as u32))
            .collect();
        let mut ent_start = vec![0u32; ents.len() + 1];
        for e in node_ent.iter().filter(|e| **e != NONE) {
            ent_start[*e as usize + 1] += 1;
        }
        for i in 0..ents.len() {
            ent_start[i + 1] += ent_start[i];
        }
        let mut next = ent_start.clone();
        let mut ent_nodes = vec![0u32; ent_start[ents.len()] as usize];
        for (node, e) in node_ent.iter().enumerate() {
            if *e != NONE {
                ent_nodes[next[*e as usize] as usize] = node as u32;
                next[*e as usize] += 1;
            }
        }
        let msg_threads = (0..edges.len())
            .map(|_| AtomicU32::new(UNCOUNTED))
            .collect();
        Graph {
            person_level,
            ents,
            by_id,
            node_ent,
            fact_edge,
            edges,
            adj,
            messages: base.messages,
            filter,
            ent_rank,
            ent_start,
            ent_nodes,
            msg_threads,
        }
    }

    fn nodes_of(&self, ent: u32) -> &[u32] {
        let r = &self.ent_start[ent as usize..ent as usize + 2];
        &self.ent_nodes[r[0] as usize..r[1] as usize]
    }

    /// Groups of messages behind the connection `ea` ↔ `eb`: `f(group, section of its
    /// messages within the time range, sender belongs to ea)`, once per pair of sender and target –
    /// as often as the group's messages count for the connection.
    fn message_groups(
        &self,
        base: &Base,
        ea: u32,
        eb: u32,
        f: &mut dyn FnMut(usize, usize, usize, bool),
    ) {
        let fl = &self.filter;
        let mut emit = |g: u32, from_a: bool| {
            let (lo, hi) = fl.window(base.group_msgs(g as usize));
            if lo < hi {
                f(g as usize, lo, hi, from_a);
            }
        };
        for (from_a, senders, targets) in [(true, ea, eb), (false, eb, ea)] {
            for &x in self.nodes_of(senders) {
                let sent = base.sent(x);
                if sent.is_empty() || !fl.prep.ok[x as usize] {
                    continue;
                }
                for &y in self.nodes_of(targets) {
                    if !fl.prep.ok[y as usize] || fl.hides(x, y) {
                        continue;
                    }
                    // Groups of the sender in conversations the target takes part in
                    // (a recipient always takes part). Both lists are sorted by conversation:
                    // walk them side by side, or search in the much longer one.
                    let member_of = base.member_of(y);
                    if member_of.len() * 16 < sent.len() {
                        for &thread in member_of {
                            let at =
                                sent.partition_point(|g| base.groups[*g as usize].thread < thread);
                            for &g in &sent[at..] {
                                let group = &base.groups[g as usize];
                                if group.thread != thread {
                                    break;
                                }
                                if group.to == NONE || group.to == y {
                                    emit(g, from_a);
                                }
                            }
                        }
                    } else if sent.len() * 16 < member_of.len() {
                        for &g in sent {
                            let group = &base.groups[g as usize];
                            if group.to == y
                                || (group.to == NONE
                                    && member_of.binary_search(&group.thread).is_ok())
                            {
                                emit(g, from_a);
                            }
                        }
                    } else {
                        let (mut i, mut j) = (0, 0);
                        while i < sent.len() && j < member_of.len() {
                            let group = &base.groups[sent[i] as usize];
                            match group.thread.cmp(&member_of[j]) {
                                std::cmp::Ordering::Less => i += 1,
                                std::cmp::Ordering::Greater => j += 1,
                                std::cmp::Ordering::Equal => {
                                    if group.to == NONE || group.to == y {
                                        emit(sent[i], from_a);
                                    }
                                    i += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Number of conversations behind the edge; counted the first time.
    fn threads_of(&self, base: &Base, edge: u32) -> usize {
        let e = &self.edges[edge as usize];
        let mut count = e.threads.len();
        if e.kinds[edge_kind(F_MSG)] + e.kinds[edge_kind(F_MAIL)] > 0 && !base.groups.is_empty() {
            let known = &self.msg_threads[edge as usize];
            let mut n = known.load(Ordering::Relaxed);
            if n == UNCOUNTED {
                let mut threads: Vec<u32> = vec![];
                self.message_groups(base, e.a, e.b, &mut |g, _, _, _| {
                    threads.push(base.groups[g].thread)
                });
                threads.sort_unstable();
                threads.dedup();
                n = threads.len() as u32;
                known.store(n, Ordering::Relaxed);
            }
            count += n as usize;
        }
        count
    }

    fn ent_json(&self, i: u32) -> J {
        let e = &self.ents[i as usize];
        json!({
            "id": e.id,
            "type": e.ty,
            "subtype": e.subtype,
            "label": e.label,
            "customLabel": e.custom,
            "secondary": e.secondary,
            "enriched": e.enriched,
            "focus": e.focus,
            "pinned": e.pinned,
            "note": e.note,
            "weight": e.weight,
            "degree": self.adj[i as usize].len(),
            "first": e.first,
            "last": e.last,
            "members": e.members.iter().map(|(id, label)| json!({ "id": id, "label": label })).collect::<Vec<_>>(),
            "variants": e.variants,
            "names": e.names,
            "apps": e.apps,
            "lat": e.place.map(|p| p.0),
            "lon": e.place.map(|p| p.1),
            "contacts": e.contacts,
        })
    }

    fn edge_json(&self, base: &Base, i: u32) -> J {
        let e = &self.edges[i as usize];
        let mut kinds = Map::new();
        for k in KIND_ORDER {
            if e.kinds[k] > 0 {
                kinds.insert(KINDS[k].into(), json!(e.kinds[k]));
            }
        }
        json!({
            "a": self.ents[e.a as usize].id,
            "b": self.ents[e.b as usize].id,
            "kinds": kinds,
            "total": e.total,
            "forward": e.forward,
            "backward": e.backward,
            "first": e.first,
            "last": e.last,
            "threads": self.threads_of(base, i),
            "enriched": e.enriched,
        })
    }

    fn rank(&self, list: &mut [u32]) {
        list.sort_by(|a, b| {
            let (x, y) = (&self.ents[*a as usize], &self.ents[*b as usize]);
            y.weight
                .cmp(&x.weight)
                .then_with(|| self.ent_rank[*a as usize].cmp(&self.ent_rank[*b as usize]))
        });
    }

    fn focus(&self) -> Vec<u32> {
        let mut seeds: Vec<u32> = (0..self.ents.len() as u32)
            .filter(|i| !self.ents[*i as usize].focus.is_empty())
            .collect();
        let order = |i: u32| match self.ents[i as usize].focus[0] {
            "device" => 0,
            "user" => 1,
            _ => 2,
        };
        seeds.sort_by(|a, b| {
            let (x, y) = (&self.ents[*a as usize], &self.ents[*b as usize]);
            order(*a)
                .cmp(&order(*b))
                .then_with(|| y.weight.cmp(&x.weight))
                .then_with(|| self.ent_rank[*a as usize].cmp(&self.ent_rank[*b as usize]))
        });
        seeds.truncate(FOCUS_SEEDS);
        let mut seen: HashSet<u32> = seeds.iter().copied().collect();
        let mut out = seeds.clone();
        for s in seeds {
            let (mut taken, mut places) = (0, 0);
            for (o, _) in &self.adj[s as usize] {
                if taken >= FOCUS_EXPAND || out.len() >= FOCUS_NODES {
                    break;
                }
                if self.ents[*o as usize].ty == "place" {
                    if places >= FOCUS_PLACES {
                        continue;
                    }
                    places += 1;
                }
                taken += 1;
                if seen.insert(*o) {
                    out.push(*o);
                }
            }
        }
        out
    }

    fn path(&self, a: u32, b: u32) -> Option<Vec<u32>> {
        let mut prev: HashMap<u32, u32> = HashMap::from([(a, a)]);
        let mut queue: VecDeque<(u32, usize)> = VecDeque::from([(a, 0)]);
        while let Some((x, depth)) = queue.pop_front() {
            if x == b {
                let mut out = vec![b];
                let mut cur = b;
                while cur != a {
                    cur = prev[&cur];
                    out.push(cur);
                }
                out.reverse();
                return Some(out);
            }
            if depth >= PATH_DEPTH {
                continue;
            }
            for (o, _) in &self.adj[x as usize] {
                if !prev.contains_key(o) {
                    prev.insert(*o, x);
                    queue.push_back((*o, depth + 1));
                }
            }
        }
        None
    }

    fn matches(&self, i: u32, q: &str) -> bool {
        let e = &self.ents[i as usize];
        let hit = |s: &str| s.to_lowercase().contains(q);
        hit(&e.id)
            || hit(&e.label)
            || e.custom.as_deref().is_some_and(hit)
            || e.secondary.as_deref().is_some_and(hit)
            || e.variants.iter().any(|s| hit(s))
            || e.names.iter().any(|s| hit(s))
            || e.members.iter().any(|(id, label)| hit(id) || hit(label))
    }

    /// Excerpt by `r.mode`; `have` = entities the diagram already shows (for the edges).
    pub fn view(&self, base: &Base, r: &Request) -> J {
        let get = |id: &String| self.by_id.get(id).copied();
        let ids: Vec<u32> = r.ids.iter().filter_map(get).collect();
        let mut more: Option<usize> = None;
        let mut found: Option<bool> = None;
        let mut nodes: Vec<u32> = match r.mode.as_str() {
            "top" => {
                let mut all: Vec<u32> = (0..self.ents.len() as u32)
                    .filter(|i| !self.adj[*i as usize].is_empty())
                    .collect();
                self.rank(&mut all);
                all.truncate(r.limit.unwrap_or(TOP_DEFAULT).clamp(1, TOP_MAX));
                all
            }
            "neighbors" => match ids.first() {
                Some(id) => {
                    let list = &self.adj[*id as usize];
                    more = Some(list.len());
                    let limit = r.limit.unwrap_or(15).clamp(1, NEIGHBOR_MAX);
                    std::iter::once(*id)
                        .chain(list.iter().skip(r.offset).take(limit).map(|x| x.0))
                        .collect()
                }
                None => vec![],
            },
            "path" => {
                let p = if ids.len() == 2 && r.ids.len() == 2 {
                    self.path(ids[0], ids[1])
                } else {
                    None
                };
                found = Some(p.is_some());
                p.unwrap_or_default()
            }
            "common" => {
                let mut out = ids.clone();
                if ids.len() >= 2 && ids.len() == r.ids.len() {
                    let mut score: HashMap<u32, (usize, i64)> = HashMap::new();
                    for id in &ids {
                        for (o, e) in &self.adj[*id as usize] {
                            let s = score.entry(*o).or_default();
                            s.0 += 1;
                            s.1 += self.edges[*e as usize].total;
                        }
                    }
                    let mut common: Vec<(u32, i64)> = score
                        .into_iter()
                        .filter(|(o, s)| s.0 == ids.len() && !ids.contains(o))
                        .map(|(o, s)| (o, s.1))
                        .collect();
                    common.sort_by(|x, y| {
                        y.1.cmp(&x.1).then_with(|| {
                            self.ent_rank[x.0 as usize].cmp(&self.ent_rank[y.0 as usize])
                        })
                    });
                    found = Some(!common.is_empty());
                    out.extend(common.into_iter().take(COMMON_MAX).map(|x| x.0));
                }
                out
            }
            "nodes" => ids,
            "search" => {
                let q = r.q.to_lowercase();
                let mut all: Vec<u32> = if q.is_empty() {
                    vec![]
                } else {
                    (0..self.ents.len() as u32)
                        .filter(|i| self.matches(*i, &q))
                        .collect()
                };
                self.rank(&mut all);
                more = Some(all.len());
                all.truncate(SEARCH_MAX);
                all
            }
            _ => self.focus(),
        };
        let mut seen = HashSet::new();
        nodes.retain(|x| seen.insert(*x));
        let mut edges: Vec<u32> = vec![];
        if r.mode != "search" {
            let mut set: HashSet<u32> = nodes.iter().copied().collect();
            set.extend(r.have.iter().filter_map(get));
            for x in &set {
                for (o, e) in &self.adj[*x as usize] {
                    if self.edges[*e as usize].a == *x && set.contains(o) {
                        edges.push(*e);
                    }
                }
            }
            edges.sort_by(|x, y| {
                let (p, q) = (&self.edges[*x as usize], &self.edges[*y as usize]);
                q.total
                    .cmp(&p.total)
                    .then_with(|| self.ent_rank[p.a as usize].cmp(&self.ent_rank[q.a as usize]))
                    .then_with(|| self.ent_rank[p.b as usize].cmp(&self.ent_rank[q.b as usize]))
            });
        }
        json!({
            "level": if self.person_level { "person" } else { "identifier" },
            "nodes": nodes.iter().map(|i| self.ent_json(*i)).collect::<Vec<_>>(),
            "edges": edges.iter().map(|i| self.edge_json(base, *i)).collect::<Vec<_>>(),
            "entities": self.ents.len(),
            "connections": self.edges.len(),
            "messages": self.messages,
            "more": more,
            "found": found,
        })
    }

    /// Evidence of a connection: artifacts (newest first) with kind and direction relative to `a` → `b`,
    /// plus the count per kind and the conversations. `(total, page, kinds, conversations)`.
    #[allow(clippy::type_complexity)]
    pub fn evidence(
        &self,
        base: &Base,
        a: &str,
        b: &str,
        kind: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> (
        usize,
        Vec<(i64, Option<i64>, &'static str, u8, Option<String>)>,
        J,
        J,
    ) {
        let (Some(ea), Some(eb)) = (self.by_id.get(a).copied(), self.by_id.get(b).copied()) else {
            return (0, vec![], json!({}), json!([]));
        };
        let Some(edge) = self.adj[ea as usize]
            .iter()
            .find(|x| x.0 == eb)
            .map(|x| x.1)
        else {
            return (0, vec![], json!({}), json!([]));
        };
        // (time, record, kind, direction, conversation)
        let mut rows: Vec<(i64, i64, usize, u8, u32)> = vec![];
        let mut threads: HashMap<u32, i64> = HashMap::new();
        for (i, f) in base.facts.iter().enumerate() {
            if self.fact_edge[i] != edge {
                continue;
            }
            if kind.is_none_or(|k| KINDS[edge_kind(f.kind)] == k) {
                let dir = if !f.directed {
                    0
                } else if self.node_ent[f.a as usize] == ea {
                    1
                } else {
                    2
                };
                rows.push((f.ts, f.art, edge_kind(f.kind), dir, f.thread));
                if f.thread != NONE {
                    *threads.entry(f.thread).or_default() += 1;
                }
            }
        }
        let e = &self.edges[edge as usize];
        if e.kinds[edge_kind(F_MSG)] + e.kinds[edge_kind(F_MAIL)] > 0 {
            // A group counts once per target in this connection for the conversation; its
            // messages are the evidence, each once.
            let mut groups: Vec<(usize, usize, usize, bool)> = vec![];
            self.message_groups(base, ea, eb, &mut |g, lo, hi, from_a| {
                let group = &base.groups[g];
                if kind.is_none_or(|k| KINDS[edge_kind(group.kind)] == k) {
                    *threads.entry(group.thread).or_default() += (hi - lo) as i64;
                    groups.push((g, lo, hi, from_a));
                }
            });
            groups.sort_unstable();
            groups.dedup_by_key(|x| x.0);
            rows.reserve(groups.iter().map(|x| x.2 - x.1).sum());
            for (g, lo, hi, from_a) in groups {
                let group = &base.groups[g];
                let (k, dir) = (edge_kind(group.kind), if from_a { 1 } else { 2 });
                rows.extend(
                    base.group_msgs(g)[lo..hi]
                        .iter()
                        .map(|m| (m.0, m.1, k, dir, group.thread)),
                );
            }
        }
        // Newest first, without time last; the same record only once.
        rows.sort_unstable_by_key(|r| std::cmp::Reverse((r.0, r.1)));
        rows.dedup_by_key(|r| r.1);
        let total = rows.len();
        let page = rows
            .into_iter()
            .skip(offset)
            .take(limit.clamp(1, EVIDENCE_MAX))
            .map(|(ts, art, k, dir, thread)| {
                (
                    art,
                    Some(ts).filter(|t| *t != NO_TS),
                    KINDS[k],
                    dir,
                    (thread != NONE).then(|| base.threads[thread as usize].clone()),
                )
            })
            .collect();
        let mut kinds = Map::new();
        for k in KIND_ORDER {
            if e.kinds[k] > 0 {
                kinds.insert(KINDS[k].into(), json!(e.kinds[k]));
            }
        }
        let mut list: Vec<(&String, i64)> = threads
            .iter()
            .map(|(t, c)| (&base.threads[*t as usize], *c))
            .collect();
        list.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(y.0)));
        let threads = list
            .iter()
            .take(20)
            .map(|(t, c)| json!({ "thread": t, "count": c }))
            .collect::<Vec<_>>();
        (total, page, J::Object(kinds), J::Array(threads))
    }
}

/// Level of a request: `person` (default) or `identifier`. `kennung` is the identifier level as
/// spelled by viewers up to 2026-11 (the API values were German then); still accepted.
pub fn is_person_level(level: Option<&str>) -> bool {
    !matches!(level, Some("identifier" | "kennung"))
}

/// Request to the view (excerpt or evidence).
#[derive(Default, Clone, Debug)]
pub struct Request {
    /// `focus` (default), `top`, `neighbors`, `path`, `common`, `nodes`, `search`.
    pub mode: String,
    pub person_level: bool,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub ids: Vec<String>,
    pub have: Vec<String>,
    pub limit: Option<usize>,
    pub offset: usize,
    pub q: String,
    pub kind: Option<String>,
}

impl Request {
    pub fn from_json(v: &J) -> Request {
        let list = |k: &str| -> Vec<String> {
            v[k].as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        Request {
            mode: v["mode"].as_str().unwrap_or("focus").to_string(),
            person_level: is_person_level(v["level"].as_str()),
            from: v["from"].as_f64().map(|x| x.floor() as i64),
            to: v["to"].as_f64().map(|x| x.floor() as i64),
            ids: list("ids"),
            have: list("have"),
            limit: v["limit"].as_u64().map(|x| x as usize),
            offset: v["offset"].as_u64().unwrap_or(0) as usize,
            q: v["q"].as_str().unwrap_or_default().to_string(),
            kind: v["kind"].as_str().map(String::from),
        }
    }
}

/// Map points from `locations` with the description and time of their record.
#[derive(Default)]
pub struct Places {
    pub dids: Vec<String>,
    pub devs: Vec<String>,
    pub rows: Vec<Place>,
}

pub struct Place {
    pub art: i64,
    pub lat: f64,
    pub lon: f64,
    /// Time of the point in milliseconds.
    pub t: Option<i64>,
    /// Time of the record (`a.ts`), for the time range of the selection.
    pub ts: Option<i64>,
    pub did: u32,
    pub dev: u32,
}

/// What the cache holds for a description: its rows (one log per device and
/// reading connection) or, under [`PLACES`], the map points.
#[derive(Default)]
pub struct DescLog {
    pub chunks: Vec<Log>,
    pub places: Places,
    pub bytes: usize,
}

impl DescLog {
    pub fn sized(mut self) -> DescLog {
        self.bytes = std::mem::size_of::<DescLog>()
            + self.chunks.iter().map(Log::bytes).sum::<usize>()
            + self.places.rows.capacity() * std::mem::size_of::<Place>()
            + self
                .places
                .dids
                .iter()
                .chain(&self.places.devs)
                .map(|s| s.len() + std::mem::size_of::<String>())
                .sum::<usize>();
        self
    }
}

/// Key of the map points in the cache (no description has this name).
pub const PLACES: &str = "\u{1}locations";

#[derive(Default)]
pub struct LogSet {
    /// Sidecar state if the clauses depend on it (tags, comments, lists), otherwise 0.
    revision: u64,
    /// Description → (log, last used).
    logs: HashMap<String, (Arc<DescLog>, u64)>,
}

/// Logs per clauses (without scope and time range) and description. The viewer shows exactly one
/// case file, and that does not change while it runs; what changes is the sidecar – the
/// clauses that read it carry its state in the key.
#[derive(Default)]
pub struct LogCache {
    pub sets: HashMap<String, LogSet>,
    pub tick: u64,
}

impl LogCache {
    pub fn get(&mut self, set: &str, did: &str) -> Option<Arc<DescLog>> {
        let tick = self.tick;
        let entry = self.sets.get_mut(set)?.logs.get_mut(did)?;
        entry.1 = tick;
        Some(entry.0.clone())
    }

    pub fn put(&mut self, set: &str, revision: u64, did: &str, log: Arc<DescLog>) {
        let tick = self.tick;
        let s = self.sets.entry(set.to_string()).or_default();
        s.revision = revision;
        s.logs.insert(did.to_string(), (log, tick));
    }

    pub fn bytes(&self) -> usize {
        self.sets
            .values()
            .flat_map(|s| s.logs.values())
            .map(|l| l.0.bytes)
            .sum()
    }

    /// Discards what belongs to an older sidecar state and, above `cap` bytes, the least
    /// recently used logs (on a tie the smallest: they are the quickest to
    /// read again).
    pub fn trim(&mut self, revision: u64, cap: usize) {
        self.sets
            .retain(|_, s| s.revision == 0 || s.revision == revision);
        let mut bytes = self.bytes();
        if bytes > cap {
            let mut all: Vec<(u64, usize, String, String)> = self
                .sets
                .iter()
                .flat_map(|(set, s)| {
                    s.logs
                        .iter()
                        .map(move |(did, l)| (l.1, l.0.bytes, set.clone(), did.clone()))
                })
                .collect();
            all.sort();
            for (_, size, set, did) in all {
                if bytes <= cap {
                    break;
                }
                if let Some(s) = self.sets.get_mut(&set) {
                    s.logs.remove(&did);
                    bytes -= size;
                }
            }
            self.sets.retain(|_, s| !s.logs.is_empty());
        }
    }
}

pub fn cached<T>(cache: &Mutex<VecDeque<(String, Arc<T>)>>, key: &str) -> Option<Arc<T>> {
    let g = cache.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

pub fn store<T>(
    cache: &Mutex<VecDeque<(String, Arc<T>)>>,
    key: String,
    value: Arc<T>,
    keep: usize,
) {
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(k, _)| *k != key);
    g.push_back((key, value));
    while g.len() > keep {
        g.pop_front();
    }
}

/// `w` without the clauses for which `drop(position, clause)` holds, and without their values. `None` if
/// the values cannot be mapped to the clauses via the placeholders.
pub fn without(w: &query::Sql, drop: impl Fn(usize, &str) -> bool) -> Option<query::Sql> {
    let mut out = query::Sql::default();
    let mut at = 0;
    for (i, clause) in w.clauses.iter().enumerate() {
        let n = clause.matches('?').count();
        let values = w.values.get(at..at + n)?;
        at += n;
        if !drop(i, clause) {
            out.push(clause.clone(), values.to_vec());
        }
    }
    (at == w.values.len()).then_some(out)
}

/// Key of the clauses `w` in the [`LogCache`] and the sidecar state they depend on.
pub fn log_set(w: &query::Sql, revision: u64) -> (String, u64) {
    let sql = w.sql();
    let revision = if sql.contains("notes.") { revision } else { 0 };
    (format!("{sql}\u{1}{:?}\u{1}{revision}", w.values), revision)
}

/// Reads rows from `artifacts` into logs per description and device.
pub struct Reader<'a> {
    pub defs: &'a HashMap<String, Arc<Def>>,
    pub prefixes: &'a [String],
    pub writers: Vec<LogWriter>,
    /// Most recently written log: the rows of a description follow each other.
    pub last: usize,
    pub rows: u64,
}

impl Reader<'_> {
    /// One row: description, `data` (JSON), `ts` (nanoseconds), path, `record_key`.
    pub fn add_row(
        &mut self,
        id: i64,
        did: &str,
        data: &str,
        ts: Option<i64>,
        path: &str,
        record_key: &str,
    ) {
        self.rows += 1;
        let Some(def) = self.defs.get(did) else {
            return;
        };
        let Some(v) = parse_fields(def, data) else {
            return;
        };
        let dev = device_of(self.prefixes, path);
        let is = |w: &LogWriter| w.did == did && w.log.dev == dev;
        if !self.writers.get(self.last).is_some_and(is) {
            self.last = match self.writers.iter().position(is) {
                Some(i) => i,
                None => {
                    self.writers
                        .push(LogWriter::new(did, &def.app, dev, 1_000_000));
                    self.writers.len() - 1
                }
            };
        }
        self.writers[self.last].add(def, id, &v, ts, record_key);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Android SMS boxes of messages the owner wrote are outgoing, not unknown.
    #[test]
    fn sms_boxes_of_the_owner_are_outgoing() {
        for w in ["Sent", "Draft", "Outbox", "Failed", "Queued"] {
            assert!(outgoing(&J::String(w.into())), "{w}");
        }
        assert!(!outgoing(&J::String("Received".into())));
    }

    #[test]
    fn parties_are_normalised() {
        let k = |v: &str| party(v, "chat").map(|p| p.key);
        assert_eq!(k("+41 79 123 45 67").as_deref(), Some("tel:+41791234567"));
        assert_eq!(k("0041791234567").as_deref(), Some("tel:+41791234567"));
        assert_eq!(
            k("41791234567@s.whatsapp.net").as_deref(),
            Some("tel:+41791234567")
        );
        assert_eq!(k("079 123 45 67").as_deref(), Some("tel:0791234567"));
        assert_eq!(
            k("Quill <Quill@Example.org>").as_deref(),
            Some("mail:quill@example.org")
        );
        assert_eq!(k("Me").as_deref(), Some("@self"));
        assert_eq!(k("unknown"), None);
        assert_eq!(k("123456789@g.us"), None);
        assert_eq!(
            k("Zephyrine Moss").as_deref(),
            Some("name:chat:zephyrine moss")
        );
    }

    fn defs() -> HashMap<String, Def> {
        let chat = flown6_catalog::ChatView {
            thread: "chat".into(),
            sender: "sender".into(),
            body: "body".into(),
            time: "ts".into(),
            direction: Some("outgoing".into()),
            recipient: None,
            media: None,
        };
        HashMap::from([
            (
                "chat".to_string(),
                Def::of(Some(&chat), "org.example.chat", "messaging").unwrap(),
            ),
            (
                "calls".to_string(),
                Def::of(None, "org.example.dialer", "calls").unwrap(),
            ),
            (
                "mail".to_string(),
                Def::of(None, "org.example.mail", "email").unwrap(),
            ),
            (
                "contacts".to_string(),
                Def::of(None, "org.example.contacts", "contacts").unwrap(),
            ),
        ])
    }

    /// Made-up case: Orla (device user) writes with Zephyrine (two identifiers) and the workshop.
    fn base() -> Base {
        let mut b = Builder::new(defs(), vec![]);
        let mut id = 0;
        let mut row = |b: &mut Builder, did: &str, v: J, ts: i64| {
            id += 1;
            b.add_row(
                id,
                did,
                &v.to_string(),
                Some(ts),
                "data/x.db",
                &format!("rk{id}"),
            );
        };
        row(
            &mut b,
            "contacts",
            json!({ "display_name": "Zephyrine Moss", "phones": "+999 555 0107; +999 555 0108", "email": "zeph@example.org" }),
            0,
        );
        row(
            &mut b,
            "contacts",
            json!({ "name": "Haus Nordtor", "phone": "+999 555 0190" }),
            0,
        );
        row(
            &mut b,
            "contacts",
            json!({ "name": "Thane Okoro", "phone": "+999 555 0190" }),
            0,
        );
        for n in 0..6 {
            row(
                &mut b,
                "chat",
                json!({ "chat": "Zephyrine", "sender": "+9995550107", "outgoing": n % 2 == 0, "body": "x" }),
                1000 + n,
            );
        }
        row(
            &mut b,
            "chat",
            json!({ "chat": "Werkstatt", "sender": "Werkstatt", "outgoing": false }),
            2000,
        );
        row(
            &mut b,
            "calls",
            json!({ "number": "+999 555 0108", "direction": "Outgoing" }),
            3000,
        );
        row(
            &mut b,
            "calls",
            json!({ "number": "+999 555 0190", "call_type": "Missed" }),
            3500,
        );
        row(
            &mut b,
            "mail",
            json!({ "from": "Zephyrine <zeph@example.org>", "to": "orla@example.org, Thane <thane@example.org>" }),
            4000,
        );
        b.add_location(100, 47.0001, 8.0001, Some(5000), "data/loc.db");
        b.add_location(101, 47.0021, 8.0001, Some(5001), "data/loc.db");
        b.add_location(102, 46.5, 7.5, Some(5002), "data/loc.db");
        b.finish()
    }

    fn graph(b: &Base, cur: &Curation, person: bool) -> Graph {
        Graph::build(b, cur, person, None, None, &HashSet::new())
    }

    fn ids(v: &J) -> Vec<String> {
        v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn persons_fold_identifiers_and_ambiguous_numbers_stay_apart() {
        let b = base();
        let g = graph(&b, &Curation::default(), true);
        let v = g.view(
            &b,
            &Request {
                mode: "top".into(),
                ..Request::default()
            },
        );
        let all = ids(&v);
        // Three identifiers of Zephyrine are one person; the device user is one person.
        assert!(
            all.contains(&"person:mail:zeph@example.org".to_string()),
            "{all:?}"
        );
        assert!(all.contains(&"person:nutzer".to_string()));
        assert!(!all.iter().any(|i| i == "tel:+9995550107"));
        // The same number in two contacts with different names does not join them.
        assert!(all.contains(&"tel:+9995550190".to_string()), "{all:?}");
        let edge = v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["a"] == "person:mail:zeph@example.org" && e["b"] == "person:nutzer")
            .unwrap();
        assert_eq!(edge["kinds"], json!({ "message": 6, "call": 1 }));
        assert_eq!(edge["forward"], 3, "incoming messages: {edge}");
        assert_eq!(
            edge["backward"], 4,
            "outgoing messages and the call: {edge}"
        );
        // On the identifier level each identifier stays a node and hangs on its person.
        let k = graph(&b, &Curation::default(), false);
        let kv = k.view(
            &b,
            &Request {
                mode: "neighbors".into(),
                ids: vec!["person:mail:zeph@example.org".into()],
                limit: Some(50),
                ..Request::default()
            },
        );
        assert_eq!(kv["more"], 3);
        assert!(
            kv["edges"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["kinds"]["uses"] == 1)
        );
    }

    #[test]
    fn places_cluster_neighbouring_cells() {
        let b = base();
        let g = graph(&b, &Curation::default(), true);
        let v = g.view(&b, &Request::default());
        let places: Vec<&J> = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["type"] == "place")
            .collect();
        assert_eq!(places.len(), 2, "{v}");
        assert!(
            places
                .iter()
                .any(|p| p["weight"] == 2 && p["lat"] == 47.0011)
        );
        // Focus: device and device user first, connected via a derived edge.
        assert_eq!(
            ids(&v)[..2],
            ["geraet".to_string(), "person:nutzer".to_string()]
        );
        assert!(
            v["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kinds"]["owns"] == 1 && e["enriched"] == true)
        );
    }

    #[test]
    fn curation_merges_detaches_hides_and_excludes() {
        use flown6_case::relations::{EntityCuration, HiddenLink, Merge};
        let b = base();
        let cur = Curation {
            entities: vec![EntityCuration {
                id: "name:org.example.chat:werkstatt".into(),
                label: None,
                focus: Some("exclude".into()),
                note: String::new(),
            }],
            merges: vec![
                Merge {
                    member: "tel:+9995550190".into(),
                    target: Some("person:mail:zeph@example.org".into()),
                },
                Merge {
                    member: "tel:+9995550108".into(),
                    target: None,
                },
            ],
            hidden: vec![HiddenLink {
                a: "mail:orla@example.org".into(),
                b: "person:mail:zeph@example.org".into(),
            }],
        };
        let g = graph(&b, &cur, true);
        let v = g.view(
            &b,
            &Request {
                mode: "top".into(),
                ..Request::default()
            },
        );
        let all = ids(&v);
        assert!(
            !all.iter().any(|i| i.contains("werkstatt")),
            "excluded: {all:?}"
        );
        assert!(
            !all.iter().any(|i| i == "tel:+9995550190"),
            "merged: {all:?}"
        );
        assert!(
            all.contains(&"tel:+9995550108".to_string()),
            "split off: {all:?}"
        );
        assert!(
            !all.contains(&"mail:orla@example.org".to_string()),
            "only connection hidden: {all:?}"
        );
        let zeph = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "person:mail:zeph@example.org")
            .unwrap();
        assert_eq!(zeph["members"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn path_common_search_time_and_evidence() {
        let b = base();
        let g = graph(&b, &Curation::default(), true);
        let path = g.view(
            &b,
            &Request {
                mode: "path".into(),
                ids: vec!["mail:thane@example.org".into(), "geraet".into()],
                ..Request::default()
            },
        );
        assert_eq!(
            ids(&path),
            [
                "mail:thane@example.org",
                "person:mail:zeph@example.org",
                "person:nutzer",
                "geraet"
            ]
        );
        let common = g.view(
            &b,
            &Request {
                mode: "common".into(),
                ids: vec!["mail:thane@example.org".into(), "person:nutzer".into()],
                ..Request::default()
            },
        );
        assert_eq!(
            ids(&common)[2..],
            ["person:mail:zeph@example.org".to_string()]
        );
        let found = g.view(
            &b,
            &Request {
                mode: "search".into(),
                q: "ZEPH".into(),
                ..Request::default()
            },
        );
        assert_eq!(ids(&found), ["person:mail:zeph@example.org"]);
        // Time range: only the call at 3000.
        let t = Graph::build(
            &b,
            &Curation::default(),
            true,
            Some(2500),
            Some(3200),
            &HashSet::new(),
        );
        let tv = t.view(
            &b,
            &Request {
                mode: "top".into(),
                ..Request::default()
            },
        );
        let talk: Vec<&J> = tv["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kinds"].get("uses").is_none() && e["total"] != 0)
            .collect();
        assert_eq!(talk.len(), 1, "{tv}");
        assert_eq!(talk[0]["kinds"], json!({ "call": 1 }));
        // Evidence: newest first, direction relative to the requested order.
        let (total, rows, kinds, threads) = g.evidence(
            &b,
            "person:nutzer",
            "person:mail:zeph@example.org",
            None,
            0,
            3,
        );
        assert_eq!((total, rows.len()), (7, 3));
        assert_eq!((rows[0].2, rows[0].3), ("call", 1));
        assert_eq!(kinds, json!({ "message": 6, "call": 1 }));
        assert_eq!(
            threads[0],
            json!({ "thread": "chat|Zephyrine", "count": 6 })
        );
        let (only, ..) = g.evidence(
            &b,
            "person:nutzer",
            "person:mail:zeph@example.org",
            Some("call"),
            0,
            10,
        );
        assert_eq!(only, 1);
    }

    /// Incoming group messages go to all other members, not only to the device user; a one-to-one
    /// conversation with only incoming messages still connects its partner with the device user.
    #[test]
    fn incoming_group_messages_connect_the_members() {
        let mut b = Builder::new(defs(), vec![]);
        let rows = [
            json!({ "chat": "Club", "sender": "+9995550301", "outgoing": false }),
            json!({ "chat": "Club", "sender": "+9995550302", "outgoing": false }),
            json!({ "chat": "Club", "sender": "+9995550303", "outgoing": false }),
            json!({ "chat": "Solo", "sender": "+9995550304", "outgoing": false }),
            // No conversation: only the device user can be the recipient.
            json!({ "sender": "+9995550305", "outgoing": false }),
            json!({ "sender": "+9995550306", "outgoing": false }),
        ];
        for (i, v) in rows.iter().enumerate() {
            let id = i as i64 + 1;
            b.add_row(
                id,
                "chat",
                &v.to_string(),
                Some(1000 + id),
                "data/x.db",
                &format!("rk{id}"),
            );
        }
        let b = b.finish();
        let g = graph(&b, &Curation::default(), false);
        let path = g.view(
            &b,
            &Request {
                mode: "path".into(),
                ids: vec!["tel:+9995550301".into(), "tel:+9995550302".into()],
                ..Request::default()
            },
        );
        assert_eq!(ids(&path), ["tel:+9995550301", "tel:+9995550302"], "{path}");
        let (total, ..) = g.evidence(&b, "tel:+9995550303", "person:nutzer", None, 0, 10);
        assert_eq!(total, 1, "the device user is a member of the group");
        let (total, ..) = g.evidence(&b, "tel:+9995550304", "person:nutzer", None, 0, 10);
        assert_eq!(total, 1, "one-to-one conversation");
        let (total, ..) = g.evidence(&b, "tel:+9995550305", "tel:+9995550306", None, 0, 10);
        assert_eq!(total, 0, "rows without a conversation are not one group");
        let (total, ..) = g.evidence(&b, "tel:+9995550305", "person:nutzer", None, 0, 10);
        assert_eq!(total, 1);
    }

    impl Base {
        /// Reference version: one fact with conversation per message and target, no groups. This is
        /// how [`Builder::finish`] held the messages before the assembly counted groups.
        fn expanded(&self) -> Base {
            let mut o = self.clone();
            for (g, group) in self.groups.iter().enumerate() {
                let one = [group.to];
                let targets: &[u32] = if group.to == NONE {
                    &self.members[group.thread as usize]
                } else {
                    &one
                };
                for m in self.group_msgs(g) {
                    for y in targets.iter().filter(|y| **y != group.from) {
                        o.facts.push(Fact {
                            a: group.from,
                            b: *y,
                            kind: group.kind,
                            directed: true,
                            ts: m.0,
                            art: m.1,
                            thread: group.thread,
                        });
                    }
                }
            }
            o.msgs.clear();
            o.groups.clear();
            o.sent_groups.clear();
            o.sent_start = vec![0; o.keys.len() + 1];
            o
        }
    }

    /// Small random generator with a fixed seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
        fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
            list[self.next(list.len())]
        }
        fn chance(&mut self, percent: usize) -> bool {
            self.next(100) < percent
        }
    }

    const NUMBERS: [&str; 8] = [
        "+9995550101",
        "+9995550102",
        "+9995550103",
        "+9995550104",
        "09995550105",
        "+9995550106",
        "+9995550107",
        "+9995550108",
    ];
    const MAILS: [&str; 4] = [
        "ada@example.org",
        "bela@example.org",
        "cyra@example.org",
        "Dorn <dorn@example.org>",
    ];
    const NAMES: [&str; 5] = ["Nia Voss", "Orrin", "Pell", "me", "unknown"];

    type Row = (i64, &'static str, String, Option<i64>, String, String);
    type Place = (i64, f64, f64, Option<i64>, String);

    /// Made-up rows: conversations with and without direction, with and without recipient, emails
    /// with and without recipient list, calls, contacts, locations; one or two devices.
    fn random_rows(r: &mut Rng, devices: &[&str]) -> (Vec<Row>, Vec<Place>) {
        let mut rows: Vec<Row> = vec![];
        let mut id = 0i64;
        let party = |r: &mut Rng| match r.next(10) {
            0..=5 => r.pick(&NUMBERS).to_string(),
            6..=7 => r.pick(&MAILS).to_string(),
            _ => r.pick(&NAMES).to_string(),
        };
        let path = |r: &mut Rng| match devices {
            [] => "data/x.db".to_string(),
            d => format!("{}/data/x.db", r.pick(d)),
        };
        let ts = |r: &mut Rng| (!r.chance(8)).then(|| r.next(10_000) as i64);
        for _ in 0..(6 + r.next(10)) {
            let mut v = json!({ "name": r.pick(&["Nia Voss", "Orrin Tal", "Haus", "Pell", ""]) });
            if r.chance(80) {
                v["phones"] = json!(format!("{}; {}", r.pick(&NUMBERS), r.pick(&NUMBERS)));
            }
            if r.chance(40) {
                v["email"] = json!(r.pick(&MAILS));
            }
            if r.chance(10) {
                v["is_me"] = json!(true);
            }
            id += 1;
            rows.push((
                id,
                "contacts",
                v.to_string(),
                None,
                path(r),
                format!("rk{id}"),
            ));
        }
        for _ in 0..(150 + r.next(250)) {
            id += 1;
            let thread = format!("T{}", r.next(7));
            let (did, v) = match r.next(4) {
                0 | 1 => (
                    "chat",
                    json!({ "chat": thread, "sender": party(r), "outgoing": r.chance(35) }),
                ),
                2 => {
                    let mut v = json!({ "chat": thread, "sender": party(r) });
                    if r.chance(30) {
                        v["to"] = json!(party(r));
                    }
                    ("room", v)
                }
                _ => {
                    // Category email: with a recipient list one fact per recipient, otherwise `views.chat`.
                    let mut v = json!({ "chat": thread, "sender": r.pick(&MAILS) });
                    if r.chance(40) {
                        v["from"] = json!(r.pick(&MAILS));
                        v["to"] = json!(format!("{}, {}", r.pick(&MAILS), r.pick(&MAILS)));
                    }
                    ("mailbox", v)
                }
            };
            rows.push((id, did, v.to_string(), ts(r), path(r), format!("rk{id}")));
        }
        for _ in 0..r.next(30) {
            id += 1;
            let v = json!({ "number": r.pick(&NUMBERS), "direction": r.pick(&["Outgoing", "Incoming", "Missed", "?"]) });
            rows.push((
                id,
                "calls",
                v.to_string(),
                ts(r),
                path(r),
                format!("rk{id}"),
            ));
        }
        let mut places = vec![];
        for _ in 0..r.next(30) {
            id += 1;
            let (lat, lon) = (
                0.4 + r.next(4) as f64 * 0.002,
                0.3 + r.next(3) as f64 * 0.01,
            );
            places.push((id, lat, lon, ts(r), path(r)));
        }
        (rows, places)
    }

    fn random_defs() -> HashMap<String, Def> {
        let mut d = defs();
        let room = flown6_catalog::ChatView {
            thread: "chat".into(),
            sender: "sender".into(),
            body: "body".into(),
            time: "ts".into(),
            direction: None,
            recipient: Some("to".into()),
            media: None,
        };
        d.insert(
            "room".into(),
            Def::of(Some(&room), "org.example.room", "messaging").unwrap(),
        );
        d.insert(
            "mailbox".into(),
            Def::of(Some(&room), "org.example.mail", "email").unwrap(),
        );
        d
    }

    fn random_curation(r: &mut Rng, g: &Graph, b: &Base) -> Curation {
        use flown6_case::relations::{EntityCuration, HiddenLink, Merge};
        let mut cur = Curation::default();
        let ent = |r: &mut Rng| g.ents[r.next(g.ents.len())].id.clone();
        let ident = |r: &mut Rng| {
            let list: Vec<&String> = b
                .keys
                .iter()
                .zip(&b.kinds)
                .filter(|(_, k)| **k <= K_NAME)
                .map(|(key, _)| key)
                .collect();
            list[r.next(list.len())].clone()
        };
        for _ in 0..r.next(4) {
            cur.entities.push(EntityCuration {
                id: if r.chance(50) { ent(r) } else { ident(r) },
                label: None,
                focus: Some(if r.chance(60) { "exclude" } else { "pin" }.into()),
                note: String::new(),
            });
        }
        for _ in 0..r.next(4) {
            let member = ident(r);
            let target = if r.chance(25) { None } else { Some(ent(r)) };
            if target.as_ref() != Some(&member) && !cur.merges.iter().any(|m| m.member == member) {
                cur.merges.push(Merge { member, target });
            }
        }
        for _ in 0..r.next(4) {
            let (a, b) = if r.chance(50) {
                (ent(r), ent(r))
            } else {
                (ident(r), ident(r))
            };
            cur.hidden.push(HiddenLink { a, b });
        }
        cur
    }

    /// Everything a graph can output: entities, edges, excerpts, evidence of every edge.
    fn everything(b: &Base, g: &Graph) -> Vec<(String, J)> {
        let mut out: Vec<(String, J)> = vec![];
        let mut ents: Vec<u32> = (0..g.ents.len() as u32).collect();
        ents.sort_by(|x, y| g.ents[*x as usize].id.cmp(&g.ents[*y as usize].id));
        for e in &ents {
            out.push((format!("Entity {}", g.ents[*e as usize].id), g.ent_json(*e)));
        }
        let id = |e: u32| g.ents[e as usize].id.clone();
        let mut edges: Vec<u32> = (0..g.edges.len() as u32).collect();
        edges.sort_by_key(|e| (id(g.edges[*e as usize].a), id(g.edges[*e as usize].b)));
        for e in &edges {
            let (a, z) = (id(g.edges[*e as usize].a), id(g.edges[*e as usize].b));
            out.push((format!("Edge {a} – {z}"), g.edge_json(b, *e)));
            for kind in [
                None,
                Some("message"),
                Some("call"),
                Some("email"),
                Some("place"),
                Some("uses"),
            ] {
                for (x, y, offset, limit) in [(&a, &z, 0, 200), (&z, &a, 2, 3)] {
                    let (total, rows, kinds, threads) = g.evidence(b, x, y, kind, offset, limit);
                    out.push((
                        format!("Evidence {x} – {y} {kind:?} from {offset}"),
                        json!({ "total": total, "rows": rows, "kinds": kinds, "threads": threads }),
                    ));
                }
            }
        }
        let some: Vec<String> = ents.iter().step_by(3).map(|e| id(*e)).collect();
        let mut requests = vec![
            Request::default(),
            Request {
                mode: "top".into(),
                limit: Some(200),
                ..Request::default()
            },
            Request {
                mode: "search".into(),
                q: "e".into(),
                ..Request::default()
            },
        ];
        for (i, x) in some.iter().enumerate() {
            requests.push(Request {
                mode: "neighbors".into(),
                ids: vec![x.clone()],
                limit: Some(4),
                offset: i % 3,
                ..Request::default()
            });
            let y = some[(i * 7 + 1) % some.len()].clone();
            requests.push(Request {
                mode: "path".into(),
                ids: vec![x.clone(), y.clone()],
                ..Request::default()
            });
            requests.push(Request {
                mode: "common".into(),
                ids: vec![x.clone(), y],
                have: some.clone(),
                ..Request::default()
            });
        }
        for r in requests {
            out.push((format!("{r:?}"), g.view(b, &r)));
        }
        out
    }

    fn assert_same(what: &str, left: (&Base, &Graph), right: (&Base, &Graph)) {
        let (l, r) = (everything(left.0, left.1), everything(right.0, right.1));
        assert_eq!(l.len(), r.len(), "{what}: number of outputs");
        for ((label, x), (label2, y)) in l.iter().zip(&r) {
            assert_eq!(label, label2, "{what}");
            assert_eq!(x, y, "{what}: {label}");
        }
    }

    /// Groups instead of one fact per message and target: the same answers, on every level, in
    /// every time range, with curation and markings; likewise a case read in sections.
    #[test]
    fn groups_answer_like_one_fact_per_message_and_target() {
        let mut r = Rng(0x5eed_1234_abcd_0001);
        let mut compared = 0;
        for round in 0..10 {
            // Every second round with the senders forced to split over several threads.
            set_split_min_rows(if round % 2 == 1 { 0 } else { 20_000 });
            let devices: &[&str] = if round % 3 == 2 {
                &["asservat-a", "asservat-b"]
            } else {
                &[]
            };
            let (rows, places) = random_rows(&mut r, devices);
            let new = || {
                Builder::new(
                    random_defs(),
                    devices.iter().map(|d| d.to_string()).collect(),
                )
            };
            let mut whole = new();
            let mut parts = [whole.fork(), whole.fork(), whole.fork()];
            for (i, (id, did, data, ts, path, key)) in rows.iter().enumerate() {
                whole.add_row(*id, did, data, *ts, path, key);
                parts[(i / 7) % 3].add_row(*id, did, data, *ts, path, key);
            }
            for (i, (id, lat, lon, ts, path)) in places.iter().enumerate() {
                whole.add_location(*id, *lat, *lon, *ts, path);
                parts[i % 3].add_location(*id, *lat, *lon, *ts, path);
            }
            let b = whole.finish();
            let mut joined = new();
            for p in parts {
                joined.absorb(p);
            }
            let joined = joined.finish();
            let old = b.expanded();
            assert!(
                old.facts.len() > b.facts.len() + b.msgs.len(),
                "groups with several targets"
            );
            let plain = Graph::build(&b, &Curation::default(), true, None, None, &HashSet::new());
            for case in 0..6 {
                let cur = if case == 0 {
                    Curation::default()
                } else {
                    random_curation(&mut r, &plain, &b)
                };
                let (from, to) = match case % 4 {
                    0 => (None, None),
                    1 => (Some(r.next(6000) as i64), Some(4000 + r.next(6000) as i64)),
                    2 => (Some(r.next(9000) as i64), None),
                    _ => (None, Some(r.next(9000) as i64)),
                };
                let annotated: HashSet<i64> = if case % 2 == 0 {
                    HashSet::new()
                } else {
                    (0..5)
                        .map(|_| r.next(rows.len() + places.len()) as i64 + 1)
                        .collect()
                };
                for person in [true, false] {
                    let what = format!(
                        "Round {round}, case {case}, persons {person}, {from:?}–{to:?}, {cur:?}"
                    );
                    let g = Graph::build(&b, &cur, person, from, to, &annotated);
                    let o = Graph::build(&old, &cur, person, from, to, &annotated);
                    assert_same(&what, (&old, &o), (&b, &g));
                    let j = Graph::build(&joined, &cur, person, from, to, &annotated);
                    assert_same(&format!("in sections: {what}"), (&b, &g), (&joined, &j));
                    compared += g.edges.len();
                }
            }
        }
        set_split_min_rows(20_000);
        assert!(compared > 1000, "{compared} edges compared");
    }

    /// A time range when replaying the logs gives the same as a pass that only reads the
    /// rows of the time range (`a.ts >= from AND a.ts < to`; contacts do not follow it).
    #[test]
    fn replaying_a_range_equals_reading_only_its_rows() {
        const NS: i64 = 1_000_000;
        let mut r = Rng(0x5eed_77aa_0000_0003);
        let mut compared = 0;
        for round in 0..8 {
            let devices: &[&str] = if round % 2 == 1 {
                &["asservat-a", "asservat-b"]
            } else {
                &[]
            };
            let (rows, _) = random_rows(&mut r, devices);
            // Time in nanoseconds, also before 1970 and just next to the limits.
            let rows: Vec<(Row, Option<i64>)> = rows
                .into_iter()
                .map(|row| {
                    let ns = row
                        .3
                        .map(|ms| (ms - 3000) * NS + r.next(3) as i64 * (NS / 2));
                    (row, ns)
                })
                .collect();
            let new = || {
                Builder::new(
                    random_defs(),
                    devices.iter().map(|d| d.to_string()).collect(),
                )
            };
            let proto = new();
            // Two readers like two connections.
            let mut readers: Vec<Reader> = (0..2)
                .map(|_| Reader {
                    defs: &proto.defs,
                    prefixes: &proto.prefixes,
                    writers: vec![],
                    last: 0,
                    rows: 0,
                })
                .collect();
            for (i, ((id, did, data, _, path, key), ns)) in rows.iter().enumerate() {
                readers[(i / 5) % 2].add_row(*id, did, data, *ns, path, key);
            }
            assert_eq!(
                readers.iter().map(|x| x.rows).sum::<u64>(),
                rows.len() as u64
            );
            let logs: Vec<(bool, Log)> = readers
                .into_iter()
                .flat_map(|x| x.writers)
                .map(|w| (w.did == "contacts", w.log))
                .collect();
            for case in 0..5 {
                let (from, to) = match case {
                    0 => (None, None),
                    1 => (
                        Some(r.next(4000) as i64 - 3000),
                        Some(r.next(6000) as i64 + 1000),
                    ),
                    2 => (Some(r.next(8000) as i64 - 3000), None),
                    3 => (None, Some(r.next(8000) as i64 - 3000)),
                    _ => (Some(0), Some(0)),
                };
                let (from_ns, to_ns) = (from.map(|t| t * NS), to.map(|t| t * NS));
                let mut replayed = new();
                for (contacts, log) in &logs {
                    if *contacts {
                        replayed.replay(log, None, None);
                    } else {
                        replayed.replay(log, from_ns, to_ns);
                    }
                }
                let mut direct = new();
                for ((id, did, data, _, path, key), ns) in &rows {
                    let inside = (from.is_none() && to.is_none())
                        || ns.is_some_and(|t| {
                            from_ns.is_none_or(|f| t >= f) && to_ns.is_none_or(|x| t < x)
                        });
                    if *did == "contacts" || inside {
                        // Like the query: `a.ts / 1000000`.
                        direct.add_row(*id, did, data, ns.map(|t| t / NS), path, key);
                    }
                }
                let (a, b) = (replayed.finish(), direct.finish());
                assert_eq!(a.messages, b.messages, "Round {round}, {from:?}–{to:?}");
                for person in [true, false] {
                    let cur = Curation::default();
                    let g = Graph::build(&a, &cur, person, None, None, &HashSet::new());
                    let h = Graph::build(&b, &cur, person, None, None, &HashSet::new());
                    assert_same(
                        &format!("Round {round}, {from:?}–{to:?}, persons {person}"),
                        (&b, &h),
                        (&a, &g),
                    );
                    compared += g.edges.len();
                }
            }
        }
        assert!(compared > 300, "{compared} edges compared");
    }

    #[test]
    fn log_cache_drops_stale_revisions_and_least_recently_used() {
        let log = |bytes: usize| {
            Arc::new(DescLog {
                bytes,
                ..DescLog::default()
            })
        };
        let mut c = LogCache {
            tick: 1,
            ..LogCache::default()
        };
        c.put("alle", 0, "a", log(100));
        c.put("alle", 0, "b", log(300));
        c.put("tags", 7, "a", log(50));
        c.trim(7, 1000);
        assert_eq!(c.bytes(), 450);
        // Used later: only `b`.
        c.tick = 2;
        assert!(c.get("alle", "b").is_some());
        c.put("alle", 0, "c", log(200));
        // New sidecar state: whatever depended on it is no longer valid.
        c.trim(8, 1000);
        assert!(c.get("tags", "a").is_none() && !c.sets.contains_key("tags"));
        assert_eq!(c.bytes(), 600);
        // Above the limit: the least recently used first, then the smaller one.
        c.trim(8, 550);
        assert!(c.get("alle", "a").is_none());
        assert_eq!(c.bytes(), 500);
        c.trim(8, 400);
        assert!(c.get("alle", "c").is_none() && c.get("alle", "b").is_some());
        c.trim(8, 0);
        assert!(c.sets.is_empty());
        // A log above the limit does not stay around.
        c.put("alle", 0, "gross", log(10_000));
        c.trim(8, 512);
        assert_eq!(c.bytes(), 0);
    }

    #[test]
    fn clauses_without_scope_and_range() {
        use rusqlite::types::Value as V;
        let mut w = query::Sql::default();
        w.push(
            "a.description_id IN (?,?)",
            vec![V::Text("x".into()), V::Text("y".into())],
        );
        w.push("NOT deleted", vec![]);
        w.push("a.ts >= ?", vec![V::Integer(5)]);
        w.push(
            "s.path >= ? AND s.path < ?",
            vec![V::Text("a/".into()), V::Text("a0".into())],
        );
        let rest = without(&w, |i, c| i == 0 || c == "a.ts >= ?").unwrap();
        assert_eq!(rest.clauses, ["NOT deleted", "s.path >= ? AND s.path < ?"]);
        assert_eq!(rest.values, [V::Text("a/".into()), V::Text("a0".into())]);
        // A question mark that is not a placeholder: no mapping, the caller reads as before.
        w.push("a.data LIKE '%?%'", vec![]);
        assert!(without(&w, |_, _| false).is_none());
    }
}
