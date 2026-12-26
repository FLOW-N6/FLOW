//! Windows event logs (`.evtx`), read-only, ADR 0039. Own implementation based on the
//! public format description (libyal "Windows XML Event Log (EVTX) format").
//!
//! Layout: file header (4 KiB, `ElfFile\0`), then chunks of 64 KiB (`ElfChnk\0`) with a
//! table of frequent strings and templates. A record (`**\0\0`) carries number,
//! write time (FILETIME) and the event as Binary XML: tokens for elements, attributes,
//! values and template instances with substitution values. Names and template definitions live in
//! the chunk and are referenced by their offset (inline on first occurrence).
//!
//! Per record a flat view is returned: the fields of `System` (provider, EventID,
//! time, channel, computer, user SID …) and the values of `EventData`/`UserData` as
//! name → text. Values are rendered as text (numbers decimal, hex types `0x…`, GUIDs in
//! `{…}`, times ISO 8601 UTC, SIDs `S-1-…`, binary data hex).
//!
//! Every number from the file is untrusted: offsets are checked against the chunk,
//! recursion is bounded; a broken record is skipped, not the whole file.

use crate::bytes::{le16, le32, le64};
use std::collections::{HashMap, HashSet};

const CHUNK: usize = 65536;
const MAX_DEPTH: usize = 48;
/// Maximum number of nodes created per record: templates that insert their substitution values
/// several times and are nested would otherwise grow exponentially ("billion laughs").
const MAX_NODES: usize = 1 << 20;

/// Is this an EVTX file?
pub fn is_evtx(head: &[u8]) -> bool {
    head.starts_with(b"ElfFile\0")
}

/// An event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Event {
    pub record_id: u64,
    /// Write time of the record (FILETIME).
    pub written: u64,
    /// Fields from `System`: `Provider`, `EventID`, `Qualifiers`, `Version`, `Level`, `Task`,
    /// `Opcode`, `Keywords`, `TimeCreated` (ISO), `EventRecordID`, `ActivityID`, `ProcessID`,
    /// `ThreadID`, `Channel`, `Computer`, `UserID`.
    pub system: Vec<(String, String)>,
    /// Values from `EventData` (name from `Data@Name`, otherwise `Data<n>`) or `UserData` (path of the
    /// leaf elements).
    pub data: Vec<(String, String)>,
}

/// A node of the built tree.
#[derive(Debug, Clone)]
enum Node {
    Element(Element),
    Text(String),
    /// Placeholder in a template: (index, conditional).
    Sub(u16, bool),
}

#[derive(Debug, Clone, Default)]
struct Element {
    name: String,
    attrs: Vec<(String, Vec<Node>)>,
    children: Vec<Node>,
}

/// Substitution value of a template instance.
#[derive(Debug, Clone)]
enum SubValue {
    Null,
    Text(String),
    Xml(Vec<Node>),
}

/// Reader over a chunk.
struct Chunk<'a> {
    b: &'a [u8],
    templates: HashMap<u32, Vec<Node>>,
    /// Templates whose definition is currently being read (abort self-references).
    building: HashSet<u32>,
    /// Remaining nodes of the current record.
    budget: usize,
    /// Embedded BinXML values of the current record that are not readable.
    bad_nested: usize,
}

struct Cursor {
    p: usize,
    end: usize,
}

impl<'a> Chunk<'a> {
    fn name(&self, off: u32) -> Option<String> {
        let o = off as usize;
        let n = usize::from(le16(self.b, o + 6)?);
        Some(crate::bytes::utf16le(self.b.get(o + 8..o + 8 + 2 * n)?))
    }

    /// Name at `off`; if it is inline at the current position, it is skipped.
    fn name_at(&self, c: &mut Cursor, off: u32) -> Option<String> {
        let name = self.name(off)?;
        if off as usize == c.p {
            let n = usize::from(le16(self.b, c.p + 6)?);
            c.p += 8 + 2 * n + 2;
        }
        Some(name)
    }

    /// Reads nodes up to the end of the element or fragment.
    fn nodes(&mut self, c: &mut Cursor, subs: &[SubValue], depth: usize) -> Option<Vec<Node>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut out = Vec::new();
        while c.p < c.end {
            let tok = *self.b.get(c.p)?;
            match tok & 0x0F {
                0x00 => {
                    c.p += 1;
                    break;
                }
                0x01 => out.push(Node::Element(self.element(c, tok, subs, depth)?)),
                0x02..=0x04 => {
                    // End of the enclosing element: the caller consumes the token.
                    break;
                }
                0x05 => {
                    let ty = *self.b.get(c.p + 1)?;
                    c.p += 2;
                    out.push(Node::Text(self.inline_value(c, ty)?));
                }
                0x07 => {
                    let n = usize::from(le16(self.b, c.p + 1)?);
                    c.p += 3;
                    out.push(Node::Text(utf16(self.b.get(c.p..c.p + 2 * n)?)));
                    c.p += 2 * n;
                }
                0x08 => {
                    let v = le16(self.b, c.p + 1)?;
                    c.p += 3;
                    out.push(Node::Text(
                        char::from_u32(u32::from(v))
                            .map(String::from)
                            .unwrap_or_default(),
                    ));
                }
                0x09 => {
                    let off = le32(self.b, c.p + 1)?;
                    c.p += 5;
                    let n = self.name_at(c, off)?;
                    out.push(Node::Text(match n.as_str() {
                        "amp" => "&".into(),
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "quot" => "\"".into(),
                        "apos" => "'".into(),
                        _ => format!("&{n};"),
                    }));
                }
                0x0A => {
                    let off = le32(self.b, c.p + 1)?;
                    c.p += 5;
                    self.name_at(c, off)?;
                }
                0x0B => {
                    let n = usize::from(le16(self.b, c.p + 1)?);
                    c.p += 3 + 2 * n;
                }
                0x0C => {
                    let nodes = self.template_instance(c, depth)?;
                    out.extend(nodes);
                }
                0x0D | 0x0E => {
                    let id = le16(self.b, c.p + 1)?;
                    c.p += 4;
                    out.push(Node::Sub(id, tok & 0x0F == 0x0E));
                }
                0x0F => c.p += 4,
                _ => return None,
            }
        }
        resolve(out, subs, &mut self.budget)
    }

    fn element(
        &mut self,
        c: &mut Cursor,
        tok: u8,
        subs: &[SubValue],
        depth: usize,
    ) -> Option<Element> {
        let has_attrs = tok & 0x40 != 0;
        // Token, dependency ID (2), data size (4), name offset (4)
        let name_off = le32(self.b, c.p + 7)?;
        c.p += 11;
        // An inline name follows directly; the size of the attribute list comes after it.
        let name = self.name_at(c, name_off)?;
        if has_attrs {
            c.p += 4;
        }
        let mut el = Element {
            name,
            ..Default::default()
        };
        // Attributes
        while let Some(&t) = self.b.get(c.p) {
            if t & 0x0F != 0x06 {
                break;
            }
            let off = le32(self.b, c.p + 1)?;
            c.p += 5;
            let an = self.name_at(c, off)?;
            let v = self.attr_value(c, subs, depth)?;
            el.attrs.push((an, v));
        }
        match self.b.get(c.p)? & 0x0F {
            0x03 => {
                c.p += 1;
            }
            0x02 => {
                c.p += 1;
                el.children = self.nodes(c, subs, depth + 1)?;
                match self.b.get(c.p)? & 0x0F {
                    0x04 => c.p += 1,
                    0x00 => {}
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(el)
    }

    /// Value of an attribute: exactly one following value, substitution or character token.
    fn attr_value(
        &mut self,
        c: &mut Cursor,
        _subs: &[SubValue],
        _depth: usize,
    ) -> Option<Vec<Node>> {
        let tok = *self.b.get(c.p)?;
        let n = match tok & 0x0F {
            0x05 => {
                let ty = *self.b.get(c.p + 1)?;
                c.p += 2;
                Node::Text(self.inline_value(c, ty)?)
            }
            0x0D | 0x0E => {
                let id = le16(self.b, c.p + 1)?;
                c.p += 4;
                Node::Sub(id, tok & 0x0F == 0x0E)
            }
            0x08 => {
                let v = le16(self.b, c.p + 1)?;
                c.p += 3;
                Node::Text(
                    char::from_u32(u32::from(v))
                        .map(String::from)
                        .unwrap_or_default(),
                )
            }
            0x09 => {
                let off = le32(self.b, c.p + 1)?;
                c.p += 5;
                Node::Text(format!("&{};", self.name_at(c, off)?))
            }
            _ => return Some(Vec::new()),
        };
        Some(vec![n])
    }

    /// Value in running text (type usually string).
    fn inline_value(&self, c: &mut Cursor, ty: u8) -> Option<String> {
        match ty {
            0x01 => {
                let n = usize::from(le16(self.b, c.p)?);
                let s = utf16(self.b.get(c.p + 2..c.p + 2 + 2 * n)?);
                c.p += 2 + 2 * n;
                Some(s)
            }
            0x02 => {
                let n = usize::from(le16(self.b, c.p)?);
                let s = String::from_utf8_lossy(self.b.get(c.p + 2..c.p + 2 + n)?).into_owned();
                c.p += 2 + n;
                Some(s)
            }
            _ => None,
        }
    }

    /// Template instance: definition (inline or known) and substitution values.
    fn template_instance(&mut self, c: &mut Cursor, depth: usize) -> Option<Vec<Node>> {
        // Token, unknown (1), template ID (4), offset of the definition (4)
        let def_off = le32(self.b, c.p + 6)?;
        c.p += 10;
        if !self.templates.contains_key(&def_off) && !self.building.insert(def_off) {
            return None; // definition refers (indirectly) to itself
        }
        let r = self.template_def(c, def_off, depth);
        self.building.remove(&def_off);
        r?;
        self.template_subs(c, def_off, depth)
    }

    /// Reads the definition of a template (if not yet known) and positions `c` after it.
    fn template_def(&mut self, c: &mut Cursor, def_off: u32, depth: usize) -> Option<()> {
        if def_off as usize == c.p {
            // Definition inline: next offset (4), GUID (16), data size (4), fragment.
            let size = le32(self.b, c.p + 20)? as usize;
            let start = c.p + 24;
            if !self.templates.contains_key(&def_off) {
                let mut tc = Cursor {
                    p: start,
                    end: (start + size).min(self.b.len()),
                };
                let t = self.nodes(&mut tc, &[], depth + 1)?;
                self.templates.insert(def_off, t);
            }
            c.p = start + size;
        } else if !self.templates.contains_key(&def_off) {
            let o = def_off as usize;
            let size = le32(self.b, o + 20)? as usize;
            let start = o + 24;
            let mut tc = Cursor {
                p: start,
                end: (start + size).min(self.b.len()),
            };
            let t = self.nodes(&mut tc, &[], depth + 1)?;
            self.templates.insert(def_off, t);
        }
        Some(())
    }

    /// Read the substitution values of a template instance and insert them.
    fn template_subs(&mut self, c: &mut Cursor, def_off: u32, depth: usize) -> Option<Vec<Node>> {
        // Substitution values
        let n = le32(self.b, c.p)? as usize;
        if n > 4096 {
            return None;
        }
        c.p += 4;
        let mut desc = Vec::with_capacity(n);
        for i in 0..n {
            let size = usize::from(le16(self.b, c.p + 4 * i)?);
            let ty = *self.b.get(c.p + 4 * i + 2)?;
            desc.push((size, ty));
        }
        c.p += 4 * n;
        let mut subs = Vec::with_capacity(n);
        for (size, ty) in desc {
            let v = self.b.get(c.p..c.p + size)?;
            let start = c.p;
            if self.budget == 0 {
                return None;
            }
            c.p += size;
            subs.push(match ty {
                0x00 => SubValue::Null,
                0x21 => {
                    let mut ic = Cursor {
                        p: start,
                        end: start + size,
                    };
                    SubValue::Xml(self.nodes(&mut ic, &[], depth + 1).unwrap_or_else(|| {
                        self.bad_nested += 1;
                        Vec::new()
                    }))
                }
                _ => SubValue::Text(value_text(ty, v)),
            });
        }
        let t = self.templates.get(&def_off)?.clone();
        resolve(t, &subs, &mut self.budget)
    }
}

/// Inserts substitution values into a tree (templates are used several times).
/// `budget` counts the nodes created; once it is used up, `None`.
fn resolve(nodes: Vec<Node>, subs: &[SubValue], budget: &mut usize) -> Option<Vec<Node>> {
    *budget = budget.checked_sub(nodes.len())?;
    if subs.is_empty() {
        return Some(nodes);
    }
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        match n {
            Node::Sub(i, _) => match subs.get(usize::from(i)) {
                Some(SubValue::Text(t)) => out.push(Node::Text(t.clone())),
                Some(SubValue::Xml(x)) => {
                    *budget = budget.checked_sub(count(x))?;
                    out.extend(x.iter().cloned());
                }
                _ => {}
            },
            Node::Element(mut e) => {
                // Conditional substitution without a value: the element is dropped.
                let empty_cond = e.children.len() == 1
                    && matches!(e.children[0], Node::Sub(i, true)
                        if matches!(subs.get(usize::from(i)), None | Some(SubValue::Null)));
                if empty_cond {
                    continue;
                }
                let mut attrs = Vec::with_capacity(e.attrs.len());
                for (k, v) in e.attrs {
                    attrs.push((k, resolve(v, subs, budget)?));
                }
                e.attrs = attrs;
                e.children = resolve(e.children, subs, budget)?;
                out.push(Node::Element(e));
            }
            t => out.push(t),
        }
    }
    Some(out)
}

/// Number of nodes of a subtree.
fn count(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            Node::Element(e) => {
                1 + count(&e.children) + e.attrs.iter().map(|(_, v)| count(v)).sum::<usize>()
            }
            _ => 1,
        })
        .fold(0usize, usize::saturating_add)
}

fn utf16(b: &[u8]) -> String {
    crate::bytes::utf16le(b).trim_end_matches('\0').to_string()
}

/// FILETIME → ISO 8601 UTC with microseconds; with seven decimal places if the last
/// 100 ns digit is not 0 (that is how Event Viewer shows it too; previously it was silently dropped).
pub fn filetime_iso(ft: u64) -> String {
    let us = (ft / 10) as i128 - 11_644_473_600_000_000;
    let s = us.div_euclid(1_000_000) as i64;
    let frac = us.rem_euclid(1_000_000);
    let (y, m, d) = crate::time::civil_from_days(s.div_euclid(86400));
    let r = s.rem_euclid(86400);
    let tick = match ft % 10 {
        0 => String::new(),
        t => t.to_string(),
    };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{frac:06}{tick}Z",
        r / 3600,
        r % 3600 / 60,
        r % 60
    )
}

fn sid(b: &[u8]) -> Option<String> {
    let n = usize::from(*b.get(1)?);
    if b.len() < 8 + 4 * n {
        return None;
    }
    let auth = b[2..8].iter().fold(0u64, |a, &x| (a << 8) | u64::from(x));
    let mut s = format!("S-{}-{auth}", b[0]);
    for i in 0..n {
        s.push_str(&format!("-{}", le32(b, 8 + 4 * i)?));
    }
    Some(s)
}

fn guid(b: &[u8]) -> String {
    if b.len() < 16 {
        return crate::bytes::hex_upper(b);
    }
    format!(
        "{{{:08X}-{:04X}-{:04X}-{}-{}}}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        crate::bytes::hex_upper(&b[8..10]),
        crate::bytes::hex_upper(&b[10..16])
    )
}

/// Substitution value as text.
fn value_text(ty: u8, v: &[u8]) -> String {
    if ty & 0x80 != 0 {
        // Array: elements of the base type.
        let base = ty & 0x7F;
        let items: Vec<String> = match base {
            0x01 => utf16(v).split('\0').map(String::from).collect(),
            _ => {
                let w = match base {
                    0x03 | 0x04 => 1,
                    0x05 | 0x06 => 2,
                    0x07 | 0x08 | 0x0B | 0x0D | 0x14 => 4,
                    0x0F => 16,
                    0x12 => 16,
                    _ => 8,
                };
                v.chunks(w).map(|c| value_text(base, c)).collect()
            }
        };
        return items.join(", ");
    }
    let i64v = |n: usize| -> i64 {
        match n {
            1 => i64::from(v[0] as i8),
            2 => i64::from(i16::from_le_bytes([v[0], v[1]])),
            4 => i64::from(i32::from_le_bytes([v[0], v[1], v[2], v[3]])),
            _ => le64(v, 0).unwrap_or(0) as i64,
        }
    };
    let u64v = |n: usize| -> u64 {
        match n {
            1 => u64::from(v[0]),
            2 => u64::from(le16(v, 0).unwrap_or(0)),
            4 => u64::from(le32(v, 0).unwrap_or(0)),
            _ => le64(v, 0).unwrap_or(0),
        }
    };
    let need = |n: usize| v.len() >= n;
    match ty {
        0x01 => utf16(v),
        0x02 => String::from_utf8_lossy(v)
            .trim_end_matches('\0')
            .to_string(),
        0x03 if need(1) => i64v(1).to_string(),
        0x04 if need(1) => u64v(1).to_string(),
        0x05 if need(2) => i64v(2).to_string(),
        0x06 if need(2) => u64v(2).to_string(),
        0x07 if need(4) => i64v(4).to_string(),
        0x08 if need(4) => u64v(4).to_string(),
        0x09 if need(8) => i64v(8).to_string(),
        0x0A if need(8) => u64v(8).to_string(),
        0x0B if need(4) => f32::from_le_bytes([v[0], v[1], v[2], v[3]]).to_string(),
        0x0C if need(8) => f64::from_bits(u64v(8)).to_string(),
        0x0D if need(4) => (u64v(4) != 0).to_string(),
        0x0E => crate::bytes::hex_upper(v),
        0x0F => guid(v),
        0x10 if v.len() == 4 => format!("0x{:08x}", u64v(4)),
        0x10 if need(8) => format!("0x{:016x}", u64v(8)),
        0x11 if need(8) => filetime_iso(u64v(8)),
        0x12 if need(16) => {
            let w = |i: usize| le16(v, 2 * i).unwrap_or(0);
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                w(0),
                w(1),
                w(3),
                w(4),
                w(5),
                w(6),
                w(7)
            )
        }
        0x13 => sid(v).unwrap_or_else(|| crate::bytes::hex_upper(v)),
        0x14 if need(4) => format!("0x{:08x}", u64v(4)),
        0x15 if need(8) => format!("0x{:016x}", u64v(8)),
        _ => crate::bytes::hex_upper(v),
    }
}

/// Text of a node (all text children concatenated).
fn text_of(nodes: &[Node]) -> String {
    let mut s = String::new();
    for n in nodes {
        match n {
            Node::Text(t) => s.push_str(t),
            Node::Element(e) => s.push_str(&text_of(&e.children)),
            Node::Sub(..) => {}
        }
    }
    s
}

fn attr<'b>(e: &'b Element, name: &str) -> Option<&'b [Node]> {
    e.attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_slice())
}

fn children(e: &Element) -> impl Iterator<Item = &Element> {
    e.children.iter().filter_map(|n| match n {
        Node::Element(e) => Some(e),
        _ => None,
    })
}

/// Flat view of the event element.
fn flatten(root: &Element, ev: &mut Event) {
    for part in children(root) {
        match part.name.as_str() {
            "System" => {
                for f in children(part) {
                    let mut push = |k: &str, v: String| ev.system.push((k.to_string(), v));
                    match f.name.as_str() {
                        "Provider" => {
                            if let Some(v) = attr(f, "Name") {
                                push("Provider", text_of(v));
                            }
                            if let Some(v) = attr(f, "Guid") {
                                push("ProviderGuid", text_of(v));
                            }
                        }
                        "EventID" => {
                            push("EventID", text_of(&f.children));
                            if let Some(v) = attr(f, "Qualifiers") {
                                push("Qualifiers", text_of(v));
                            }
                        }
                        "TimeCreated" => {
                            if let Some(v) = attr(f, "SystemTime") {
                                push("TimeCreated", text_of(v));
                            }
                        }
                        "Correlation" => {
                            if let Some(v) = attr(f, "ActivityID") {
                                push("ActivityID", text_of(v));
                            }
                        }
                        "Execution" => {
                            if let Some(v) = attr(f, "ProcessID") {
                                push("ProcessID", text_of(v));
                            }
                            if let Some(v) = attr(f, "ThreadID") {
                                push("ThreadID", text_of(v));
                            }
                        }
                        "Security" => {
                            if let Some(v) = attr(f, "UserID") {
                                push("UserID", text_of(v));
                            }
                        }
                        n => push(n, text_of(&f.children)),
                    }
                }
            }
            "EventData" => {
                let mut i = 0;
                for d in children(part) {
                    let name = attr(d, "Name").map(text_of).unwrap_or_else(|| {
                        i += 1;
                        if d.name == "Data" {
                            format!("Data{i}")
                        } else {
                            d.name.clone()
                        }
                    });
                    ev.data.push((name, text_of(&d.children)));
                }
            }
            "UserData" => {
                for top in children(part) {
                    leaves(top, "", &mut ev.data);
                }
            }
            "RenderingInfo" => {}
            _ => {}
        }
    }
}

fn leaves(e: &Element, prefix: &str, out: &mut Vec<(String, String)>) {
    let kids: Vec<&Element> = children(e).collect();
    if kids.is_empty() {
        let name = if prefix.is_empty() {
            e.name.clone()
        } else {
            format!("{prefix}.{}", e.name)
        };
        out.push((name, text_of(&e.children)));
        return;
    }
    for k in kids {
        leaves(k, prefix, out);
    }
}

/// Reads all events of a file (in memory). Broken records are skipped;
/// their number is the return value. If the budget of the running activity is exceeded
/// ([`flown6_guard::check`]), reading ends early – see [`events_until`].
pub fn events(data: &[u8], f: &mut dyn FnMut(Event)) -> usize {
    events_until(data, &mut |ev| {
        f(ev);
        true
    })
    .bad
}

/// How [`events_until`] ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Scan {
    /// Skipped (broken) records.
    pub bad: usize,
    /// Chunks that are damaged as a whole or from some record on: how many events they held is
    /// unknown.
    pub bad_chunks: usize,
    /// Delivered events in which embedded data was not readable.
    pub partial: usize,
    /// Time or memory budget of the activity exceeded: the events up to that point were
    /// delivered, the rest of the file has not been read.
    pub exceeded: Option<flown6_guard::Exceeded>,
}

/// Like [`events`], but `f` can end reading (`false`), and the budget of the running
/// activity is checked before every chunk and every record: a huge or crafted file
/// would otherwise keep reading long after the time budget has expired (in memory there is no
/// read that would stop it).
pub fn events_until(data: &[u8], f: &mut dyn FnMut(Event) -> bool) -> Scan {
    let mut scan = Scan::default();
    let mut off = 4096;
    while off + CHUNK <= data.len() || (off < data.len() && data.len() - off >= 512) {
        if let Err(e) = flown6_guard::check() {
            scan.exceeded = Some(e);
            return scan;
        }
        let end = (off + CHUNK).min(data.len());
        let b = &data[off..end];
        off += CHUNK;
        if !b.starts_with(b"ElfChnk\0") {
            // Zeros: a chunk that was never used.
            scan.bad_chunks += usize::from(b.iter().any(|&x| x != 0));
            continue;
        }
        let free = le32(b, 48).map_or(b.len(), |x| (x as usize).min(b.len()));
        let mut chunk = Chunk {
            b,
            templates: HashMap::new(),
            building: HashSet::new(),
            budget: MAX_NODES,
            bad_nested: 0,
        };
        let mut p = 512;
        while p + 28 <= free {
            let size = le32(b, p + 4).unwrap_or(0) as usize;
            if le32(b, p) != Some(0x0000_2A2A) || size < 28 || p + size > b.len() {
                scan.bad_chunks += usize::from(b[p..free].iter().any(|&x| x != 0));
                break;
            }
            if let Err(e) = flown6_guard::check() {
                scan.exceeded = Some(e);
                return scan;
            }
            let rid = le64(b, p + 8).unwrap_or(0);
            let written = le64(b, p + 16).unwrap_or(0);
            let mut c = Cursor {
                p: p + 24,
                end: p + size - 4,
            };
            chunk.budget = MAX_NODES;
            chunk.bad_nested = 0;
            match chunk.nodes(&mut c, &[], 0) {
                Some(nodes) => {
                    let mut ev = Event {
                        record_id: rid,
                        written,
                        ..Default::default()
                    };
                    for n in &nodes {
                        if let Node::Element(e) = n {
                            flatten(e, &mut ev);
                        }
                    }
                    scan.partial += usize::from(chunk.bad_nested > 0);
                    if !f(ev) {
                        return scan;
                    }
                }
                None => scan.bad += 1,
            }
            p += size;
        }
    }
    scan
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Damage inside a chunk costs its remaining events, but is counted; so is a chunk without
    /// its signature. An unused chunk (zeros) is none.
    #[test]
    fn damaged_chunks_are_counted() {
        let d = std::fs::read(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
                "../../catalog/fixtures/Microsoft.Windows.EventLog/seed/Windows/System32/winevt/Logs/Security.evtx",
            ),
        )
        .expect("fixture");
        let read = |d: &[u8]| {
            let mut n = 0;
            let scan = events_until(d, &mut |_| {
                n += 1;
                true
            });
            (n, scan)
        };
        let (all, scan) = read(&d);
        assert_eq!(scan, Scan::default());
        // Second record of the first chunk without its signature.
        let at = 4096 + 512;
        let second = at + le32(&d, at + 4).expect("size") as usize;
        let mut cut = d.clone();
        cut[second] = 0xFF;
        let (n, scan) = read(&cut);
        assert!(n >= 1 && n < all);
        assert_eq!((scan.bad, scan.bad_chunks), (0, 1));
        let mut gone = d.clone();
        gone[4096] = b'X';
        assert_eq!(read(&gone).1.bad_chunks, 1);
        let mut unused = d.clone();
        unused.resize(4096 + (d.len() - 4096).div_ceil(CHUNK) * CHUNK + CHUNK, 0);
        assert_eq!(read(&unused), (all, Scan::default()));
    }

    #[test]
    fn values() {
        assert_eq!(value_text(0x08, &4624u32.to_le_bytes()), "4624");
        assert_eq!(value_text(0x14, &0x3e7u32.to_le_bytes()), "0x000003e7");
        assert_eq!(
            value_text(0x13, &[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]),
            "S-1-5-18"
        );
        assert_eq!(
            value_text(0x11, &132_449_574_000_000_000u64.to_le_bytes()),
            "2020-09-19T02:50:00.000000Z"
        );
        let mut s = Vec::new();
        for u in "a\0bc\0".encode_utf16() {
            s.extend(u.to_le_bytes());
        }
        assert_eq!(value_text(0x81, &s), "a, bc");
    }

    /// If the activity's time budget has expired, reading ends and reports it; `f` can
    /// end it as well. Without either, all events come.
    #[test]
    fn stops_when_the_budget_is_exceeded_or_the_consumer_says_so() {
        let d = std::fs::read(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
                "../../catalog/fixtures/Microsoft.Windows.EventLog/seed/Windows/System32/winevt/Logs/Security.evtx",
            ),
        )
        .expect("fixture");
        let mut all = 0;
        let scan = events_until(&d, &mut |_| {
            all += 1;
            true
        });
        assert!(all > 2 && scan.exceeded.is_none());
        let mut two = 0;
        let scan = events_until(&d, &mut |_| {
            two += 1;
            two < 2
        });
        assert_eq!((two, scan.exceeded), (2, None));
        let act = flown6_guard::enter("test:evtx-budget", flown6_guard::Budget::seconds(0));
        // The watchdog checks every 250 ms.
        let t0 = std::time::Instant::now();
        while act.exceeded().is_none() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut n = 0;
        let scan = events_until(&d, &mut |_| {
            n += 1;
            true
        });
        drop(act);
        assert_eq!(scan.exceeded, Some(flown6_guard::Exceeded::Time));
        assert_eq!(n, 0);
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut d = vec![0u8; 4096 + CHUNK];
        d[..8].copy_from_slice(b"ElfFile\0");
        d[4096..4104].copy_from_slice(b"ElfChnk\0");
        d[4096 + 48..4096 + 52].copy_from_slice(&(CHUNK as u32).to_le_bytes());
        for (i, x) in d[4096 + 512..].iter_mut().enumerate() {
            *x = (i.wrapping_mul(2_654_435_761) >> 7) as u8;
        }
        d[4096 + 512..4096 + 516].copy_from_slice(&0x2A2Au32.to_le_bytes());
        d[4096 + 516..4096 + 520].copy_from_slice(&600u32.to_le_bytes());
        let _ = events(&d, &mut |_| {});
    }

    /// Template that inserts its substitution value 100 times, nested six times
    /// (100^6 nodes without a limit), and a template that instantiates itself: both end
    /// quickly, the rest of the file stays readable.
    #[test]
    fn template_bombs_are_bounded() {
        const T: u32 = 0x2000;
        let inst = |inner: &[u8]| {
            let mut v = vec![0x0C, 0];
            v.extend(0u32.to_le_bytes());
            v.extend(T.to_le_bytes());
            v.extend(1u32.to_le_bytes());
            v.extend((inner.len() as u16).to_le_bytes());
            v.extend([0x21, 0]);
            v.extend(inner);
            v
        };
        let mut x = vec![0x08, b'A', 0];
        for _ in 0..6 {
            x = inst(&x);
        }
        let mut d = vec![0u8; 4096 + CHUNK];
        d[..8].copy_from_slice(b"ElfFile\0");
        let c = 4096;
        d[c..c + 8].copy_from_slice(b"ElfChnk\0");
        d[c + 48..c + 52].copy_from_slice(&(CHUNK as u32).to_le_bytes());
        // Template: 100 substitution tokens for value 0.
        let t = c + T as usize;
        d[t + 20..t + 24].copy_from_slice(&400u32.to_le_bytes());
        for i in 0..100 {
            d[t + 24 + 4 * i..t + 28 + 4 * i].copy_from_slice(&[0x0E, 0, 0, 0x21]);
        }
        // Template at 0x3000 whose fragment instantiates itself.
        let selfref = [0x0C, 0, 0, 0, 0, 0, 0x00, 0x30, 0, 0, 0, 0, 0, 0];
        let s = c + 0x3000;
        d[s + 20..s + 24].copy_from_slice(&(selfref.len() as u32).to_le_bytes());
        d[s + 24..s + 24 + selfref.len()].copy_from_slice(&selfref);
        let mut p = c + 512;
        for body in [x, selfref.to_vec()] {
            let size = 24 + body.len() + 4;
            d[p..p + 4].copy_from_slice(&0x2A2Au32.to_le_bytes());
            d[p + 4..p + 8].copy_from_slice(&(size as u32).to_le_bytes());
            d[p + 24..p + 24 + body.len()].copy_from_slice(&body);
            p += size;
        }
        let t0 = std::time::Instant::now();
        let mut n = 0;
        let bad = events(&d, &mut |_| n += 1);
        assert!(bad + n >= 1);
        assert!(t0.elapsed() < std::time::Duration::from_secs(20));
    }
}
